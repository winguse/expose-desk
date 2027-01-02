//! Unix control socket between the CLI and the app.
//!
//! Request: command line, `key=value` lines, empty line. Reply: `ok` or `error` line, then text.

use crate::access::{Invite, Life, Shows, Until};
use crate::config::{self, Values};
use std::fs::{self, File, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

const MAX_REQUEST: u64 = 64 << 10;

#[derive(Clone, PartialEq)]
pub enum Request {
    /// Values for this run. They are not saved.
    Start(Values),
    /// Values to save.
    Set(Values),
    Status,
    /// A link with a one-time code for a new client, to send to a different device.
    Link(Invite),
    /// The same for a QR code. The code is valid for a shorter time.
    Code(Invite),
    Clients,
    Revoke(u32),
    /// Permits or stops the control of one client.
    Allow(u32, bool),
    Rename(u32, String),
    /// What a client shows in view mode.
    Shows(u32, Shows),
    /// Changes when the access of a client ends.
    Until(u32, Until),
    /// Moves a display: its id, and its new top left corner from that of the main display.
    Move(u32, i32, i32),
    /// The name of a virtual display, by its serial number.
    RenameDesk(u32, String),
    /// A change of the virtual displays.
    Desk(DeskEdit),
    Disconnect,
    /// Restarts the running session (for example after rotating TLS or mTLS certificates).
    Restart,
    /// Ensures a persistent grant exists for a newly created mTLS client certificate.
    EnsureMtls(String),
    /// Disconnects all viewers and stops the tunnel.
    Pause,
    Resume,
    /// Has no reply. The connection closes when the app stops.
    Stop,
}

#[derive(Clone, Copy, PartialEq)]
pub enum DeskEdit {
    Add,
    Remove(u32),
    /// Serial number and client, or 0 for a size that stays.
    Follows(u32, u32),
}

pub type Reply = Result<String, String>;

/// The window does not need a reply.
pub type Call = (Request, Option<oneshot::Sender<Reply>>);

impl Request {
    fn encode(&self) -> String {
        let invite = |name, i: &Invite| format!("{name} {} {}", u8::from(i.control), i.life.name());
        let (name, values) = match self {
            Request::Start(v) => ("start".into(), Some(v)),
            Request::Set(v) => ("set".into(), Some(v)),
            Request::Status => ("status".into(), None),
            Request::Link(i) => (invite("link", i), None),
            Request::Code(i) => (invite("code", i), None),
            Request::Clients => ("clients".into(), None),
            Request::Revoke(id) => (format!("revoke {id}"), None),
            Request::Allow(id, control) => (format!("allow {id} {}", u8::from(*control)), None),
            Request::Rename(id, name) => (format!("rename {id} {name}"), None),
            Request::Shows(id, shows) => (format!("shows {id} {}", shows.name()), None),
            Request::Until(id, until) => {
                let until = match until {
                    Until::Session => "session".into(),
                    Until::Revoked => "revoked".into(),
                    Until::At(at) => at.to_string(),
                };
                (format!("until {id} {until}"), None)
            }
            Request::RenameDesk(serial, name) => (format!("name-display {serial} {name}"), None),
            Request::Move(display, x, y) => (format!("move {display} {x} {y}"), None),
            Request::Desk(edit) => {
                let edit = match *edit {
                    DeskEdit::Add => "add".into(),
                    DeskEdit::Remove(serial) => format!("remove {serial}"),
                    DeskEdit::Follows(serial, id) => format!("follows {serial} {id}"),
                };
                (format!("desk {edit}"), None)
            }
            Request::Disconnect => ("disconnect".into(), None),
            Request::Restart => ("restart".into(), None),
            Request::EnsureMtls(label) => (
                format!("ensure-mtls {}", label.replace(['\r', '\n'], " ")),
                None,
            ),
            Request::Pause => ("pause".into(), None),
            Request::Resume => ("resume".into(), None),
            Request::Stop => ("stop".into(), None),
        };
        let mut out = format!("{name}\n");
        for (key, value) in values.into_iter().flatten() {
            out.push_str(&format!("{key}={value}\n"));
        }
        out.push('\n');
        out
    }

    fn decode(name: &str, values: Values) -> Result<Request, String> {
        let words: Vec<&str> = name.split(' ').collect();
        let id = |text: &str| text.parse().map_err(|_| "Wrong client number");
        let invite = |control, life| {
            let life = Life::parse(life).ok_or("Wrong time limit")?;
            Ok::<_, String>(Invite {
                control: control == "1",
                life,
            })
        };
        // A name can have spaces.
        if let Some((n, text)) = name.strip_prefix("rename ").and_then(|r| r.split_once(' ')) {
            return Ok(Request::Rename(id(n)?, text.into()));
        }
        if let Some(label) = name.strip_prefix("ensure-mtls ") {
            if label.is_empty() || label.chars().any(char::is_control) {
                return Err("Invalid mTLS client label".into());
            }
            return Ok(Request::EnsureMtls(label.into()));
        }
        if let Some(rest) = name.strip_prefix("name-display ") {
            let (serial, text) = rest.split_once(' ').unwrap_or((rest, ""));
            return Ok(Request::RenameDesk(id(serial)?, text.into()));
        }
        Ok(match words[..] {
            ["start"] => Request::Start(values),
            ["set"] => Request::Set(values),
            ["status"] => Request::Status,
            ["link", c, life] => Request::Link(invite(c, life)?),
            ["code", c, life] => Request::Code(invite(c, life)?),
            ["clients"] => Request::Clients,
            ["revoke", n] => Request::Revoke(id(n)?),
            ["allow", n, c] => Request::Allow(id(n)?, c == "1"),
            ["shows", n, what] => {
                Request::Shows(id(n)?, Shows::parse(what).ok_or("Wrong display")?)
            }
            ["desk", "add"] => Request::Desk(DeskEdit::Add),
            ["desk", "remove", s] => Request::Desk(DeskEdit::Remove(id(s)?)),
            ["desk", "follows", s, n] => Request::Desk(DeskEdit::Follows(id(s)?, id(n)?)),
            ["until", n, "session"] => Request::Until(id(n)?, Until::Session),
            ["until", n, "revoked"] => Request::Until(id(n)?, Until::Revoked),
            ["until", n, at] => {
                Request::Until(id(n)?, Until::At(at.parse().map_err(|_| "Wrong time")?))
            }
            ["move", d, x, y] => {
                let point = |v: &str| v.parse().map_err(|_| "Wrong position");
                Request::Move(id(d)?, point(x)?, point(y)?)
            }
            ["disconnect"] => Request::Disconnect,
            ["restart"] => Request::Restart,
            ["pause"] => Request::Pause,
            ["resume"] => Request::Resume,
            ["stop"] => Request::Stop,
            _ => return Err("Unknown request".into()),
        })
    }
}

/// Returns `None` if the app does not run.
pub fn connect(dir: &Path) -> Option<UnixStream> {
    UnixStream::connect(dir.join("control.sock")).ok()
}

pub fn call(mut stream: UnixStream, request: &Request) -> Reply {
    let mut reply = String::new();
    let result = stream
        .write_all(request.encode().as_bytes())
        .and_then(|()| stream.read_to_string(&mut reply));
    if *request == Request::Stop {
        return Ok(reply);
    }
    result.map_err(|e| format!("No reply from the app: {e}"))?;
    match reply.split_once('\n') {
        Some(("ok", text)) => Ok(text.into()),
        Some(("error", text)) => Err(text.into()),
        _ => Err("The app stopped before it replied".into()),
    }
}

/// The only running app holds this. The socket file is removed on drop.
pub struct Server {
    listener: UnixListener,
    path: PathBuf,
    /// The folder is locked, so that a second app cannot take the socket.
    _lock: File,
}

impl Server {
    pub fn bind(dir: &Path) -> Result<Server, String> {
        config::create_dir(dir)?;
        let text = |e: std::io::Error| format!("Cannot open the control socket: {e}");
        let lock = File::open(dir).map_err(text)?;
        lock.try_lock()
            .map_err(|_| "expose-desk is already running")?;
        let path = dir.join("control.sock");
        // With the lock, an existing socket is always from a process that ended.
        let _ = fs::remove_file(&path);
        let listener = UnixListener::bind(&path).map_err(text)?;
        fs::set_permissions(&path, Permissions::from_mode(0o600)).map_err(text)?;
        listener.set_nonblocking(true).map_err(text)?;
        Ok(Server {
            listener,
            path,
            _lock: lock,
        })
    }

    /// Runs until dropped. Must run in a `LocalSet`.
    pub async fn serve(self, calls: mpsc::UnboundedSender<Call>) {
        let listener = self.listener.try_clone().expect("copy of the socket");
        let listener = tokio::net::UnixListener::from_std(listener).expect("tokio runtime");
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    tokio::task::spawn_local(answer(stream, calls.clone()));
                }
                // For example, too many open files.
                Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
            }
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

async fn answer(mut stream: tokio::net::UnixStream, calls: mpsc::UnboundedSender<Call>) {
    let reply = match read_request(&mut stream).await {
        Ok(request) => {
            let (tx, rx) = oneshot::channel();
            let _ = calls.send((request, Some(tx)));
            match rx.await {
                Ok(reply) => reply,
                Err(_) => return,
            }
        }
        Err(e) => Err(e),
    };
    let text = match reply {
        Ok(text) => format!("ok\n{text}"),
        Err(text) => format!("error\n{text}"),
    };
    let _ = stream.write_all(text.as_bytes()).await;
}

async fn read_request(stream: &mut tokio::net::UnixStream) -> Result<Request, String> {
    let mut lines = BufReader::new(stream.take(MAX_REQUEST)).lines();
    let mut name = None;
    let mut values = Values::new();
    while let Ok(Some(line)) = lines.next_line().await {
        match &name {
            None => name = Some(line),
            Some(name) if line.is_empty() => return Request::decode(name, values),
            Some(_) => values.extend([config::parse_line(&line)?]),
        }
    }
    Err("Incomplete request".into())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("ed-{name}-{}", std::process::id()))
    }

    /// Runs `client` on a second thread while `future` runs here.
    pub fn with_client<T: Send + 'static>(
        future: impl std::future::Future<Output = ()>,
        client: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (tx, rx) = oneshot::channel();
        std::thread::spawn(move || tx.send(client()).ok());
        tokio::task::LocalSet::new().block_on(&runtime, async {
            tokio::pin!(future);
            let mut rx = rx;
            tokio::select! {
                result = &mut rx => result.unwrap(),
                () = &mut future => rx.await.unwrap(),
            }
        })
    }

    #[test]
    fn socket_has_safe_modes_and_one_owner() {
        let dir = temp_dir("bind");
        config::create_dir(&dir).unwrap();
        // A stale socket from a process that ended.
        drop(UnixListener::bind(dir.join("control.sock")).unwrap());
        assert!(connect(&dir).is_none());

        let server = Server::bind(&dir).unwrap();
        let mode = |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("control.sock")), 0o600);
        assert!(Server::bind(&dir).err().unwrap().contains("already"));
        assert!(connect(&dir).is_some());
        drop(server);
        assert!(!dir.join("control.sock").exists());
        Server::bind(&dir).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn requests_and_replies_go_through_the_socket() {
        let dir = temp_dir("call");
        let server = Server::bind(&dir).unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel::<Call>();
        let app = async move {
            tokio::task::spawn_local(server.serve(tx));
            while let Some((request, reply)) = rx.recv().await {
                let result = match request {
                    Request::Start(v) => Ok(format!("{}\nline 2", v["server"])),
                    Request::Link(invite) => Err(format!("{invite:?}")),
                    Request::Stop => return,
                    _ => continue, // No reply.
                };
                let _ = reply.unwrap().send(result);
            }
        };
        let client_dir = dir.clone();
        with_client(app, move || {
            let send = |request| call(connect(&client_dir).unwrap(), &request);
            let server = "wss://h/a=b";
            let start = Request::Start([("server", server.to_string())].into());
            assert_eq!(send(start), Ok(format!("{server}\nline 2")));
            let invite = Invite {
                control: true,
                life: Life::For(300),
            };
            assert_eq!(send(Request::Link(invite)), Err(format!("{invite:?}")));
            assert!(send(Request::Status).is_err());

            let raw = |text: &str| {
                let mut stream = connect(&client_dir).unwrap();
                stream.write_all(text.as_bytes()).unwrap();
                stream.shutdown(std::net::Shutdown::Write).unwrap();
                let mut reply = String::new();
                stream.read_to_string(&mut reply).unwrap();
                reply
            };
            assert_eq!(raw("other\n\n"), "error\nUnknown request");
            assert_eq!(raw("start\n"), "error\nIncomplete request");
            assert!(raw("set\nfps=0\n\n").starts_with("error\nfps must"));
        });
        fs::remove_dir_all(dir).unwrap();
    }
}
