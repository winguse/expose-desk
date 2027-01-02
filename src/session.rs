//! Login, viewer replacement, message dispatch, send priority, rate control.

use crate::{
    access::{Access, Desk, Grant, Life, Shows},
    app, clipboard,
    crypto::{self, Cipher},
    direct::{self, Direct},
    display,
    files::Files,
    http,
    input::Input,
    media::{Gate, Mute, Stream},
    power::Awake,
    privacy,
    proto::*,
    tunnel::{self, TunnelState},
    windows::{self, Wanted, Watcher},
};
use futures_util::{stream::FuturesUnordered, SinkExt, StreamExt};
use std::{
    collections::{BTreeMap, VecDeque},
    future::{pending, poll_fn},
    pin::pin,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc,
    },
    task::Poll,
    time::Duration,
};
use tokio::{
    io::DuplexStream,
    sync::{mpsc, oneshot, watch, Mutex, Semaphore},
    task::spawn_blocking,
    time::{interval, sleep_until, timeout, Instant, MissedTickBehavior},
};
use tokio_tungstenite::{
    tungstenite::{protocol::CloseFrame, Message},
    WebSocketStream,
};

const MAX_LOGINS: usize = 8;
/// For the viewer to send its part of the handshake.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(10);
const PROOF_INTERVAL: Duration = Duration::from_secs(1);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);
const PING_INTERVAL: Duration = Duration::from_secs(5);
/// Without a message from the viewer.
const VIEWER_TIMEOUT: Duration = Duration::from_secs(15);
/// Keep the virtual displays for a viewer that lost its connection.
const DISPLAY_GRACE: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_millis(500);
/// How fast a change of the access applies.
const ACCESS_CHECK: Duration = Duration::from_secs(1);
/// The viewer that changed the displays last. Only its end restores them.
static DISPLAY_OWNER: AtomicU64 = AtomicU64::new(0);

/// Standard WebSocket codes.
const CLOSE_NORMAL: u16 = 1000;
/// The viewer closed the session. A lost connection gives `CLOSE_NORMAL`.
const CLOSE_LEFT: u16 = 1001;
const CLOSE_TRY_LATER: u16 = 1013;

const MEDIA_QUEUE: usize = 32;
/// Video streams besides the first one.
const MAX_EXTRAS: usize = 5;
const FILE_QUEUE: usize = 2;
/// Stop reading from the viewer above this, so that it cannot fill the memory.
const MAX_CONTROL_QUEUE: usize = 64;
const FILES_OFF: &str = "File transfer is off on this Mac.";
/// About one second.
const MAX_AUDIO_QUEUE: usize = 50;

/// No `Debug`: the server URL is a secret.
#[derive(Clone)]
pub struct Settings {
    pub server_url: String,
    /// Optional external static viewer origin (e.g. `https://wingu.se`) allowed by `/ws`.
    pub viewer_origin: Option<String>,
    /// Optional local listener mode (`off`, `http`, `self-signed`, `custom`).
    pub local_mode: crate::local::Mode,
    pub local_port: u16,
    pub local_mtls: bool,
    pub fps: u8,
    pub max_kbps: u32,
    pub audio: bool,
    pub files: bool,
    pub clipboard: bool,
    /// A new viewer joins and the others stay connected.
    pub multiple: bool,
    pub access: Access,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Status {
    pub tunnel: TunnelState,
    pub viewers: usize,
}

/// What a viewer can do now. Only one viewer controls the Mac at a time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Role {
    pub may_control: bool,
    pub controls: bool,
}

#[derive(Debug)]
pub enum Command {
    /// Disconnects all viewers.
    DisconnectViewer,
}

type Ws = WebSocketStream<DuplexStream>;

/// Runs the tunnel and all sessions until dropped. The app restarts it to change settings.
pub async fn run(
    settings: Settings,
    status: watch::Sender<Status>,
    commands: mpsc::Receiver<Command>,
) {
    run_with(settings, status, commands, desktop).await
}

/// `run` with a different session after login. For tests.
#[doc(hidden)]
pub async fn run_with(
    settings: Settings,
    status: watch::Sender<Status>,
    commands: mpsc::Receiver<Command>,
    viewer: impl AsyncFn(&mut Channel, &Settings) -> u16,
) {
    let (streams_tx, mut streams_rx) = mpsc::channel(16);
    let (incoming_tx, incoming_rx) = mpsc::channel(16);
    let set_tunnel = |tunnel| {
        status.send_modify(|s| s.tunnel = tunnel);
    };
    let tunnel_tx = streams_tx;
    let forward_tx = incoming_tx.clone();
    let tunnel_fut = async {
        if settings.server_url.is_empty() {
            std::future::pending::<()>().await;
        } else {
            let forward = async {
                while let Some(stream) = streams_rx.recv().await {
                    if forward_tx.send((stream, None)).await.is_err() {
                        break;
                    }
                }
            };
            tokio::select! {
                _ = tunnel::run(settings.server_url.clone(), tunnel_tx, set_tunnel) => {}
                _ = forward => {}
            }
        }
    };
    let local_fut = async {
        if settings.local_mode == crate::local::Mode::Off {
            std::future::pending::<()>().await;
            return;
        }
        let listener = match crate::local::bind(settings.local_mode, settings.local_port).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("expose-desk: local listener failed to bind: {e}");
                std::future::pending::<()>().await;
                return;
            }
        };
        let acceptor = if settings.local_mode.is_https() {
            match crate::local::build_tls_acceptor(settings.local_mode, settings.local_mtls) {
                Ok(a) => Some(a),
                Err(e) => {
                    eprintln!("expose-desk: local TLS setup failed: {e}");
                    std::future::pending::<()>().await;
                    return;
                }
            }
        } else {
            None
        };
        if settings.server_url.is_empty() {
            status.send_modify(|s| s.tunnel = TunnelState::Online);
        }
        crate::local::accept_loop(listener, acceptor, incoming_tx).await;
    };
    tokio::select! {
        _ = tunnel_fut => {}
        _ = local_fut => {}
        _ = serve(&settings, incoming_rx, &status, commands, viewer) => {}
    }
}

/// A connected viewer, as `serve` sees it.
struct Connected {
    key: u64,
    grant: u32,
    /// `None` after the session got its close code.
    end: Option<oneshot::Sender<u16>>,
    role: watch::Sender<Role>,
}

/// Gives the control to `key`, or to nobody.
fn give_control(viewers: &[Connected], key: Option<u64>) {
    for v in viewers {
        v.role.send_if_modified(|role| {
            let controls = role.may_control && Some(v.key) == key;
            std::mem::replace(&mut role.controls, controls) != controls
        });
    }
}

/// A viewer asks for the control, or gives it away. Without the right, it changes nothing.
fn take_control(viewers: &[Connected], key: u64, on: bool) {
    let Some(role) = viewers
        .iter()
        .find(|v| v.key == key)
        .map(|v| *v.role.borrow())
    else {
        return;
    };
    if on && role.may_control {
        give_control(viewers, Some(key));
    } else if !on && role.controls {
        give_control(viewers, None);
    }
}

/// Applies the changes that the user of the Mac made. Returns the viewers to disconnect.
fn apply_access(viewers: &[Connected], access: &Access) -> Vec<(u64, u16)> {
    let mut revoked = Vec::new();
    let mut given = None;
    for v in viewers {
        let Some(grant) = access.get(v.grant) else {
            revoked.push((v.key, CLOSE_REVOKED));
            continue;
        };
        v.role.send_if_modified(|role| {
            // A new right also gives the control at once.
            if grant.control && !role.may_control {
                given = Some(v.key);
            }
            let new = Role {
                may_control: grant.control,
                controls: role.controls && grant.control,
            };
            std::mem::replace(role, new) != new
        });
    }
    if given.is_some() {
        give_control(viewers, given);
    }
    revoked
}

async fn serve(
    settings: &Settings,
    mut streams: mpsc::Receiver<(DuplexStream, Option<String>)>,
    status: &watch::Sender<Status>,
    mut commands: mpsc::Receiver<Command>,
    viewer: impl AsyncFn(&mut Channel, &Settings) -> u16,
) {
    let limits = Limits {
        logins: Semaphore::new(MAX_LOGINS),
        next_proof: Mutex::new(Instant::now()),
        timeout: LOGIN_TIMEOUT,
    };
    let access = &settings.access;
    let mut visitors = FuturesUnordered::new();
    let mut closing = FuturesUnordered::new();
    let mut sessions = FuturesUnordered::new();
    let mut viewers: Vec<Connected> = Vec::new();
    let mut next_key = 0;
    let (take_tx, mut take) = mpsc::channel::<(u64, bool)>(8);
    let mut check = interval(ACCESS_CHECK);
    loop {
        // The viewers to disconnect now, with the close code.
        let mut end_with: Vec<(u64, u16)> = Vec::new();
        let mut next = None;
        let mut ended = None;
        tokio::select! {
            Some((stream, mtls_fp)) = streams.recv() => {
                visitors.push(visit(stream, mtls_fp, settings, &limits))
            }
            Some(login) = visitors.next() => if let Some((login, grant)) = login {
                // The same client again always replaces its old session.
                let old = viewers.iter().filter(|v| !settings.multiple || v.grant == grant.id);
                end_with.extend(old.map(|v| (v.key, CLOSE_REPLACED)));
                next = Some((login, grant));
            },
            Some(()) = closing.next() => {}
            Some(done) = sessions.next() => ended = Some(done),
            Some((key, on)) = take.recv() => {
                take_control(&viewers, key, on);
            }
            _ = check.tick() => end_with = apply_access(&viewers, access),
            Some(Command::DisconnectViewer) = commands.recv() => {
                for v in &viewers {
                    // It cannot come back by itself.
                    if access.get(v.grant).is_some_and(|g| g.life == Life::Session) {
                        access.revoke(v.grant);
                    }
                    end_with.push((v.key, CLOSE_BY_HOST));
                }
                display::release(Duration::ZERO);
            }
        }
        for (key, code) in end_with {
            if let Some(end) = viewers
                .iter_mut()
                .find(|v| v.key == key)
                .and_then(|v| v.end.take())
            {
                let _ = end.send(code);
            }
        }
        // The old sessions release the screen and keys before a new one starts.
        loop {
            if let Some((key, ws, code)) = ended.take() {
                if let Some(i) = viewers.iter().position(|v| v.key == key) {
                    access.left(viewers.remove(i).grant);
                }
                closing.push(close(ws, code));
            }
            if viewers.iter().all(|v| v.end.is_some()) {
                break;
            }
            ended = sessions.next().await;
        }
        if let Some((login, grant)) = next {
            next_key += 1;
            let (end, on_end) = oneshot::channel();
            let (role_tx, role) = watch::channel(Role {
                may_control: grant.control,
                controls: false,
            });
            access.joined(grant.id);
            viewers.push(Connected {
                key: next_key,
                grant: grant.id,
                end: Some(end),
                role: role_tx,
            });
            if grant.control {
                give_control(&viewers, Some(next_key));
            }
            let channel = Channel {
                ws: login.ws,
                from_viewer: login.from_viewer,
                to_viewer: login.to_viewer,
                key: next_key,
                grant: grant.id,
                role,
                take: take_tx.clone(),
            };
            sessions.push(session(channel, settings, &viewer, on_end));
        }
        status.send_if_modified(|s| {
            std::mem::replace(&mut s.viewers, viewers.len()) != viewers.len()
        });
    }
}

async fn session(
    mut channel: Channel,
    settings: &Settings,
    viewer: &impl AsyncFn(&mut Channel, &Settings) -> u16,
    ended: oneshot::Receiver<u16>,
) -> (u64, Ws, u16) {
    let code = tokio::select! {
        biased;
        Ok(code) = ended => code,
        code = async {
            match channel.send_access(&settings.access).await {
                Ok(()) => viewer(&mut channel, settings).await,
                Err(code) => code,
            }
        } => code,
    };
    (channel.key, channel.ws, code)
}

async fn close(mut ws: Ws, code: u16) {
    let frame = CloseFrame {
        code: code.into(),
        reason: Default::default(),
    };
    // Read until the viewer answers. If the stream ends too early, the close code can be lost.
    let _ = timeout(CLOSE_TIMEOUT, async {
        let _ = ws.close(Some(frame)).await;
        while let Some(Ok(_)) = ws.next().await {}
    })
    .await;
}

// ── Login ────────────────────────────────────────────────────────────────────

struct Limits {
    logins: Semaphore,
    next_proof: Mutex<Instant>,
    timeout: Duration,
}

/// A connection that passed the login.
struct Login {
    ws: Ws,
    from_viewer: Cipher,
    to_viewer: Cipher,
}

/// An encrypted connection to a viewer with a grant.
pub struct Channel {
    ws: Ws,
    from_viewer: Cipher,
    to_viewer: Cipher,
    key: u64,
    grant: u32,
    role: watch::Receiver<Role>,
    /// Asks for the control, or gives it away.
    take: mpsc::Sender<(u64, bool)>,
}

/// `None` if the grant is gone.
fn access_message(access: &Access, grant: u32, role: Role) -> Option<HostMsg> {
    access.get(grant).map(|grant| HostMsg::Access {
        may_control: role.may_control,
        controls: role.controls,
        keep: grant.life != Life::Session,
        secret: grant.secret,
    })
}

impl Channel {
    pub async fn send(&mut self, message: Vec<u8>) -> Result<(), u16> {
        let record = self.to_viewer.seal(message);
        let sent = self.ws.send(Message::Binary(record.into())).await;
        sent.map_err(|_| CLOSE_NORMAL)
    }

    async fn send_access(&mut self, access: &Access) -> Result<(), u16> {
        let role = *self.role.borrow_and_update();
        let message = access_message(access, self.grant, role).ok_or(CLOSE_REVOKED)?;
        self.send(message.encode()).await
    }

    /// The error is the code to close with.
    pub async fn receive(&mut self) -> Result<Vec<u8>, u16> {
        let record = receive(&mut self.ws).await?;
        self.from_viewer.open(record).ok_or(CLOSE_PROTOCOL)
    }
}

async fn receive(
    ws: &mut (impl futures_util::Stream<Item = WsResult> + Unpin),
) -> Result<Vec<u8>, u16> {
    loop {
        match ws.next().await {
            Some(Ok(Message::Binary(bytes))) => return Ok(bytes.into()),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            // The viewer comes back at once.
            Some(Ok(Message::Close(Some(frame)))) if frame.code == CLOSE_DIRECT_LOST.into() => {
                return Err(CLOSE_NORMAL)
            }
            Some(Ok(Message::Close(_))) => return Err(CLOSE_LEFT),
            None => return Err(CLOSE_NORMAL),
            Some(_) => return Err(CLOSE_PROTOCOL),
        }
    }
}

type WsResult = Result<Message, tokio_tungstenite::tungstenite::Error>;

/// Serves one connection. Returns it with its grant if the login worked.
async fn visit(
    stream: DuplexStream,
    mtls_fp: Option<String>,
    settings: &Settings,
    limits: &Limits,
) -> Option<(Login, Grant)> {
    let mut ws = http::serve_io(stream, settings.viewer_origin.as_deref()).await?;
    let result = match limits.logins.try_acquire() {
        Ok(_slot) => login(&mut ws, mtls_fp, settings, limits).await,
        Err(_) => Err(CLOSE_TRY_LATER),
    };
    match result {
        Ok((from_viewer, to_viewer, grant)) => Some((
            Login {
                ws,
                from_viewer,
                to_viewer,
            },
            grant,
        )),
        Err(code) => {
            close(ws, code).await;
            None
        }
    }
}

async fn login(
    ws: &mut Ws,
    mtls_fp: Option<String>,
    settings: &Settings,
    limits: &Limits,
) -> Result<(Cipher, Cipher, Grant), u16> {
    let (mut handshake, proof) = timeout(limits.timeout, async {
        let mut handshake = crypto::accept(&receive(ws).await?).ok_or(CLOSE_PROTOCOL)?;
        let reply = std::mem::take(&mut handshake.reply);
        let sent = ws.send(Message::Binary(reply.into())).await;
        sent.map_err(|_| CLOSE_NORMAL)?;
        let proof = handshake.from_viewer.open(receive(ws).await?);
        Ok((handshake, proof.ok_or(CLOSE_PROTOCOL)?))
    })
    .await
    .unwrap_or(Err(CLOSE_PROTOCOL))?;

    let th = handshake.th;
    // mTLS-authenticated clients already proved possession of a trusted device certificate
    // during the TLS handshake; skip the QR/password check and bind directly to that device.
    let (grant, secret) = if let Some(fp) = mtls_fp {
        let cert = crate::local::load_client_certs()
            .ok()
            .and_then(|certs| certs.into_iter().find(|c| c.fingerprint == fp))
            .ok_or(CLOSE_REVOKED)?;
        let grant = settings.access.login_mtls(&cert.label, &fp);
        // Must match web/crypto.js placeholder when no secret is present (WebCrypto rejects empty HMAC keys).
        (grant, "mtls".to_string())
    } else {
        {
            let mut next_proof = limits.next_proof.lock().await;
            sleep_until(*next_proof).await;
            *next_proof = Instant::now() + PROOF_INTERVAL;
        }
        settings
            .access
            .login(|secret| crypto::check_viewer(secret, &th, &proof))
            .ok_or(CLOSE_PASSWORD)?
    };
    let record = handshake.to_viewer.seal(crypto::host_proof(&secret, &th));
    let sent = ws.send(Message::Binary(record.into())).await;
    sent.map_err(|_| CLOSE_NORMAL)?;
    Ok((handshake.from_viewer, handshake.to_viewer, grant))
}

// ── Session after login ──────────────────────────────────────────────────────

/// The session with the Mac. Returns the close code.
async fn desktop(channel: &mut Channel, settings: &Settings) -> u16 {
    let _awake = Awake::start();
    let (files_tx, files_rx) = mpsc::channel(FILE_QUEUE);
    let mut desktop = Desktop::new(settings, files_tx, display::list);
    desktop.key = channel.key;
    desktop.grant = channel.grant;
    let role = *channel.role.borrow();
    desktop.controls = role.controls;
    desktop.take = Some(channel.take.clone());
    desktop.permission_notices(app::can_record_screen(), app::can_control());
    exchange(channel, desktop, files_rx, PING_INTERVAL, VIEWER_TIMEOUT).await
}

async fn exchange(
    channel: &mut Channel,
    mut desktop: Desktop<'_>,
    mut files_rx: mpsc::Receiver<HostMsg>,
    ping_interval: Duration,
    viewer_timeout: Duration,
) -> u16 {
    let settings = desktop.settings;
    let (clipboard_tx, mut clipboard_rx) = mpsc::channel(1);
    let mut watch_clipboard = pin!(async {
        if settings.clipboard {
            clipboard::watch(clipboard_tx).await;
        }
        pending::<()>().await
    });
    desktop.update_displays();

    let (mut ws_tx, mut ws_rx) = (&mut channel.ws).split();
    let mut tick = interval(TICK);
    let mut ping = interval(ping_interval);
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last_message = Instant::now();
    let mut sending = false;
    // A message for the direct connection.
    let mut held = None;
    loop {
        let direct = desktop.direct.as_ref().filter(|d| d.on);
        let direct = direct.map(|d| d.out.clone());
        if direct.is_some() && held.is_none() {
            held = desktop.out.pop().map(|m| (m.is_video(), m.encode()));
        }
        if !sending {
            let mut message = desktop.tunnel.take();
            if direct.is_none() {
                message = message.or_else(|| desktop.out.pop());
            }
            if let Some(message) = message {
                let record = channel.to_viewer.seal(message.encode());
                if ws_tx.feed(Message::Binary(record.into())).await.is_err() {
                    return CLOSE_NORMAL;
                }
                sending = true;
            }
        }
        tokio::select! {
            biased;
            _ = tick.tick() => {
                if desktop.exits != privacy::exits() {
                    desktop.left = true;
                    return CLOSE_BY_HOST;
                }
                desktop.tick()
            }
            sent = ws_tx.flush(), if sending => {
                if sent.is_err() {
                    return CLOSE_NORMAL;
                }
                sending = false;
            }
            Ok(permit) = async { direct.as_ref().unwrap().reserve().await }, if held.is_some() => {
                permit.send(held.take().unwrap());
            }
            Ok(()) = channel.role.changed() => {
                let role = *channel.role.borrow_and_update();
                            desktop.set_controls(role.controls);
                desktop.follow_shows();
                if let Some(message) = access_message(&settings.access, desktop.grant, role) {
                    desktop.send(message);
                }
            }
            Some(message) = desktop.media.recv() => desktop.media_message(message),
            (stream, message) = next_extra(&mut desktop.extras) => desktop.extra_message(stream, message),
            record = receive(&mut ws_rx), if desktop.out.control.len() < MAX_CONTROL_QUEUE => {
                last_message = Instant::now();
                let message = match record {
                    Ok(record) => channel.from_viewer.open(record).ok_or(CLOSE_PROTOCOL),
                    Err(code) => {
                        desktop.left = code == CLOSE_LEFT;
                        return code;
                    }
                };
                if let Err(code) = message.and_then(|m| desktop.receive(&m)) {
                    return code;
                }
            }
            event = async { desktop.direct.as_mut().unwrap().events.recv().await },
                if desktop.direct.is_some() && desktop.out.control.len() < MAX_CONTROL_QUEUE =>
            {
                last_message = Instant::now();
                if let Err(code) = desktop.direct_event(event) {
                    return code;
                }
            }
            // After the receive branch, so a message that waits is always seen first.
            _ = sleep_until(last_message + viewer_timeout) => return CLOSE_NORMAL,
            // File chunks use the values from 1. Always through the tunnel, or a proxy closes it.
            _ = ping.tick() => drop(desktop.tunnel.get_or_insert(HostMsg::Common(Common::Ping(0)))),
            Some(text) = clipboard_rx.recv() => if desktop.controls {
                desktop.send(HostMsg::Common(Common::Clipboard(text)))
            },
            // Nothing else waits: `out` is empty if nothing is being sent.
            Some(message) = files_rx.recv(), if !sending && held.is_none() && desktop.rate.has_room_for_file() => {
                desktop.file_message(message)
            }
            _ = &mut watch_clipboard => {}
        }
    }
}

/// The stream of an extra display.
struct Extra {
    display: u32,
    stream: Stream,
    media: mpsc::Receiver<HostMsg>,
    gate: Arc<Gate>,
    rate: Rate,
}

/// The next message of any extra stream. Waits forever if there is none.
async fn next_extra(extras: &mut BTreeMap<u8, Extra>) -> (u8, HostMsg) {
    poll_fn(|cx| {
        for (&stream, extra) in extras.iter_mut() {
            if let Poll::Ready(Some(message)) = extra.media.poll_recv(cx) {
                return Poll::Ready((stream, message));
            }
        }
        Poll::Pending
    })
    .await
}

struct Desktop<'a> {
    settings: &'a Settings,
    /// The number of this session.
    key: u64,
    grant: u32,
    /// This viewer controls the Mac. If not, it only sees it.
    controls: bool,
    take: Option<mpsc::Sender<(u64, bool)>>,
    /// The newest StreamRequest, and the display that it streams.
    request: Option<StreamRequest>,
    streaming: u32,
    /// The serial number of the virtual display that the stream shows.
    desk: Option<u32>,
    display_of: fn(u32) -> Option<u32>,
    desk_of: fn(u32) -> Option<u32>,
    out: Outbox,
    /// Goes through the tunnel also if there is a direct connection.
    tunnel: Option<HostMsg>,
    direct: Option<Direct>,
    rate: Rate,
    gate: Arc<Gate>,
    media: mpsc::Receiver<HostMsg>,
    stream: Option<Stream>,
    /// Images that were not encoded since the last Stats, which goes out at each second tick.
    skipped: u32,
    stats_tick: bool,
    /// What the viewer permits for all streams together.
    max_kbps: u32,
    /// By the number that the viewer selected.
    extras: BTreeMap<u8, Extra>,
    /// While the viewer plays the sound.
    mute: Option<Mute>,
    input: Option<Input>,
    files: Files,
    /// The file that goes to the viewer now.
    downloading: Option<u32>,
    /// Same channel as `files`, for results from blocking tasks.
    late: mpsc::Sender<HostMsg>,
    /// The viewer used FitDisplay, VirtualDisplayAdd or FillWindows.
    changed_displays: bool,
    /// The viewer closed the session, or a person at the Mac did.
    left: bool,
    /// What the viewer knows. It starts with "off".
    privacy: bool,
    exits: u32,
    list_displays: fn() -> Vec<Display>,
    displays: Vec<Display>,
    next_ping: u64,
    wanted: Arc<Wanted>,
    /// Starts with the first stream.
    windows: Option<Watcher>,
}

impl Desktop<'_> {
    fn new(
        settings: &Settings,
        files: mpsc::Sender<HostMsg>,
        list_displays: fn() -> Vec<Display>,
    ) -> Desktop<'_> {
        Desktop {
            settings,
            key: 0,
            grant: 0,
            controls: true,
            take: None,
            request: None,
            streaming: 0,
            desk: None,
            display_of: display::desk_id,
            desk_of: display::desk_of,
            out: Outbox::default(),
            tunnel: None,
            direct: None,
            rate: Rate::new(settings.max_kbps),
            gate: Arc::default(),
            media: mpsc::channel(1).1,
            stream: None,
            skipped: 0,
            stats_tick: false,
            max_kbps: settings.max_kbps,
            extras: BTreeMap::new(),
            mute: None,
            input: None,
            files: Files::new(files.clone()),
            downloading: None,
            late: files,
            changed_displays: false,
            left: false,
            privacy: false,
            exits: privacy::exits(),
            list_displays,
            displays: Vec::new(),
            next_ping: 0,
            wanted: Arc::default(),
            windows: None,
        }
    }

    fn send(&mut self, message: HostMsg) {
        self.out.control.push_back(message);
    }

    fn set_controls(&mut self, controls: bool) {
        if std::mem::replace(&mut self.controls, controls) == controls {
            return;
        }
        if !controls {
            if let Some(input) = &mut self.input {
                input.handle(&ViewerMsg::ReleaseAll);
            }
            self.mute = None;
            self.wanted.mode.store(0, Relaxed);
            self.extras.clear();
            self.share_kbps();
            let uploads = self.files.stop();
            for id in uploads.into_iter().chain(self.downloading.take()) {
                self.send(HostMsg::Common(Common::FileCancel { id }));
            }
        }
    }

    /// The display that the Mac selected for view mode. `None` if the viewer selects it, or if
    /// the new display is not there yet. Makes or removes the new display as necessary.
    fn assigned(&mut self) -> Option<u32> {
        if self.controls {
            return None;
        }
        let access = &self.settings.access;
        access.new_desk(self.grant);
        match access.get(self.grant)?.shows {
            Shows::New(_) => None,
            Shows::Desk(serial) => (self.display_of)(serial),
            Shows::Display(id) => {
                let main = self.displays.iter().find(|d| d.main);
                let found = self.displays.iter().find(|d| d.id == id).or(main);
                found.map(|d| d.id)
            }
        }
    }

    /// What view mode shows now: the main display until the selected one is there. Never a
    /// display that the viewer selects. `None` for a controller.
    fn view_target(&mut self) -> Option<u32> {
        let main = |d: &Desktop| d.displays.iter().find(|d| d.main).map_or(0, |d| d.id);
        (!self.controls).then(|| self.assigned().unwrap_or_else(|| main(self)))
    }

    /// Changes the stream after the Mac selected a different display, or made one again.
    fn follow_shows(&mut self) {
        let target = if self.controls {
            self.desk.and_then(self.display_of)
        } else {
            self.view_target()
        };
        let Some(target) = target else {
            return;
        };
        self.update_displays();
        if target == self.streaming || !self.displays.iter().any(|d| d.id == target) {
            return;
        }
        if self.controls {
            // The viewer asks for the stream.
            self.streaming = target;
            self.send(HostMsg::ActiveDisplay { display: target });
        } else if let Some(request) = self.request.clone() {
            self.start_stream(request);
        }
    }

    fn owns_displays(&mut self) {
        self.changed_displays = true;
        DISPLAY_OWNER.store(self.key, Relaxed);
    }

    /// The error is the code to close with.
    fn receive(&mut self, message: &[u8]) -> Result<(), u16> {
        match decode_viewer(message).map_err(|()| CLOSE_PROTOCOL)? {
            Some(ViewerMsg::Direct) => {
                let direct = self.direct.as_mut().ok_or(CLOSE_DIRECT_LOST)?;
                for message in direct.viewer_switched() {
                    self.receive(&message)?;
                }
            }
            Some(message) => self.handle(message),
            None => {}
        }
        Ok(())
    }

    /// `None` means that the direct connection failed. The error is the code to close with.
    fn direct_event(&mut self, event: Option<direct::Event>) -> Result<(), u16> {
        let Some(direct) = &mut self.direct else {
            return Ok(());
        };
        match event {
            Some(direct::Event::Answer(sdp)) => self.send(HostMsg::RtcAnswer { sdp }),
            Some(direct::Event::Path(mac, viewer)) => direct.path = Some((mac, viewer)),
            Some(direct::Event::Open) => {
                direct.on = true;
                self.tunnel = Some(HostMsg::Direct);
                self.rate.new_path();
                self.extras.values_mut().for_each(|e| e.rate.new_path());
            }
            Some(direct::Event::Message(message)) => {
                if let Some(message) = direct.in_order(message) {
                    self.receive(&message)?;
                }
            }
            // Messages are lost, so the viewer must start again.
            None if direct.in_use() => return Err(CLOSE_DIRECT_LOST),
            None => self.direct = None,
        }
        Ok(())
    }

    fn error(&mut self, text: String) {
        let code = NOTICE_ERROR;
        self.send(HostMsg::Notice { code, text });
    }

    fn permission_notices(&mut self, can_record: bool, can_control: bool) {
        for (granted, name) in [
            (can_record, "Screen Recording"),
            (can_control, "Accessibility"),
        ] {
            if !granted {
                self.send(HostMsg::Notice {
                    code: NOTICE_PERMISSION,
                    text: format!("{name} permission is missing. On the Mac, turn it on for expose-desk in System Settings > Privacy & Security."),
                });
            }
        }
    }

    fn update_displays(&mut self) {
        let displays = (self.list_displays)();
        if displays != self.displays {
            self.displays = displays.clone();
            self.send(HostMsg::Displays(displays));
        }
    }

    fn update_mute(&mut self) {
        if self.mute.as_mut().is_some_and(|m| !m.refresh()) {
            self.send(HostMsg::Notice {
                code: NOTICE_INFO,
                text: "The Mac cannot mute its sound output, so the sound also plays there.".into(),
            });
        }
    }

    fn tick(&mut self) {
        self.update_displays();
        self.follow_shows();
        self.update_mute();
        let on = privacy::is_on();
        if std::mem::replace(&mut self.privacy, on) != on {
            self.send(HostMsg::Privacy { on });
        }
        if let Some(stream) = &self.stream {
            let skipped = self.gate.skipped.swap(0, Relaxed);
            self.skipped += skipped;
            if let Some(kbps) = self.rate.adjust(skipped > 0) {
                stream.set_kbps(kbps);
            }
            self.stats_tick = !self.stats_tick;
            if self.stats_tick {
                self.send_stats();
            }
        }
        for extra in self.extras.values_mut() {
            let skipped = extra.gate.skipped.swap(0, Relaxed) > 0;
            if let Some(kbps) = extra.rate.adjust(skipped) {
                extra.stream.set_kbps(kbps);
            }
        }
    }

    fn send_stats(&mut self) {
        let path = self.direct.as_ref().filter(|d| d.on).and_then(|d| d.path);
        let (mac, viewer) = path
            .map(|(mac, viewer)| (mac.to_string(), viewer.to_string()))
            .unwrap_or_default();
        let stats = Stats {
            kbps: self.rate.kbps,
            max_kbps: self.rate.max_kbps,
            min_rtt_us: self.rate.min_rtt.unwrap_or_default().as_micros() as u32,
            in_flight: self.rate.in_flight() as u32,
            skipped: std::mem::take(&mut self.skipped) as u16,
            mac,
            viewer,
        };
        self.send(HostMsg::Stats(stats));
    }

    fn update_gate(&self) {
        self.gate.closed.store(self.rate.is_full(), Relaxed);
    }

    fn extra_message(&mut self, stream: u8, mut message: HostMsg) {
        let Some(extra) = self.extras.get_mut(&stream) else {
            return;
        };
        match &mut message {
            HostMsg::VideoFrame { frame, data, .. } => {
                *frame = extra.rate.sent_frame(data.len(), Instant::now());
                extra.gate.closed.store(extra.rate.is_full(), Relaxed);
            }
            HostMsg::VideoConfig { .. } => {}
            _ => return self.send(message),
        }
        let message = Box::new(message);
        self.out.media(HostMsg::Extra { stream, message });
    }

    fn handle_extra(&mut self, stream: u8, message: ViewerMsg) {
        if let ViewerMsg::StreamRequest(request) = message {
            return self.start_extra(stream, request);
        }
        let Some(extra) = self.extras.get_mut(&stream) else {
            return;
        };
        match message {
            ViewerMsg::FrameAck {
                frame,
                decode_queue,
            } => {
                extra.rate.acked_frame(frame, decode_queue, Instant::now());
                extra.gate.closed.store(extra.rate.is_full(), Relaxed);
            }
            ViewerMsg::KeyframeRequest => extra.stream.request_keyframe(),
            pointer => {
                if let Some(input) = &mut self.input {
                    let first = input.set_display(extra.display);
                    input.handle(&pointer);
                    input.set_display(first);
                }
            }
        }
    }

    fn start_extra(&mut self, stream: u8, mut request: StreamRequest) {
        // Keeps the frame number, so an old FrameAck cannot match a new frame.
        let old = self.extras.remove(&stream).map(|e| e.rate);
        self.out
            .video
            .retain(|m| !matches!(m, HostMsg::Extra { stream: s, .. } if *s == stream));
        let exists = self.displays.iter().any(|d| d.id == request.display);
        if exists && self.extras.len() < MAX_EXTRAS {
            request.fps = request.fps.clamp(1, self.settings.fps.max(1));
            request.max_kbps = self.max_kbps / (self.extras.len() as u32 + 2);
            request.audio = false;
            let (media_tx, media) = mpsc::channel(MEDIA_QUEUE);
            let gate = Arc::<Gate>::default();
            let mut rate = old.unwrap_or_else(|| Rate::new(request.max_kbps));
            rate.restart(request.max_kbps);
            match Stream::start(&request, media_tx, gate.clone()) {
                Ok(started) => {
                    started.set_kbps(rate.kbps);
                    let extra = Extra {
                        display: request.display,
                        stream: started,
                        media,
                        gate,
                        rate,
                    };
                    self.extras.insert(stream, extra);
                }
                Err(text) => self.error(text),
            }
        }
        self.share_kbps();
    }

    /// Each stream gets the same part. The next tick tells the encoders.
    fn share_kbps(&mut self) {
        let kbps = (self.max_kbps / (self.extras.len() as u32 + 1)).max(MIN_KBPS);
        self.rate.max_kbps = kbps;
        for extra in self.extras.values_mut() {
            extra.rate.max_kbps = kbps;
        }
    }

    fn media_message(&mut self, mut message: HostMsg) {
        if let HostMsg::VideoFrame { frame, data, .. } = &mut message {
            *frame = self.rate.sent_frame(data.len(), Instant::now());
            self.update_gate();
        }
        self.out.media(message);
    }

    /// The viewer answers the ping when it has the chunk. This limits the file data in flight.
    fn file_message(&mut self, message: HostMsg) {
        match &message {
            // It waited while the viewer lost the control.
            HostMsg::Common(
                Common::FileBegin { .. } | Common::FileChunk { .. } | Common::FileEnd { .. },
            ) if !self.controls => return,
            HostMsg::Common(Common::FileBegin { id, .. }) => self.downloading = Some(*id),
            HostMsg::Common(Common::FileEnd { id } | Common::FileCancel { id })
                if self.downloading == Some(*id) =>
            {
                self.downloading = None
            }
            _ => {}
        }
        let chunk = match &message {
            HostMsg::Common(Common::FileChunk { data, .. }) => Some(data.len()),
            _ => None,
        };
        self.send(message);
        if let Some(len) = chunk {
            self.next_ping += 1;
            self.rate.sent_file(self.next_ping, len);
            self.send(HostMsg::Common(Common::Ping(self.next_ping)));
        }
    }

    fn handle(&mut self, message: ViewerMsg) {
        if !self.controls && !view_mode_allows(&message) {
            // A file that the viewer sends must not wait forever.
            if let ViewerMsg::Common(Common::FileBegin { id, .. }) = message {
                self.send(HostMsg::Common(Common::FileCancel { id }));
            }
            return;
        }
        match message {
            ViewerMsg::StreamRequest(request) => self.start_stream(request),
            ViewerMsg::Extra { stream, message } => self.handle_extra(stream, *message),
            ViewerMsg::FrameAck {
                frame,
                decode_queue,
            } => {
                self.rate.acked_frame(frame, decode_queue, Instant::now());
                self.update_gate();
            }
            ViewerMsg::KeyframeRequest => {
                if let Some(stream) = &self.stream {
                    stream.request_keyframe();
                }
            }
            ViewerMsg::FileRequest => {
                if self.settings.files {
                    self.files.send_copied();
                } else {
                    self.error(FILES_OFF.into());
                }
            }
            ViewerMsg::VirtualDisplayAdd {
                w,
                h,
                fps,
                hidpi,
                keep: true,
            } => {
                let desk = Desk::new((w, h, fps), hidpi);
                self.settings.access.add_desk(desk);
            }
            ViewerMsg::VirtualDisplayAdd {
                w, h, fps, hidpi, ..
            } => {
                self.owns_displays();
                // This can take 1 s. The next tick finds the new display.
                let out = self.late.clone();
                spawn_blocking(move || {
                    if let Err(text) = display::add_virtual(w, h, fps, hidpi) {
                        let code = NOTICE_ERROR;
                        let _ = out.blocking_send(HostMsg::Notice { code, text });
                    }
                });
            }
            ViewerMsg::Privacy { on } => {
                let out = self.late.clone();
                spawn_blocking(move || {
                    if let Err(text) = privacy::set(on) {
                        let code = NOTICE_ERROR;
                        let _ = out.blocking_send(HostMsg::Notice { code, text });
                    }
                });
            }
            ViewerMsg::FitDisplay {
                display,
                w,
                h,
                fps,
                all,
            } => {
                let desk = (self.desk_of)(display).filter(|_| w > 0 && !all);
                if let Some(serial) = desk {
                    let access = &self.settings.access;
                    access.take_desk(serial, self.grant, (w, h, fps));
                } else {
                    self.owns_displays();
                    display::want_fit((w > 0).then_some(((display, all), (w, h, fps))));
                    let out = self.late.clone();
                    spawn_blocking(move || {
                        if let Err(text) = display::apply_fit() {
                            let code = NOTICE_ERROR;
                            let _ = out.blocking_send(HostMsg::Notice { code, text });
                        }
                    });
                }
            }
            ViewerMsg::VirtualDisplayRemove { display } => {
                match (self.desk_of)(display) {
                    Some(serial) => self.settings.access.remove_desk(serial),
                    None => display::remove_virtual(display),
                }
                self.update_displays();
            }
            ViewerMsg::ArrangeDisplays(list) => {
                let out = self.late.clone();
                spawn_blocking(move || {
                    if let Err(text) = display::arrange(&list) {
                        let code = NOTICE_ERROR;
                        let _ = out.blocking_send(HostMsg::Notice { code, text });
                    }
                });
            }
            ViewerMsg::WatchWindows { mode } => self.wanted.mode.store(mode, Relaxed),
            ViewerMsg::FillWindows { on } => {
                self.owns_displays();
                windows::want_fill(on);
                if !on {
                    spawn_blocking(windows::restore);
                }
            }
            ViewerMsg::ShowApps => drop(spawn_blocking(windows::show_apps)),
            // A new one cannot replace one that is in use: messages would be lost.
            ViewerMsg::RtcOffer { stun, sdp } => {
                if !self.direct.as_ref().is_some_and(Direct::in_use) {
                    self.direct = Some(Direct::start(sdp, stun));
                }
            }
            ViewerMsg::AddCode(code) => self.settings.access.add_code(self.grant, code),
            ViewerMsg::SetControl { on } => {
                if let Some(take) = &self.take {
                    let _ = take.try_send((self.key, on));
                }
            }
            ViewerMsg::ScreenSize { w, h, fps } => {
                self.settings.access.set_screen(self.grant, (w, h, fps));
                self.follow_shows();
            }
            ViewerMsg::ActivateWindow { window } => {
                self.change_window(move || windows::activate(window));
            }
            ViewerMsg::PlaceWindow {
                window,
                display,
                half,
            } => self.change_window(move || windows::place(window, display, half)),
            ViewerMsg::EndWindow { window, end } => {
                self.change_window(move || windows::end(window, end));
            }
            ViewerMsg::Common(message) => self.handle_common(message),
            input => {
                if let Some(target) = &mut self.input {
                    target.handle(&input);
                }
            }
        }
    }

    /// Runs `change`, and tells the viewer the display of the window or the error.
    fn change_window(&self, change: impl FnOnce() -> Result<Option<u32>, String> + Send + 'static) {
        let out = self.late.clone();
        spawn_blocking(move || {
            // It can be the active window already, and then the watcher sees no change.
            let message = match change() {
                Ok(display) => display.map(|display| HostMsg::ActiveDisplay { display }),
                Err(text) => {
                    let code = NOTICE_ERROR;
                    Some(HostMsg::Notice { code, text })
                }
            };
            if let Some(message) = message {
                let _ = out.blocking_send(message);
            }
        });
    }

    fn handle_common(&mut self, message: Common) {
        match message {
            Common::Clipboard(text) => {
                if self.settings.clipboard {
                    clipboard::set(&text);
                }
            }
            Common::Ping(value) => self.send(HostMsg::Common(Common::Pong(value))),
            Common::Pong(value) => self.rate.acked_file(value),
            file if self.settings.files => self.files.handle(file),
            Common::FileBegin { id, .. } => {
                self.error(FILES_OFF.into());
                self.send(HostMsg::Common(Common::FileCancel { id }));
            }
            _ => {}
        }
    }

    fn start_stream(&mut self, mut request: StreamRequest) {
        self.request = Some(request.clone());
        if let Some(display) = self.view_target() {
            request.display = display;
        }
        // Stop the old stream first, and drop what it made.
        self.stream = None;
        self.out.clear_media();
        self.gate = Arc::default();

        // Screen-off trackpad/keyboard mode: controller requested no video stream.
        if self.controls && request.fps == 0 && request.max_w == 0 && request.max_h == 0 {
            if self.streaming == 0 {
                if let Some(main) = self.displays.iter().find(|d| d.main) {
                    self.streaming = main.id;
                }
            }
            return;
        }

        let wanted = |d: &&Display| d.id == request.display;
        let main = || self.displays.iter().find(|d| d.main);
        let Some(display) = self.displays.iter().find(wanted).or_else(main) else {
            return self.error("This Mac has no display.".into());
        };
        request.display = display.id;
        self.streaming = display.id;
        // While the Mac makes a display again, the viewer asks for a different one.
        let desk = (self.desk_of)(display.id);
        if desk.is_some() || self.desk.and_then(self.display_of).is_some() {
            self.desk = desk;
        }
        self.wanted.display.store(display.id, Relaxed);
        self.windows
            .get_or_insert_with(|| Watcher::start(self.wanted.clone(), self.late.clone()));
        request.fps = request.fps.clamp(1, self.settings.fps.max(1));
        request.max_kbps = request.max_kbps.min(self.settings.max_kbps);
        request.audio &= self.settings.audio;
        self.rate.restart(request.max_kbps);
        self.max_kbps = request.max_kbps;
        self.share_kbps();

        match &mut self.input {
            Some(input) => {
                input.set_display(request.display);
            }
            None => self.input = Some(Input::new(request.display)),
        }
        let (media_tx, media) = mpsc::channel(MEDIA_QUEUE);
        self.media = media;
        match Stream::start(&request, media_tx, self.gate.clone()) {
            Ok(stream) => {
                stream.set_kbps(self.rate.kbps);
                self.stream = Some(stream);
            }
            Err(text) => self.error(text),
        }
        if request.audio && self.controls && self.stream.is_some() {
            self.mute.get_or_insert_default();
        } else {
            self.mute = None;
        }
        self.update_mute();
    }
}

impl Drop for Desktop<'_> {
    fn drop(&mut self) {
        let delay = if self.left {
            Duration::ZERO
        } else {
            DISPLAY_GRACE
        };
        if self.changed_displays && DISPLAY_OWNER.load(Relaxed) == self.key {
            display::release(delay);
        }
    }
}

/// A viewer in view mode cannot change anything on the Mac, except for its own display.
fn view_mode_allows(message: &ViewerMsg) -> bool {
    matches!(
        message,
        ViewerMsg::StreamRequest(_)
            | ViewerMsg::FrameAck { .. }
            | ViewerMsg::KeyframeRequest
            | ViewerMsg::RtcOffer { .. }
            | ViewerMsg::AddCode(_)
            | ViewerMsg::SetControl { .. }
            | ViewerMsg::ScreenSize { .. }
            | ViewerMsg::Common(Common::Ping(_) | Common::Pong(_))
    )
}

/// Messages that wait, by priority. Files stay in their channel.
#[derive(Default)]
struct Outbox {
    control: VecDeque<HostMsg>,
    audio: VecDeque<HostMsg>,
    video: VecDeque<HostMsg>,
}

impl Outbox {
    fn media(&mut self, message: HostMsg) {
        match message {
            HostMsg::AudioFrame { .. } if self.audio.len() >= MAX_AUDIO_QUEUE => {}
            HostMsg::AudioConfig { .. } | HostMsg::AudioFrame { .. } => {
                self.audio.push_back(message)
            }
            _ => self.video.push_back(message),
        }
    }

    /// Not the video of the extra displays, because their streams continue.
    fn clear_media(&mut self) {
        self.audio.clear();
        self.video.retain(|m| matches!(m, HostMsg::Extra { .. }));
    }

    fn pop(&mut self) -> Option<HostMsg> {
        let queues = [&mut self.control, &mut self.audio, &mut self.video];
        queues.into_iter().find_map(VecDeque::pop_front)
    }
}

// ── Rate control ─────────────────────────────────────────────────────────────

const MIN_KBPS: u32 = 300;
const START_KBPS: u32 = 5000;
const SLOW_DECODE_QUEUE: u8 = 3;

/// Frames that wait longer than this in the network fill a queue there.
const MAX_WAIT: Duration = Duration::from_millis(80);
/// One frame alone can be slow because it is large.
const MIN_SAMPLES: u32 = 5;
/// After this number of ticks without congestion, the bitrate rises fast.
const CALM_TICKS: u32 = 10;
/// The round-trip time without a queue is measured again after this number of ticks with samples.
const RTT_TICKS: u32 = 20;

/// See "Rate control" in `spec/architecture.md`. No I/O.
struct Rate {
    max_kbps: u32,
    kbps: u32,
    min_rtt: Option<Duration>,
    /// The minimum since `rtt_ticks` started, for the time after it.
    next_min_rtt: Option<Duration>,
    rtt_ticks: u32,
    /// Since the last tick: bytes and number of the frames with FrameAck, and their minimum round-trip time.
    acked: usize,
    samples: u32,
    tick_rtt: Duration,
    /// Ticks without congestion.
    calm_ticks: u32,
    /// Frame number, size and send time of the frames without FrameAck.
    frames: VecDeque<(u32, usize, Instant)>,
    /// Ping value and size of the file chunks without Pong.
    chunks: VecDeque<(u64, usize)>,
    /// Continues when the stream restarts, so an old FrameAck cannot match a new frame.
    next_frame: u32,
    decode_queue: u8,
    skipped_before: bool,
}

impl Rate {
    fn new(max_kbps: u32) -> Rate {
        let max_kbps = max_kbps.max(MIN_KBPS);
        Rate {
            max_kbps,
            kbps: max_kbps.min(START_KBPS),
            min_rtt: None,
            next_min_rtt: None,
            rtt_ticks: 0,
            acked: 0,
            samples: 0,
            tick_rtt: Duration::MAX,
            calm_ticks: CALM_TICKS,
            frames: VecDeque::new(),
            chunks: VecDeque::new(),
            next_frame: 0,
            decode_queue: 0,
            skipped_before: false,
        }
    }

    fn restart(&mut self, max_kbps: u32) {
        self.max_kbps = max_kbps.max(MIN_KBPS);
        self.kbps = self.kbps.min(self.max_kbps);
        self.frames.clear();
        self.decode_queue = 0;
        self.skipped_before = false;
    }

    /// The connection changed, so the measured values are not correct now.
    fn new_path(&mut self) {
        self.min_rtt = None;
        self.next_min_rtt = None;
        self.calm_ticks = CALM_TICKS;
    }

    /// Returns the frame number to send.
    fn sent_frame(&mut self, bytes: usize, now: Instant) -> u32 {
        let frame = self.next_frame;
        self.next_frame = frame.wrapping_add(1);
        self.frames.push_back((frame, bytes, now));
        frame
    }

    fn acked_frame(&mut self, frame: u32, decode_queue: u8, now: Instant) {
        self.decode_queue = decode_queue;
        while let Some(&(first, bytes, sent)) = self.frames.front() {
            if first > frame {
                break;
            }
            if first == frame {
                let rtt = now - sent;
                for min in [&mut self.min_rtt, &mut self.next_min_rtt] {
                    *min = Some(min.map_or(rtt, |min| min.min(rtt)));
                }
                self.tick_rtt = self.tick_rtt.min(rtt);
                self.samples += 1;
            }
            self.acked += bytes;
            self.frames.pop_front();
        }
    }

    fn sent_file(&mut self, ping: u64, bytes: usize) {
        self.chunks.push_back((ping, bytes));
    }

    fn acked_file(&mut self, ping: u64) {
        while self.chunks.front().is_some_and(|&(first, _)| first <= ping) {
            self.chunks.pop_front();
        }
    }

    fn is_idle(&self) -> bool {
        self.frames.is_empty()
    }

    fn decoder_is_slow(&self) -> bool {
        self.decode_queue > SLOW_DECODE_QUEUE
    }

    /// True if the next image must wait.
    fn is_full(&self) -> bool {
        !self.is_idle() && (!self.has_room() || self.decoder_is_slow())
    }

    /// In bytes: bitrate × (minimum round-trip time + 100 ms).
    fn limit(&self) -> usize {
        let time = self.min_rtt.unwrap_or_default() + Duration::from_millis(100);
        self.kbps as usize * time.as_millis() as usize / 8
    }

    fn in_flight(&self) -> usize {
        self.frames.iter().map(|f| f.1).sum()
    }

    fn has_room(&self) -> bool {
        self.in_flight() < self.limit()
    }

    /// Half the limit, and not part of it. If files could fill the limit, video would stop.
    fn has_room_for_file(&self) -> bool {
        self.chunks.iter().map(|c| c.1).sum::<usize>() < self.limit() / 2
    }

    /// Call on each tick. Returns the bitrate if it changed.
    fn adjust(&mut self, skipped: bool) -> Option<u32> {
        let delivered = (self.acked * 8 / TICK.as_millis() as usize) as u32;
        let wait = self
            .tick_rtt
            .saturating_sub(self.min_rtt.unwrap_or_default());
        let waits = self.samples >= MIN_SAMPLES && wait > MAX_WAIT;
        let congested = waits || (skipped && self.skipped_before);
        // Not two times in a row, because the queue needs time to become empty.
        let reduce = congested && self.calm_ticks > 0;
        self.calm_ticks = if reduce { 0 } else { self.calm_ticks + 1 };
        let kbps = if reduce {
            // What arrived is what the network can do.
            (delivered / 10 * 9).clamp(self.kbps / 2, self.kbps / 20 * 17)
        } else if congested || skipped {
            self.kbps
        } else if delivered < self.kbps / 2 {
            // The screen does not use the bitrate, so nobody knows if the network can do more.
            self.kbps + self.kbps / 50
        } else {
            self.kbps + self.kbps / if self.calm_ticks > CALM_TICKS { 6 } else { 20 }
        };
        self.skipped_before = skipped;
        if self.samples > 0 {
            self.rtt_ticks += 1;
            if self.rtt_ticks == RTT_TICKS {
                self.rtt_ticks = 0;
                self.min_rtt = self.next_min_rtt.take();
            }
        }
        self.acked = 0;
        self.samples = 0;
        self.tick_rtt = Duration::MAX;
        let kbps = kbps.clamp(MIN_KBPS, self.max_kbps);
        let changed = kbps != self.kbps;
        self.kbps = kbps;
        changed.then_some(kbps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::{Invite, Shows, CODE_LIFE};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_tungstenite::tungstenite::protocol::Role;

    const MS: Duration = Duration::from_millis(1);

    /// Files and clipboard are off, because tests run on a live desktop.
    fn settings() -> Settings {
        Settings {
            server_url: String::new(),
            viewer_origin: None,
            local_mode: crate::local::Mode::Off,
            local_port: 8443,
            local_mtls: false,
            fps: 60,
            max_kbps: 4000,
            audio: false,
            files: false,
            clipboard: false,
            multiple: false,
            access: Access::default(),
        }
    }

    #[test]
    fn a_viewer_can_add_a_code() {
        let settings = settings();
        let access = &settings.access;
        let code = access.invite(Invite::default(), CODE_LIFE);
        let grant = access.login(|s| s == code).unwrap().0;
        let mut desktop = Desktop::new(&settings, mpsc::channel(1).0, Vec::new);
        desktop.grant = grant.id;
        desktop.controls = false;
        desktop.handle(ViewerMsg::AddCode("own".into()));
        assert_eq!(access.login(|s| s == "own").unwrap().0.id, grant.id);
        assert!(access.login(|s| s == "own").is_none());
    }

    #[test]
    fn view_mode_changes_nothing_on_the_mac() {
        let settings = settings();
        let mut desktop = Desktop::new(&settings, mpsc::channel(1).0, Vec::new);
        desktop.set_controls(false);
        for message in [
            ViewerMsg::Key {
                keycode: 0,
                down: true,
            },
            ViewerMsg::Privacy { on: true },
            ViewerMsg::FileRequest,
            ViewerMsg::FillWindows { on: true },
            ViewerMsg::ArrangeDisplays(Vec::new()),
            ViewerMsg::WatchWindows { mode: 2 },
            ViewerMsg::Common(Common::Clipboard("x".into())),
            ViewerMsg::Extra {
                stream: 1,
                message: Box::new(ViewerMsg::PointerMove { x: 0, y: 0 }),
            },
        ] {
            assert!(!view_mode_allows(&message), "{message:?}");
            desktop.handle(message);
        }
        assert_eq!(desktop.out.pop(), None);
        assert!(!desktop.changed_displays);
        assert_eq!(desktop.wanted.mode.load(Relaxed), 0);
        desktop.handle(ViewerMsg::Common(Common::FileBegin {
            id: 1,
            size: 1,
            name: "a".into(),
        }));
        let cancel = HostMsg::Common(Common::FileCancel { id: 1 });
        assert_eq!(desktop.out.pop(), Some(cancel));
    }

    #[test]
    fn the_mac_selects_the_display_in_view_mode() {
        let settings = settings();
        let access = &settings.access;
        let code = access.invite(Invite::default(), CODE_LIFE);
        let grant = access.login(|s| s == code).unwrap().0;
        access.set_shows(grant.id, Shows::Display(2));
        let display = |id| Display {
            id,
            w: 1,
            h: 1,
            main: id == 1,
            is_virtual: false,
            fit: false,
            name: String::new(),
        };
        let mut desktop = Desktop::new(&settings, mpsc::channel(1).0, Vec::new);
        desktop.grant = grant.id;
        desktop.displays = vec![display(1), display(2)];
        assert_eq!(desktop.assigned(), None, "the viewer selects");
        assert_eq!(desktop.view_target(), None);
        desktop.controls = false;
        assert_eq!(desktop.assigned(), Some(2));
        access.set_shows(grant.id, Shows::New(0));
        assert_eq!(desktop.view_target(), Some(1), "not the viewer's choice");
        access.set_shows(grant.id, Shows::Display(2));
        // A display that is gone.
        access.set_shows(grant.id, Shows::Display(9));
        assert_eq!(desktop.assigned(), Some(1));
    }

    #[test]
    fn the_controller_gives_a_virtual_display_its_screen() {
        let settings = settings();
        let access = &settings.access;
        let code = access.invite(Invite::default(), CODE_LIFE);
        let grant = access.login(|s| s == code).unwrap().0.id;
        access.set_screen(grant, (1180, 776, 60));
        access.set_shows(grant, Shows::New(0));
        access.new_desk(grant);
        let serial = access.desks()[0].serial;
        let mut desktop = Desktop::new(&settings, mpsc::channel(1).0, Vec::new);
        desktop.grant = grant + 1;
        desktop.desk_of = |id| (id == 7).then_some(1);
        // FitDisplay for display 7, 1000 x 700 points.
        let mut message = vec![0x52];
        message.extend(7u32.to_be_bytes());
        message.extend(1000u16.to_be_bytes());
        message.extend(700u16.to_be_bytes());
        message.extend([30, 0]);
        desktop.receive(&message).unwrap();
        let desk = access.desks()[0].clone();
        assert_eq!(desk.serial, serial);
        assert_eq!((desk.w, desk.h, desk.follows), (1000, 700, grant + 1));
        assert!(!desktop.changed_displays, "no fit display");
    }

    #[test]
    fn a_right_from_the_mac_gives_the_control() {
        let access = Access::default();
        let code = access.invite(Invite::default(), CODE_LIFE);
        let grant = access.login(|s| s == code).unwrap().0.id;
        let (role, watched) = watch::channel(super::Role {
            may_control: false,
            controls: false,
        });
        let viewers = [Connected {
            key: 1,
            grant,
            end: None,
            role,
        }];
        let now = || (watched.borrow().may_control, watched.borrow().controls);
        access.set_control(grant, true);
        assert!(apply_access(&viewers, &access).is_empty());
        assert_eq!(now(), (true, true));
        access.set_control(grant, false);
        apply_access(&viewers, &access);
        assert_eq!(now(), (false, false));
        access.revoke(grant);
        assert_eq!(apply_access(&viewers, &access), [(1, CLOSE_REVOKED)]);
    }

    #[test]
    fn only_one_viewer_controls() {
        let viewer = |key, may_control| Connected {
            key,
            grant: 0,
            end: None,
            role: watch::channel(super::Role {
                may_control,
                controls: false,
            })
            .0,
        };
        let viewers = [viewer(1, true), viewer(2, true), viewer(3, false)];
        let controls = || viewers.iter().map(|v| v.role.borrow().controls);
        give_control(&viewers, Some(1));
        give_control(&viewers, Some(2));
        assert!(controls().eq([false, true, false]));
        give_control(&viewers, Some(3));
        assert!(controls().eq([false, false, false]));
    }

    #[test]
    fn a_viewer_without_the_right_cannot_take_the_control_away() {
        let viewer = |key, may_control| Connected {
            key,
            grant: 0,
            end: None,
            role: watch::channel(super::Role {
                may_control,
                controls: false,
            })
            .0,
        };
        let viewers = [viewer(1, true), viewer(2, false)];
        let controls = || viewers.iter().map(|v| v.role.borrow().controls);
        take_control(&viewers, 1, true);
        take_control(&viewers, 2, true);
        take_control(&viewers, 2, false);
        assert!(controls().eq([true, false]));
        take_control(&viewers, 1, false);
        assert!(controls().eq([false, false]));
    }

    #[test]
    fn a_lost_control_ends_the_download() {
        let settings = settings();
        let mut desktop = Desktop::new(&settings, mpsc::channel(1).0, Vec::new);
        let begin = Common::FileBegin {
            id: 9,
            size: 1,
            name: "a".into(),
        };
        desktop.file_message(HostMsg::Common(begin));
        assert!(desktop.out.pop().is_some());
        desktop.set_controls(false);
        let cancel = HostMsg::Common(Common::FileCancel { id: 9 });
        assert_eq!(desktop.out.pop(), Some(cancel));
        desktop.file_message(HostMsg::Common(Common::FileChunk {
            id: 9,
            data: vec![0],
        }));
        assert_eq!(desktop.out.pop(), None);
    }

    #[test]
    fn in_flight_limit_follows_bitrate_and_round_trip_time() {
        let now = Instant::now();
        let mut rate = Rate::new(4000);
        // 4000 kbit/s × 100 ms = 50 kB before the first sample.
        assert_eq!(rate.sent_frame(49_999, now), 0);
        assert!(rate.has_room());
        assert_eq!(rate.sent_frame(1, now), 1);
        assert!(!rate.has_room());
        // 4000 kbit/s × 150 ms = 75 kB. A later, slower sample does not change it.
        rate.acked_frame(0, 0, now + 50 * MS);
        rate.acked_frame(1, 0, now + 90 * MS);
        assert!(rate.is_idle());
        rate.sent_frame(74_999, now);
        assert!(rate.has_room());
        rate.sent_file(1, 37_499);
        assert!(rate.has_room_for_file());
        rate.sent_file(2, 1);
        assert!(!rate.has_room_for_file());
        assert!(rate.has_room(), "files do not stop video");
        rate.acked_file(2);
        assert!(rate.has_room_for_file());
    }

    #[test]
    fn one_ack_covers_older_frames_and_ignores_old_streams() {
        let now = Instant::now();
        let mut rate = Rate::new(4000);
        for _ in 0..3 {
            rate.sent_frame(1000, now);
        }
        rate.acked_frame(1, 0, now + MS);
        assert_eq!(rate.frames.len(), 1);
        rate.restart(4000);
        assert_eq!(rate.sent_frame(1000, now), 3);
        rate.acked_frame(2, 0, now + MS);
        assert!(!rate.is_idle());
    }

    #[test]
    fn bitrate_follows_what_the_network_delivers() {
        let now = Instant::now();
        /// 10 frames in one tick.
        fn tick(rate: &mut Rate, kbps: usize, rtt: Duration, now: Instant) {
            for _ in 0..10 {
                let frame = rate.sent_frame(kbps * TICK.as_millis() as usize / 80, now);
                rate.acked_frame(frame, 0, now + rtt);
            }
        }
        let mut rate = Rate::new(20_000);
        assert_eq!(rate.kbps, START_KBPS);
        tick(&mut rate, 4000, 20 * MS, now);
        assert_eq!(rate.adjust(false), Some(5833), "fast at the start");
        tick(&mut rate, 4000, 20 * MS, now);
        assert_eq!(rate.adjust(true), None, "one time is not enough");
        tick(&mut rate, 4000, 20 * MS, now);
        assert_eq!(rate.adjust(true), Some(3600), "skips continue");
        tick(&mut rate, 3400, 90 * MS, now);
        assert_eq!(rate.adjust(false), Some(3780), "slower after that");
        tick(&mut rate, 3400, 101 * MS, now);
        assert_eq!(rate.adjust(false), Some(3060), "a queue in the network");
        tick(&mut rate, 3400, 101 * MS, now);
        assert_eq!(rate.adjust(false), None, "the queue becomes empty");
        assert_eq!(rate.adjust(false), Some(3121), "a static screen");
        rate.new_path();
        tick(&mut rate, 3000, 200 * MS, now);
        assert_eq!(
            rate.adjust(false),
            Some(3641),
            "the new path is only longer"
        );
    }

    #[test]
    fn a_longer_route_is_not_a_queue_forever() {
        let now = Instant::now();
        let mut rate = Rate::new(20_000);
        let frame = rate.sent_frame(1, now);
        rate.acked_frame(frame, 0, now + MS);
        for _ in 0..2 * RTT_TICKS {
            for _ in 0..MIN_SAMPLES {
                let frame = rate.sent_frame(1, now);
                rate.acked_frame(frame, 0, now + 200 * MS);
            }
            rate.adjust(false);
        }
        assert_eq!(rate.min_rtt, Some(200 * MS));
    }

    #[test]
    fn bitrate_stays_in_its_limits() {
        let mut rate = Rate::new(20_000);
        for _ in 0..20 {
            rate.adjust(true);
        }
        assert_eq!(rate.kbps, MIN_KBPS);
        for _ in 0..1000 {
            rate.adjust(false);
        }
        assert_eq!(rate.kbps, 20_000);
        rate.restart(1000);
        assert_eq!(rate.kbps, 1000);
        assert_eq!(rate.adjust(false), None);
    }

    #[test]
    fn control_then_audio_then_video() {
        let video = HostMsg::VideoFrame {
            frame: 0,
            time: 0,
            key: true,
            data: vec![],
        };
        let audio = HostMsg::AudioFrame {
            time: 0,
            data: vec![],
        };
        let control = HostMsg::Common(Common::Pong(1));
        let mut out = Outbox::default();
        out.media(video.clone());
        for _ in 0..MAX_AUDIO_QUEUE + 5 {
            out.media(audio.clone());
        }
        out.control.push_back(control.clone());
        assert_eq!(out.pop(), Some(control));
        for _ in 0..MAX_AUDIO_QUEUE {
            assert_eq!(out.pop(), Some(audio.clone()));
        }
        assert_eq!(out.pop(), Some(video));
        assert_eq!(out.pop(), None);
    }

    #[test]
    fn files_off_answers_requests_and_ignores_the_rest() {
        let settings = settings();
        let (files, mut files_out) = mpsc::channel(1);
        let mut desktop = Desktop::new(&settings, files, Vec::new);
        let notice = HostMsg::Notice {
            code: NOTICE_ERROR,
            text: FILES_OFF.into(),
        };
        desktop.handle(ViewerMsg::Common(Common::FileBegin {
            id: 5,
            size: 1,
            name: "a".into(),
        }));
        let cancel = HostMsg::Common(Common::FileCancel { id: 5 });
        assert_eq!(desktop.out.pop(), Some(notice.clone()));
        assert_eq!(desktop.out.pop(), Some(cancel));
        desktop.handle(ViewerMsg::FileRequest);
        assert_eq!(desktop.out.pop(), Some(notice));
        for ignored in [
            Common::FileChunk {
                id: 5,
                data: vec![1],
            },
            Common::FileEnd { id: 5 },
            Common::FileCancel { id: 5 },
            Common::FileAck { id: 5, received: 1 },
        ] {
            desktop.handle(ViewerMsg::Common(ignored));
        }
        assert_eq!(desktop.out.pop(), None);
        assert!(files_out.try_recv().is_err());
    }

    #[tokio::test]
    async fn silent_login_ends_with_a_protocol_error() {
        let settings = settings();
        let limits = Limits {
            logins: Semaphore::new(1),
            next_proof: Mutex::new(Instant::now()),
            timeout: 20 * MS,
        };
        let (host, mut viewer) = tokio::io::duplex(4096);
        let request = "GET /ws HTTP/1.1\r\nHost: a\r\nOrigin: https://a\r\nUpgrade: websocket\r\n\
            Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n";
        let silent = async {
            viewer.write_all(request.as_bytes()).await.unwrap();
            let mut head = [0; 129];
            viewer.read_exact(&mut head).await.unwrap();
            assert!(head.ends_with(b"\r\n\r\n"));
            let mut ws = WebSocketStream::from_raw_socket(viewer, Role::Client, None).await;
            match ws.next().await {
                Some(Ok(Message::Close(Some(frame)))) => {
                    assert_eq!(frame.code, CLOSE_PROTOCOL.into())
                }
                other => panic!("unexpected {other:?}"),
            }
        };
        let (channel, ()) = tokio::join!(visit(host, None, &settings, &limits), silent);
        assert!(channel.is_none());
    }

    #[test]
    fn one_notice_for_each_missing_permission() {
        let settings = settings();
        let mut desktop = Desktop::new(&settings, mpsc::channel(1).0, Vec::new);
        desktop.permission_notices(true, true);
        assert_eq!(desktop.out.pop(), None);
        desktop.permission_notices(false, false);
        for name in ["Screen Recording", "Accessibility"] {
            match desktop.out.pop() {
                Some(HostMsg::Notice { code, text }) => {
                    assert_eq!(code, NOTICE_PERMISSION);
                    assert!(text.starts_with(name));
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(desktop.out.pop(), None);
    }

    /// Runs for at most 600 ms, with a ping each 50 ms and a limit of 200 ms.
    async fn exchange_with_viewer(answers: bool) -> Option<u16> {
        let (host, viewer) = tokio::io::duplex(4096);
        let mut channel = Channel {
            ws: WebSocketStream::from_raw_socket(host, Role::Server, None).await,
            from_viewer: Cipher::new(&[1; 32]),
            to_viewer: Cipher::new(&[2; 32]),
            key: 0,
            grant: 0,
            role: watch::channel(super::Role {
                may_control: true,
                controls: true,
            })
            .1,
            take: mpsc::channel(1).0,
        };
        let settings = settings();
        let (files, files_rx) = mpsc::channel(1);
        let desktop = Desktop::new(&settings, files, Vec::new);
        let viewer = async {
            let mut ws = WebSocketStream::from_raw_socket(viewer, Role::Client, None).await;
            let (mut seal, mut open) = (Cipher::new(&[1; 32]), Cipher::new(&[2; 32]));
            while let Some(Ok(Message::Binary(record))) = ws.next().await {
                let mut message = open.open(record.into()).unwrap();
                assert_eq!(message[0], 0x60, "only pings");
                if answers {
                    message[0] = 0x61;
                    let record = seal.seal(message);
                    ws.send(Message::Binary(record.into())).await.unwrap();
                }
            }
            pending::<u16>().await
        };
        let session = exchange(&mut channel, desktop, files_rx, 50 * MS, 200 * MS);
        let both = async {
            tokio::select! {
                code = session => code,
                code = viewer => code,
            }
        };
        timeout(600 * MS, both).await.ok()
    }

    #[tokio::test]
    async fn only_a_dead_viewer_is_ended() {
        assert_eq!(exchange_with_viewer(false).await, Some(CLOSE_NORMAL));
        assert_eq!(exchange_with_viewer(true).await, None);
    }
}
