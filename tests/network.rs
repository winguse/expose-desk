//! Tunnel, HTTP, login and records against a real expose-server.
//! The viewer here follows `spec/protocol.md` and does not use `expose_desk::crypto`.
//!
//! These tests run on a live desktop. They use an echo session and never the real one,
//! so nothing here can reach the input, clipboard or file modules.

use expose_desk::{
    access::{Access, Invite, CODE_LIFE},
    session::{run_with, Channel, Command, Settings, Status},
    tunnel::TunnelState,
};
use futures_util::{SinkExt, StreamExt};
use ring::{aead, agreement, digest, hkdf, hmac, rand::SystemRandom};
use std::{io::BufRead, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, watch},
    task::JoinHandle,
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    client_async,
    tungstenite::{client::IntoClientRequest, Error, Message},
    WebSocketStream,
};

const TOKEN: &str = "test-token";
const CHILD_URL: &str = "EXPOSE_DESK_TEST_CHILD_URL";

// ── Server and host ──────────────────────────────────────────────────────────

async fn server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(expose_server::run_server(listener, TOKEN.into()));
    addr
}

/// A session that returns each message.
async fn echo(channel: &mut Channel, _: &Settings) -> u16 {
    loop {
        match channel.receive().await {
            Ok(message) => {
                if let Err(code) = channel.send(message).await {
                    return code;
                }
            }
            Err(code) => return code,
        }
    }
}

struct Host {
    access: Access,
    status: watch::Receiver<Status>,
    commands: mpsc::Sender<Command>,
    task: JoinHandle<()>,
}

/// `multiple`: a new viewer joins the others.
fn host(server_url: String, multiple: bool) -> Host {
    let access = Access::default();
    let settings = Settings {
        multiple,
        access: access.clone(),
        server_url,
        viewer_origin: None,
        local_mode: expose_desk::local::Mode::Off,
        local_port: 8443,
        local_mtls: false,
        fps: 60,
        max_kbps: 20_000,
        audio: false,
        files: false,
        clipboard: false,
    };
    let (status_tx, status) = watch::channel(Status {
        tunnel: TunnelState::Connecting,
        viewers: 0,
    });
    let (commands, commands_rx) = mpsc::channel(1);
    let task = tokio::spawn(run_with(settings, status_tx, commands_rx, echo));
    Host {
        access,
        status,
        commands,
        task,
    }
}

async fn online_host(addr: SocketAddr) -> Host {
    online(addr, false).await
}

async fn online(addr: SocketAddr, multiple: bool) -> Host {
    let mut host = host(format!("ws://{addr}/{TOKEN}"), multiple);
    host.wait(|s| s.tunnel == TunnelState::Online).await;
    host
}

impl Host {
    /// A new one-time code.
    fn code(&self, invite: Invite) -> String {
        self.access.invite(invite, CODE_LIFE)
    }

    async fn wait(&mut self, wanted: impl FnMut(&Status) -> bool) {
        timeout(Duration::from_secs(15), self.status.wait_for(wanted))
            .await
            .expect("status in time")
            .unwrap();
    }
}

// ── Viewer ───────────────────────────────────────────────────────────────────

type Ws = WebSocketStream<TcpStream>;

async fn connect(addr: SocketAddr, origin: &str) -> Result<Ws, Error> {
    let mut request = format!("ws://{addr}/ws").into_client_request().unwrap();
    request
        .headers_mut()
        .insert("Origin", origin.parse().unwrap());
    let stream = TcpStream::connect(addr).await.unwrap();
    client_async(request, stream).await.map(|(ws, _)| ws)
}

async fn next(ws: &mut Ws) -> Result<Vec<u8>, u16> {
    match timeout(Duration::from_secs(15), ws.next()).await.unwrap() {
        Some(Ok(Message::Binary(bytes))) => Ok(bytes.into()),
        Some(Ok(Message::Close(Some(frame)))) => Err(frame.code.into()),
        other => panic!("unexpected {other:?}"),
    }
}

struct Key(aead::LessSafeKey, u64);

impl Key {
    fn new(key: &[u8]) -> Key {
        let key = aead::UnboundKey::new(&aead::AES_256_GCM, key).unwrap();
        Key(aead::LessSafeKey::new(key), 0)
    }
    fn nonce(&mut self) -> aead::Nonce {
        let counter = u128::from(self.1).to_be_bytes();
        self.1 += 1;
        aead::Nonce::try_assume_unique_for_key(&counter[4..]).unwrap()
    }
    fn seal(&mut self, text: &[u8]) -> Message {
        let mut record = text.to_vec();
        let nonce = self.nonce();
        self.0
            .seal_in_place_append_tag(nonce, aead::Aad::empty(), &mut record)
            .unwrap();
        Message::Binary(record.into())
    }
    fn open(&mut self, mut record: Vec<u8>) -> Vec<u8> {
        let nonce = self.nonce();
        self.0
            .open_in_place(nonce, aead::Aad::empty(), &mut record)
            .unwrap()
            .to_vec()
    }
}

struct Len64;
impl hkdf::KeyType for Len64 {
    fn len(&self) -> usize {
        64
    }
}

struct Viewer {
    /// From the first message.
    flags: u8,
    secret: String,
    ws: Ws,
    seal: Key,
    open: Key,
}

/// The error is the close code.
async fn login(addr: SocketAddr, secret: &str) -> Result<Viewer, u16> {
    let mut ws = connect(addr, &format!("http://{addr}")).await.unwrap();
    let private =
        agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &SystemRandom::new())
            .unwrap();
    let mut message1 = vec![2];
    message1.extend_from_slice(private.compute_public_key().unwrap().as_ref());
    ws.send(Message::Binary(message1.clone().into()))
        .await
        .unwrap();
    let message2 = next(&mut ws).await?;
    assert_eq!((message2.len(), message2[0]), (1 + 65, 2));

    let th = digest::digest(&digest::SHA256, &[&message1[..], &message2].concat());
    let host_pub = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &message2[1..66]);
    let mut okm = [0; 64];
    agreement::agree_ephemeral(private, &host_pub, |shared| {
        hkdf::Salt::new(hkdf::HKDF_SHA256, th.as_ref())
            .extract(shared)
            .expand(&[b"expose-desk v1"], Len64)
            .unwrap()
            .fill(&mut okm)
            .unwrap();
    })
    .unwrap();
    let (mut seal, mut open) = (Key::new(&okm[..32]), Key::new(&okm[32..]));

    let pw_key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let proof = hmac::sign(&pw_key, &[b"viewer", th.as_ref()].concat());
    ws.send(seal.seal(proof.as_ref())).await.unwrap();
    let host_proof = open.open(next(&mut ws).await?);
    hmac::verify(&pw_key, &[b"host", th.as_ref()].concat(), &host_proof).unwrap();
    let access = open.open(next(&mut ws).await?);
    assert_eq!(access[0], 0x86);
    Ok(Viewer {
        flags: access[1],
        secret: String::from_utf8(access[2..].to_vec()).unwrap(),
        ws,
        seal,
        open,
    })
}

impl Viewer {
    async fn echo(&mut self, text: &[u8]) {
        self.ws.send(self.seal.seal(text)).await.unwrap();
        let record = next(&mut self.ws).await.unwrap();
        assert_eq!(self.open.open(record), text);
    }
}

async fn get(addr: SocketAddr, path: &str) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut response = String::new();
    timeout(Duration::from_secs(5), stream.read_to_string(&mut response))
        .await
        .expect("the host closes the connection")
        .unwrap();
    response
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn page_loads_with_security_headers() {
    let addr = server().await;
    let _host = online_host(addr).await;
    let page = get(addr, "/").await;
    let (head, body) = page.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(head.contains(
        "Content-Security-Policy: default-src 'none'; script-src 'self' 'wasm-unsafe-eval';"
    ));
    assert!(head.contains("Referrer-Policy: no-referrer"));
    assert_eq!(body, include_str!("../web/index.html"));
    assert!(get(addr, "/app.js").await.contains("text/javascript"));
    assert!(get(addr, "/secret").await.starts_with("HTTP/1.1 404 "));

    match connect(addr, "https://evil.example.com").await {
        Err(Error::Http(response)) => assert_eq!(response.status(), 403),
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn wrong_secret_does_not_disturb_the_viewer() {
    let addr = server().await;
    let mut host = online_host(addr).await;
    let mut viewer = login(addr, &host.code(Invite::default())).await.unwrap();
    viewer.echo(b"one").await;
    assert_eq!(login(addr, "wrong secret").await.err(), Some(4001));
    viewer.echo(b"two").await;
    assert_eq!(host.status.borrow().viewers, 1);

    // A record that does not decrypt ends the session.
    viewer
        .ws
        .send(Message::Binary(vec![0; 40].into()))
        .await
        .unwrap();
    assert_eq!(next(&mut viewer.ws).await, Err(4000));
    host.wait(|s| s.viewers == 0).await;
}

#[tokio::test]
async fn a_code_works_once_and_gives_a_secret() {
    let addr = server().await;
    let host = online_host(addr).await;
    let code = host.code(Invite::default());
    let viewer = login(addr, &code).await.unwrap();
    assert_eq!(viewer.flags, 0, "view only, not kept");
    assert_eq!(login(addr, &code).await.err(), Some(4001));
    let again = login(addr, &viewer.secret).await.unwrap();
    assert_eq!(again.secret, viewer.secret);
}

#[tokio::test]
async fn a_new_client_replaces_the_viewer_and_the_host_can_disconnect() {
    let addr = server().await;
    let mut host = online_host(addr).await;
    let mut first = login(addr, &host.code(Invite::default())).await.unwrap();
    first.echo(b"first").await;
    let mut second = login(addr, &host.code(Invite::default())).await.unwrap();
    assert_eq!(next(&mut first.ws).await, Err(4002));
    second.echo(b"second").await;
    host.commands.send(Command::DisconnectViewer).await.unwrap();
    assert_eq!(next(&mut second.ws).await, Err(4003));
    host.wait(|s| s.viewers == 0).await;
    // A client of one session cannot come back.
    assert_eq!(login(addr, &second.secret).await.err(), Some(4001));
}

#[tokio::test]
async fn viewers_can_stay_together_until_one_is_revoked() {
    let addr = server().await;
    let mut host = online(addr, true).await;
    let control = Invite {
        control: true,
        ..Invite::default()
    };
    let mut first = login(addr, &host.code(control)).await.unwrap();
    assert_eq!(first.flags, 3, "may control, and controls");
    let mut second = login(addr, &host.code(control)).await.unwrap();
    assert_eq!(second.flags, 3);
    first.echo(b"first").await;
    second.echo(b"second").await;
    assert_eq!(host.status.borrow().viewers, 2);

    let id = host.access.clients()[0].id;
    host.access.revoke(id);
    assert_eq!(next(&mut first.ws).await, Err(4005));
    second.echo(b"still").await;
    host.wait(|s| s.viewers == 1).await;
}

#[tokio::test]
async fn only_eight_connections_can_wait_for_login() {
    let addr = server().await;
    let host = online_host(addr).await;
    let origin = format!("http://{addr}");
    let mut waiting = Vec::new();
    for _ in 0..8 {
        waiting.push(connect(addr, &origin).await.unwrap());
    }
    let mut ninth = connect(addr, &origin).await.unwrap();
    assert_eq!(next(&mut ninth).await, Err(1013));
    // Closing one makes a place.
    waiting.pop().unwrap().close(None).await.unwrap();
    sleep(Duration::from_millis(200)).await;
    login(addr, &host.code(Invite::default()))
        .await
        .unwrap()
        .echo(b"in")
        .await;
}

/// More than the 4 MiB credit window in each direction, with a viewer that starts to read late.
#[tokio::test]
async fn bulk_transfer_survives_the_credit_window() {
    const RECORD: usize = 100_000;
    let addr = server().await;
    let host = online_host(addr).await;
    let Viewer {
        ws,
        mut seal,
        mut open,
        ..
    } = login(addr, &host.code(Invite::default())).await.unwrap();
    let data: Vec<u8> = (0..8_000_000u32).map(|i| (i ^ (i >> 9)) as u8).collect();
    let (mut tx, mut rx) = ws.split();
    let send = async {
        for part in data.chunks(RECORD) {
            tx.send(seal.seal(part)).await.unwrap();
        }
    };
    let receive = async {
        sleep(Duration::from_secs(1)).await;
        let mut received = Vec::new();
        while received.len() < data.len() {
            match rx.next().await {
                Some(Ok(Message::Binary(bytes))) => received.extend(open.open(bytes.into())),
                other => panic!("unexpected {other:?}"),
            }
        }
        received
    };
    let (_, received) = timeout(Duration::from_secs(30), async {
        tokio::join!(send, receive)
    })
    .await
    .expect("no stall");
    assert!(received == data);
}

#[test]
fn reconnects_after_the_server_restarts() {
    let start = |addr: &str| {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let listener = runtime.block_on(TcpListener::bind(addr)).unwrap();
        let addr = listener.local_addr().unwrap();
        runtime.spawn(expose_server::run_server(listener, TOKEN.into()));
        (runtime, addr)
    };
    let (server, addr) = start("127.0.0.1:0");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut host = runtime.block_on(online_host(addr));
    let code = host.code(Invite::default());
    let _viewer = runtime.block_on(login(addr, &code)).ok().unwrap();
    server.shutdown_background();
    runtime.block_on(host.wait(|s| s.tunnel == TunnelState::Connecting && s.viewers == 0));
    let (_server, addr) = start(&addr.to_string());
    runtime.block_on(async {
        host.wait(|s| s.tunnel == TunnelState::Online).await;
        login(addr, &host.code(Invite::default()))
            .await
            .unwrap()
            .echo(b"back")
            .await;
    });
}

/// The app aborts the task to stop or restart.
#[tokio::test]
async fn abort_closes_the_tunnel_and_the_viewer() {
    let addr = server().await;
    let host = online_host(addr).await;
    let mut viewer = login(addr, &host.code(Invite::default())).await.unwrap();
    viewer.echo(b"hello").await;
    let mut waiting = connect(addr, &format!("http://{addr}")).await.unwrap();

    host.task.abort();
    assert!(host.task.await.unwrap_err().is_cancelled());
    for ws in [&mut viewer.ws, &mut waiting] {
        let end = timeout(Duration::from_secs(2), ws.next()).await.unwrap();
        assert!(matches!(end, None | Some(Err(_))), "unexpected {end:?}");
    }
    // Without a tunnel, the server closes or resets visitors with no answer.
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let _ = stream.write_all(b"GET / HTTP/1.1\r\n\r\n").await;
    let answer = timeout(Duration::from_secs(5), stream.read_u8()).await;
    assert!(answer.unwrap().is_err());
}

/// Only does something as a child of `host_opens_no_listening_socket`.
#[tokio::test]
async fn child_host() {
    if let Ok(url) = std::env::var(CHILD_URL) {
        let host = host(url, false);
        let code = host.access.invite(Invite::default(), CODE_LIFE);
        println!("code {code}");
        // The parent kills this process earlier. The limit is for a parent that fails.
        sleep(Duration::from_secs(30)).await;
    }
}

/// The host runs in its own process here, because the server in this process listens.
#[tokio::test]
async fn host_opens_no_listening_socket() {
    let addr = server().await;
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_host"])
        .env(CHILD_URL, format!("ws://{addr}/{TOKEN}"))
        .arg("--nocapture")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id().to_string();
    let mut out = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let code = out
        .find_map(|line| Some(line.unwrap().split_once("code ")?.1.to_string()))
        .unwrap();
    let sockets = async {
        // The server closes visitors until the tunnel is up.
        loop {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            let _ = stream.write_all(b"GET / HTTP/1.1\r\n\r\n").await;
            if stream.read_u8().await.is_ok() {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
        let mut viewer = login(addr, &code).await.unwrap();
        viewer.echo(b"hello").await;
        let args = ["-nP", "-a", "-p", &pid, "-i"];
        let lsof = std::process::Command::new("lsof").args(args).output();
        String::from_utf8(lsof.unwrap().stdout).unwrap()
    };
    let sockets = timeout(Duration::from_secs(20), sockets).await;
    child.kill().unwrap();
    child.wait().unwrap();
    let sockets = sockets.unwrap();
    println!("{sockets}");
    let lines: Vec<_> = sockets.lines().skip(1).collect();
    assert_eq!(lines.len(), 1, "one socket: the tunnel");
    assert!(lines[0].contains("TCP") && lines[0].contains("(ESTABLISHED)"));
}
