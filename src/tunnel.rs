//! expose-client protocol. See "Tunnel rules" in `spec/architecture.md`.

use expose_common::{
    Frame, ACK_BATCH_SIZE, DEFAULT_HEARTBEAT_INTERVAL_SECS, DEFAULT_HEARTBEAT_MAX_MISSED,
    DEFAULT_MAX_PENDING_MESSAGES_PER_CONNECTION, FRAME_ACK, FRAME_CLOSE, FRAME_DATA, FRAME_OPEN,
    FRAME_WRITE_ERROR,
};
use futures_util::{SinkExt, StreamExt};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
    net::TcpStream,
    sync::{mpsc, oneshot, Semaphore},
    task::JoinSet,
    time::{interval, sleep, timeout, MissedTickBehavior},
};
use tokio_tungstenite::{
    connect_async_with_config, tungstenite::Message, MaybeTlsStream, WebSocketStream,
};

const MAX_DATA: usize = 16 << 10;
const STREAM_BUFFER: usize = 64 << 10;
/// Frames that wait for the socket. Small, because waiting video becomes old.
const OUT_QUEUE: usize = 8;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_BACKOFF: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TunnelState {
    Connecting,
    Online,
}

/// Runs until dropped. Sends one stream to `streams` for each visitor connection.
pub async fn run(
    server_url: String,
    streams: mpsc::Sender<DuplexStream>,
    state: impl Fn(TunnelState),
) {
    let mut backoff = Duration::from_secs(1);
    loop {
        state(TunnelState::Connecting);
        let connect = connect_async_with_config(&server_url, None, true);
        if let Ok(Ok((ws, _))) = timeout(CONNECT_TIMEOUT, connect).await {
            backoff = Duration::from_secs(1);
            state(TunnelState::Online);
            relay(ws, &streams).await;
            state(TunnelState::Connecting);
        }
        sleep(backoff).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

struct Conn {
    /// `None` after the peer closed its direction.
    data: Option<mpsc::UnboundedSender<Vec<u8>>>,
    credits: Arc<Semaphore>,
    peer_failed: Option<oneshot::Sender<()>>,
}

/// Returns when the tunnel is lost. All visitor streams end with it.
async fn relay(
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    streams: &mpsc::Sender<DuplexStream>,
) {
    let (mut ws_tx, mut ws_rx) = ws.split();
    let (out, mut out_rx) = mpsc::channel::<Message>(OUT_QUEUE);

    let write = async {
        while let Some(msg) = out_rx.recv().await {
            if ws_tx.send(msg).await.is_err() {
                break;
            }
        }
    };

    let read = async {
        let mut conns: HashMap<u32, Conn> = HashMap::new();
        let mut tasks = JoinSet::new();
        let mut heartbeat = interval(Duration::from_secs(DEFAULT_HEARTBEAT_INTERVAL_SECS));
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        heartbeat.tick().await;
        let mut missed = 0;
        loop {
            tokio::select! {
                msg = ws_rx.next() => match msg {
                    Some(Ok(Message::Binary(bytes))) => {
                        let Ok(frame) = Frame::decode(&bytes) else { continue };
                        if frame.frame_type == FRAME_OPEN {
                            let (ours, visitor) = tokio::io::duplex(STREAM_BUFFER);
                            let (data, data_rx) = mpsc::unbounded_channel();
                            let (peer_failed, failed) = oneshot::channel();
                            let credits =
                                Arc::new(Semaphore::new(DEFAULT_MAX_PENDING_MESSAGES_PER_CONNECTION));
                            tasks.spawn(proxy(
                                frame.conn_id, ours, data_rx, out.clone(), credits.clone(), failed,
                            ));
                            conns.insert(frame.conn_id, Conn {
                                data: Some(data),
                                credits,
                                peer_failed: Some(peer_failed),
                            });
                            if streams.send(visitor).await.is_err() {
                                return;
                            }
                        } else if let Some(conn) = conns.get_mut(&frame.conn_id) {
                            conn.receive(frame);
                        }
                    }
                    Some(Ok(Message::Pong(_))) => missed = 0,
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                    Some(Ok(_)) => {}
                },
                Some(Ok(id)) = tasks.join_next() => {
                    conns.remove(&id);
                }
                _ = heartbeat.tick() => {
                    if missed == DEFAULT_HEARTBEAT_MAX_MISSED {
                        return;
                    }
                    missed += 1;
                    let _ = out.send(Message::Ping(Default::default())).await;
                }
            }
        }
    };

    // Both are polled together, so `read` can wait for space in `out`.
    tokio::select! {
        _ = write => {}
        _ = read => {}
    }
}

impl Conn {
    fn receive(&mut self, frame: Frame) {
        match frame.frame_type {
            FRAME_DATA => {
                if let Some(data) = &self.data {
                    let _ = data.send(frame.payload);
                }
            }
            FRAME_ACK => {
                // A larger count is not valid, and `add_permits` panics on overflow.
                let used = DEFAULT_MAX_PENDING_MESSAGES_PER_CONNECTION
                    .saturating_sub(self.credits.available_permits());
                let count = frame.ack_count().unwrap_or(0) as usize;
                self.credits.add_permits(count.min(used));
            }
            FRAME_CLOSE => self.data = None,
            FRAME_WRITE_ERROR => {
                if let Some(failed) = self.peer_failed.take() {
                    let _ = failed.send(());
                }
            }
            _ => {}
        }
    }
}

/// Moves data between one visitor and its in-memory stream. Returns `id`.
async fn proxy(
    id: u32,
    stream: DuplexStream,
    mut data: mpsc::UnboundedReceiver<Vec<u8>>,
    out: mpsc::Sender<Message>,
    credits: Arc<Semaphore>,
    failed: oneshot::Receiver<()>,
) -> u32 {
    let (mut rd, mut wr) = tokio::io::split(stream);
    let send = |frame: Frame| out.send(Message::Binary(frame.encode().into()));

    let to_visitor = async {
        let mut buf = vec![0; MAX_DATA];
        while let Ok(n @ 1..) = rd.read(&mut buf).await {
            // The semaphore is never closed.
            if let Ok(permit) = credits.acquire().await {
                permit.forget();
            }
            let _ = send(Frame::data(id, buf[..n].to_vec())).await;
        }
        let _ = send(Frame::close(id)).await;
    };

    let from_visitor = async {
        let mut consumed = 0;
        while let Some(bytes) = data.recv().await {
            if wr.write_all(&bytes).await.is_err() {
                let _ = send(Frame::write_error(id)).await;
                break;
            }
            consumed += 1;
            if consumed == ACK_BATCH_SIZE {
                let _ = send(Frame::ack(id, consumed)).await;
                consumed = 0;
            }
        }
        if consumed > 0 {
            let _ = send(Frame::ack(id, consumed)).await;
        }
        let _ = wr.shutdown().await;
    };

    tokio::select! {
        _ = async { tokio::join!(to_visitor, from_visitor) } => {}
        Ok(()) = failed => {
            // The visitor is gone. This makes the server stop its other direction too.
            let _ = send(Frame::write_error(id)).await;
        }
    }
    id
}
