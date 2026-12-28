//! Login, viewer replacement, message dispatch, send priority, rate control.

use crate::{
    app, clipboard, config,
    crypto::{self, Auth, Cipher},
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
    sync::{atomic::Ordering::Relaxed, Arc},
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

/// No `Debug`: the password and the server URL are secrets.
#[derive(Clone)]
pub struct Settings {
    pub server_url: String,
    pub password: String,
    pub fps: u8,
    pub max_kbps: u32,
    pub audio: bool,
    pub files: bool,
    pub clipboard: bool,
    pub codes: Codes,
}

/// How long a one-time code is valid.
pub const CODE_LIFE: Duration = Duration::from_secs(30);
/// Each wrong login checks all valid codes, and that is slow.
const MAX_CODES: usize = 4;

/// One-time codes for the QR code, and for a viewer that continues in a different browser.
/// A viewer that logs in with one gets the password.
#[derive(Clone, Default)]
pub struct Codes(Arc<std::sync::Mutex<Vec<(String, Instant)>>>);

impl Codes {
    pub fn add(&self) -> String {
        let code = config::random_password();
        self.insert(code.clone());
        code
    }

    fn insert(&self, code: String) {
        let mut codes = self.valid();
        codes.push((code, Instant::now()));
        if codes.len() > MAX_CODES {
            codes.remove(0);
        }
    }

    /// Removes the old ones.
    fn valid(&self) -> std::sync::MutexGuard<'_, Vec<(String, Instant)>> {
        let mut codes = self.0.lock().unwrap();
        codes.retain(|(_, made)| made.elapsed() < CODE_LIFE);
        codes
    }

    /// True if the code is valid. It is not valid after this.
    fn take(&self, code: &str) -> bool {
        let mut codes = self.valid();
        let found = codes.iter().position(|(c, _)| c == code);
        found.map(|i| codes.remove(i)).is_some()
    }

    /// Finds the code that the viewer used, and uses it up.
    async fn check(&self, auth: &Auth, th: [u8; 32], proof: Vec<u8>) -> Option<Auth> {
        let keys = self.valid().clone();
        let base = auth.clone();
        let (code, auth) = spawn_blocking(move || {
            keys.into_iter()
                .map(|(code, _)| (base.with_password(&code), code))
                .find(|(auth, _)| auth.check_viewer(&th, &proof))
                .map(|(auth, code)| (code, auth))
        })
        .await
        .expect("key derivation does not panic")?;
        self.take(&code).then_some(auth)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Status {
    pub tunnel: TunnelState,
    pub viewer: bool,
}

#[derive(Debug)]
pub enum Command {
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
    let password = settings.password.clone();
    let auth = spawn_blocking(move || Auth::new(&password))
        .await
        .expect("key derivation does not panic");
    let (streams_tx, streams) = mpsc::channel(16);
    let set_tunnel = |tunnel| {
        status.send_modify(|s| s.tunnel = tunnel);
    };
    tokio::select! {
        _ = tunnel::run(settings.server_url.clone(), streams_tx, set_tunnel) => {}
        _ = serve(&settings, &auth, streams, &status, commands, viewer) => {}
    }
}

async fn serve(
    settings: &Settings,
    auth: &Auth,
    mut streams: mpsc::Receiver<DuplexStream>,
    status: &watch::Sender<Status>,
    mut commands: mpsc::Receiver<Command>,
    viewer: impl AsyncFn(&mut Channel, &Settings) -> u16,
) {
    let limits = Limits {
        logins: Semaphore::new(MAX_LOGINS),
        next_proof: Mutex::new(Instant::now()),
        timeout: LOGIN_TIMEOUT,
    };
    let mut visitors = FuturesUnordered::new();
    let mut closing = FuturesUnordered::new();
    // The current viewer, and a way to end its session with a close code.
    let mut active = None;
    loop {
        let mut end_with = None;
        let mut next = None;
        tokio::select! {
            Some(stream) = streams.recv() => visitors.push(visit(stream, auth, settings, &limits)),
            Some(login) = visitors.next() => if let Some(channel) = login {
                end_with = Some(CLOSE_REPLACED);
                next = Some(channel);
            },
            Some(()) = closing.next() => {}
            Some(Command::DisconnectViewer) = commands.recv() => {
                end_with = Some(CLOSE_BY_HOST);
                display::release(Duration::ZERO);
            }
            (ws, code) = async {
                match &mut active {
                    Some((_, session)) => session.await,
                    None => pending().await,
                }
            } => {
                closing.push(close(ws, code));
                active = None;
            }
        }
        if let Some(code) = end_with {
            if let Some((end, session)) = active.take() {
                let _ = oneshot::Sender::send(end, code);
                // Does not wait. The old session releases the screen and keys before a new one starts.
                let (ws, code) = session.await;
                closing.push(close(ws, code));
            }
        }
        if let Some(channel) = next {
            let (end, ended) = oneshot::channel();
            active = Some((end, Box::pin(session(channel, settings, &viewer, ended))));
        }
        status.send_if_modified(|s| {
            let changed = s.viewer != active.is_some();
            s.viewer = active.is_some();
            changed
        });
    }
}

async fn session(
    mut channel: Channel,
    settings: &Settings,
    viewer: &impl AsyncFn(&mut Channel, &Settings) -> u16,
    ended: oneshot::Receiver<u16>,
) -> (Ws, u16) {
    let code = tokio::select! {
        biased;
        Ok(code) = ended => code,
        code = viewer(&mut channel, settings) => code,
    };
    (channel.ws, code)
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

/// An encrypted connection to a viewer that knows the password.
pub struct Channel {
    ws: Ws,
    from_viewer: Cipher,
    to_viewer: Cipher,
}

impl Channel {
    pub async fn send(&mut self, message: Vec<u8>) -> Result<(), u16> {
        let record = self.to_viewer.seal(message);
        let sent = self.ws.send(Message::Binary(record.into())).await;
        sent.map_err(|_| CLOSE_NORMAL)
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

/// Serves one connection. Returns a channel if it becomes a viewer.
async fn visit(
    stream: DuplexStream,
    auth: &Auth,
    settings: &Settings,
    limits: &Limits,
) -> Option<Channel> {
    let mut ws = http::serve(stream).await?;
    let result = match limits.logins.try_acquire() {
        Ok(_slot) => login(&mut ws, auth, settings, limits).await,
        Err(_) => Err(CLOSE_TRY_LATER),
    };
    match result {
        Ok((from_viewer, to_viewer)) => Some(Channel {
            ws,
            from_viewer,
            to_viewer,
        }),
        Err(code) => {
            close(ws, code).await;
            None
        }
    }
}

async fn login(
    ws: &mut Ws,
    auth: &Auth,
    settings: &Settings,
    limits: &Limits,
) -> Result<(Cipher, Cipher), u16> {
    let (mut handshake, proof) = timeout(limits.timeout, async {
        let mut handshake = crypto::accept(&receive(ws).await?, auth).ok_or(CLOSE_PROTOCOL)?;
        let reply = std::mem::take(&mut handshake.reply);
        let sent = ws.send(Message::Binary(reply.into())).await;
        sent.map_err(|_| CLOSE_NORMAL)?;
        let proof = handshake.from_viewer.open(receive(ws).await?);
        Ok((handshake, proof.ok_or(CLOSE_PROTOCOL)?))
    })
    .await
    .unwrap_or(Err(CLOSE_PROTOCOL))?;

    {
        let mut next_proof = limits.next_proof.lock().await;
        sleep_until(*next_proof).await;
        *next_proof = Instant::now() + PROOF_INTERVAL;
    }
    let th = handshake.th;
    let mut messages = Vec::new();
    if auth.check_viewer(&th, &proof) {
        messages.push(auth.host_proof(&th));
    } else {
        let code = settings.codes.check(auth, th, proof).await;
        messages.push(code.ok_or(CLOSE_PASSWORD)?.host_proof(&th));
        let text = settings.password.clone();
        messages.push(HostMsg::Password { text }.encode());
    }
    for message in messages {
        let record = handshake.to_viewer.seal(message);
        let sent = ws.send(Message::Binary(record.into())).await;
        sent.map_err(|_| CLOSE_NORMAL)?;
    }
    Ok((handshake.from_viewer, handshake.to_viewer))
}

// ── Session after login ──────────────────────────────────────────────────────

/// The session with the Mac. Returns the close code.
async fn desktop(channel: &mut Channel, settings: &Settings) -> u16 {
    let _awake = Awake::start();
    let (files_tx, files_rx) = mpsc::channel(FILE_QUEUE);
    let mut desktop = Desktop::new(settings, files_tx, display::list);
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
            Some(text) = clipboard_rx.recv() => desktop.send(HostMsg::Common(Common::Clipboard(text))),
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
            ViewerMsg::VirtualDisplayAdd { w, h, fps, hidpi } => {
                self.changed_displays = true;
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
                self.changed_displays = true;
                display::want_fit((w > 0).then_some(((display, all), (w, h, fps))));
                let out = self.late.clone();
                spawn_blocking(move || {
                    if let Err(text) = display::apply_fit() {
                        let code = NOTICE_ERROR;
                        let _ = out.blocking_send(HostMsg::Notice { code, text });
                    }
                });
            }
            ViewerMsg::VirtualDisplayRemove { display } => {
                display::remove_virtual(display);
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
                self.changed_displays = true;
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
            ViewerMsg::AddCode(code) => self.settings.codes.insert(code),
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
        // Stop the old stream first, and drop what it made.
        self.stream = None;
        self.out.clear_media();
        self.gate = Arc::default();

        let wanted = |d: &&Display| d.id == request.display;
        let main = || self.displays.iter().find(|d| d.main);
        let Some(display) = self.displays.iter().find(wanted).or_else(main) else {
            return self.error("This Mac has no display.".into());
        };
        request.display = display.id;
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
        if request.audio && self.stream.is_some() {
            self.mute.get_or_insert_default();
        } else {
            self.mute = None;
        }
        self.update_mute();
    }
}

impl Drop for Desktop<'_> {
    fn drop(&mut self) {
        if self.changed_displays {
            display::release(if self.left {
                Duration::ZERO
            } else {
                DISPLAY_GRACE
            });
        }
    }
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
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_tungstenite::tungstenite::protocol::Role;

    const MS: Duration = Duration::from_millis(1);

    /// Files and clipboard are off, because tests run on a live desktop.
    fn settings() -> Settings {
        Settings {
            server_url: String::new(),
            password: String::new(),
            fps: 60,
            max_kbps: 4000,
            audio: false,
            files: false,
            clipboard: false,
            codes: Codes::default(),
        }
    }

    #[test]
    fn codes_work_once_and_not_after_their_life() {
        let codes = Codes::default();
        let code = codes.add();
        assert!(!codes.take("other"));
        assert!(codes.take(&code));
        assert!(!codes.take(&code));
        let old = Instant::now().checked_sub(CODE_LIFE).unwrap();
        codes.0.lock().unwrap().push(("old".into(), old));
        assert!(!codes.take("old"));
        let first = codes.add();
        (0..MAX_CODES).for_each(|_| drop(codes.add()));
        assert!(!codes.take(&first));
    }

    #[test]
    fn a_viewer_can_add_a_code() {
        let settings = settings();
        let mut desktop = Desktop::new(&settings, mpsc::channel(1).0, Vec::new);
        desktop.handle(ViewerMsg::AddCode("code".into()));
        assert!(settings.codes.take("code"));
        assert!(!settings.codes.take("code"));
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
        let auth = Auth::new("correct horse battery");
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
        let (channel, ()) = tokio::join!(visit(host, &auth, &settings, &limits), silent);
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
