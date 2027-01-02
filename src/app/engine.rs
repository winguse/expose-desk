//! Owns the settings and the session. Runs on the network thread.

use crate::access::{Access, Client, Invite, CODE_LIFE, LINK_LIFE};
use crate::config::{self, Values};
use crate::control::{Call, Reply, Request};
use crate::session::{Command, Settings, Status};
use crate::tunnel::TunnelState;
use crate::{access::Desk, control::DeskEdit, display};
use std::{future::Future, pin::Pin, time::Duration};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

pub type Session = Pin<Box<dyn Future<Output = ()>>>;

/// The connections to the disk, the session and the window.
#[allow(clippy::type_complexity)]
pub struct Hooks {
    pub load: Box<dyn Fn() -> Result<Values, String>>,
    pub save: Box<dyn Fn(&Values) -> Result<(), String>>,
    pub load_grants: Box<dyn Fn() -> Result<String, String>>,
    pub save_grants: Box<dyn Fn(&str) -> Result<(), String>>,
    pub session: Box<dyn Fn(Settings, watch::Sender<Status>, mpsc::Receiver<Command>) -> Session>,
    pub changed: Box<dyn Fn(Snapshot)>,
}

/// What the window shows. Contains secrets.
#[derive(Clone, Default)]
pub struct Snapshot {
    /// `None` if no session runs.
    pub status: Option<Status>,
    /// The URL of the page. It is there while a session runs.
    pub link: Option<String>,
    pub clients: Vec<Client>,
    pub desks: Vec<Desk>,
    pub paused: bool,
    /// The newest link with a one-time code. It can be old.
    pub code: Option<String>,
    /// The saved values and the options of `start`. `None` until the settings are loaded.
    pub values: Option<Values>,
    pub error: Option<String>,
}

impl Snapshot {
    pub fn tunnel(&self) -> &'static str {
        match self.status.map(|s| s.tunnel) {
            Some(TunnelState::Online) => "online",
            Some(TunnelState::Connecting) => "connecting",
            None => "stopped",
        }
    }
}

struct Running {
    values: Values,
    origin: String,
    code: Option<String>,
    task: JoinHandle<()>,
    status: watch::Receiver<Status>,
    commands: mpsc::Sender<Command>,
}

struct Engine {
    hooks: Hooks,
    /// `None` until the settings are loaded.
    saved: Option<Values>,
    /// Options of `start`.
    overrides: Values,
    running: Option<Running>,
    error: Option<String>,
    /// Stays when the session restarts.
    access: Access,
    /// The grants as they are on the disk.
    saved_grants: String,
    /// No tunnel until `resume` or `start`.
    paused: bool,
}

impl Engine {
    fn invite_link(&self, invite: Invite, life: Duration) -> Reply {
        let Some(r) = &self.running else {
            return Err("The tunnel is not started. Use: expose-desk start".into());
        };
        let viewer_url = r.values.get("viewer-url").map_or("", String::as_str);
        let code = self.access.invite(invite, life);
        Ok(config::viewer_link(&r.origin, viewer_url, &code))
    }

    fn save_grants(&mut self) {
        let grants = self.access.save();
        if grants != self.saved_grants {
            match (self.hooks.save_grants)(&grants) {
                Ok(()) => self.saved_grants = grants,
                Err(e) => self.error = Some(e),
            }
        }
    }
}

/// Runs until `Request::Stop`. Must run in a `LocalSet`.
pub async fn run(hooks: Hooks, mut calls: mpsc::UnboundedReceiver<Call>) {
    let mut engine = Engine {
        hooks,
        saved: None,
        overrides: Values::new(),
        running: None,
        error: None,
        access: Access::default(),
        saved_grants: String::new(),
        paused: false,
    };
    // A session changes the clients without a message.
    let mut check = tokio::time::interval(Duration::from_secs(1));
    let mut clients = Vec::new();
    // The virtual displays as they were last made.
    let mut desks = Vec::new();
    loop {
        tokio::select! {
            call = calls.recv() => match call {
                None | Some((Request::Stop, _)) => break,
                Some((request, reply)) => {
                    let result = engine.handle(request).await;
                    if let Some(reply) = reply {
                        let _ = reply.send(result);
                    }
                }
            },
            _ = check.tick() => if engine.access.clients() == clients && engine.access.desks() == desks {
                engine.save_grants();
                continue;
            },
            ended = session_event(&mut engine.running) => if ended {
                engine.running = None;
                engine.error = Some("The session stopped because of an internal error".into());
            },
        }
        engine.save_grants();
        clients = engine.access.clients();
        if engine.access.desks() != desks {
            desks = engine.access.desks();
            let access = engine.access.clone();
            tokio::task::spawn_blocking(move || {
                for (serial, text) in display::sync(|| access.desks()) {
                    eprintln!("No virtual display {serial}: {text}");
                    access.remove_desk(serial);
                }
            });
        }
        (engine.hooks.changed)(engine.snapshot());
    }
    engine.stop().await;
    engine.save_grants();
}

/// Returns true if the session ended, false if its status changed.
async fn session_event(running: &mut Option<Running>) -> bool {
    let Some(r) = running else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = &mut r.task => true,
        Ok(()) = r.status.changed() => false,
    }
}

impl Engine {
    async fn handle(&mut self, request: Request) -> Reply {
        match request {
            Request::Start(values) => {
                self.overrides.extend(values);
                self.paused = false;
                self.apply().await?;
                self.invite_link(Invite::default(), LINK_LIFE)
            }
            Request::Set(values) => {
                if let Err(e) = (self.hooks.save)(&values) {
                    self.error = Some(e.clone());
                    return Err(e);
                }
                self.overrides.retain(|key, _| !values.contains_key(key));
                if let Some(saved) = &mut self.saved {
                    saved.extend(values);
                }
                // The settings are saved, also if the session cannot start.
                let _ = self.apply().await;
                Ok(String::new())
            }
            Request::Status => Ok(self.status_text()),
            Request::Link(invite) => self.invite_link(invite, LINK_LIFE),
            Request::Code(invite) => {
                let link = self.invite_link(invite, CODE_LIFE)?;
                if let Some(r) = &mut self.running {
                    r.code = Some(link.clone());
                }
                Ok(link)
            }
            Request::Clients => Ok(self.clients_text()),
            Request::Revoke(id) => {
                let mtls_fp = self.access.get(id).and_then(|g| g.mtls_fingerprint);
                if let Some(fp) = mtls_fp {
                    let certs = crate::local::load_client_certs()?;
                    if let Some(cert) = certs.into_iter().find(|c| c.fingerprint == fp) {
                        crate::local::revoke_client_cert(&cert.id)?;
                    }
                    self.access.revoke(id);
                    self.save_grants();
                    self.stop().await;
                    return self.apply().await.map(|()| String::new());
                }
                self.access.revoke(id);
                Ok(String::new())
            }
            Request::Allow(id, control) => {
                self.access.set_control(id, control);
                Ok(String::new())
            }
            Request::Rename(id, name) => {
                self.access.rename(id, &name);
                Ok(String::new())
            }
            Request::Shows(id, shows) => {
                self.access.set_shows(id, shows);
                Ok(String::new())
            }
            Request::Until(id, until) => {
                self.access.set_until(id, until);
                Ok(String::new())
            }
            Request::RenameDesk(serial, name) => {
                self.access.rename_desk(serial, &name);
                Ok(String::new())
            }
            Request::Move(id, x, y) => {
                let moved = tokio::task::spawn_blocking(move || display::place(id, x, y)).await;
                let at = moved.map_err(|e| e.to_string())??;
                if let Some(serial) = display::desk_of(id) {
                    self.access.set_at(serial, at);
                }
                Ok(String::new())
            }
            Request::Desk(edit) => {
                match edit {
                    DeskEdit::Add => {
                        self.access.add_desk(Desk::new((1920, 1080, 60), true));
                    }
                    DeskEdit::Remove(serial) => self.access.remove_desk(serial),
                    DeskEdit::Follows(serial, id) => self.access.set_follows(serial, id),
                }
                Ok(String::new())
            }
            Request::Pause => {
                if let Some(r) = &self.running {
                    let _ = r.commands.try_send(Command::DisconnectViewer);
                    // The session sends the close code to the viewers.
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                self.stop().await;
                self.paused = true;
                self.error = None;
                Ok(String::new())
            }
            Request::Resume => {
                self.paused = false;
                self.apply().await.map(|()| String::new())
            }
            Request::Disconnect => {
                if let Some(r) = &self.running {
                    let _ = r.commands.try_send(Command::DisconnectViewer);
                }
                Ok(String::new())
            }
            Request::Restart => {
                self.stop().await;
                self.apply().await.map(|()| String::new())
            }
            Request::EnsureMtls(label) => {
                let certs = crate::local::load_client_certs()?;
                let fp = certs
                    .into_iter()
                    .find(|c| c.label == label)
                    .map(|c| c.fingerprint)
                    .ok_or_else(|| format!("Client certificate '{label}' not found"))?;
                self.access.login_mtls(&label, &fp);
                self.save_grants();
                Ok(String::new())
            }
            Request::Stop => unreachable!("`run` handles it"),
        }
    }

    /// Starts the session, or restarts it if the settings changed.
    async fn apply(&mut self) -> Result<(), String> {
        let result = self.try_apply().await;
        self.error = result.as_ref().err().cloned();
        result
    }

    async fn try_apply(&mut self) -> Result<(), String> {
        if self.saved.is_none() {
            let values = (self.hooks.load)()?;
            self.saved_grants = (self.hooks.load_grants)()?;
            self.access = Access::load(&self.saved_grants);
            self.saved = Some(values);
        }
        if self.paused {
            return Ok(());
        }
        let mut values = self.values().unwrap_or_default();
        // Only the window uses it, so a change does not restart the session.
        values.remove("hotkey");
        if self.running.as_ref().is_some_and(|r| r.values == values) {
            return Ok(());
        }
        self.stop().await;
        let (mut settings, origin) = config::resolve(&values)?;
        settings.access = self.access.clone();
        let (status_tx, status) = watch::channel(Status {
            tunnel: TunnelState::Connecting,
            viewers: 0,
        });
        let (commands, commands_rx) = mpsc::channel(4);
        self.running = Some(Running {
            values,
            origin,
            code: None,
            task: tokio::task::spawn_local((self.hooks.session)(settings, status_tx, commands_rx)),
            status,
            commands,
        });
        Ok(())
    }

    /// Returns after the session is dropped, so that it releases keys, displays and files.
    async fn stop(&mut self) {
        if let Some(r) = self.running.take() {
            r.task.abort();
            let _ = r.task.await;
            self.access.all_left();
        }
    }

    fn values(&self) -> Option<Values> {
        let mut values = self.saved.clone()?;
        values.extend(self.overrides.clone());
        Some(values)
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            status: self.running.as_ref().map(|r| *r.status.borrow()),
            link: self.running.as_ref().map(|r| r.origin.clone()),
            clients: self.access.clients(),
            desks: self.access.desks(),
            paused: self.paused,
            code: self.running.as_ref().and_then(|r| r.code.clone()),
            values: self.values(),
            error: self.error.clone(),
        }
    }

    fn status_text(&self) -> String {
        let snapshot = self.snapshot();
        let allowed = |v| if v { "allowed" } else { "not allowed" };
        let mut text = format!(
            "Tunnel: {}\nViewers: {}\nScreen Recording: {}\nAccessibility: {}",
            if self.paused {
                "paused"
            } else {
                snapshot.tunnel()
            },
            snapshot.status.map_or(0, |s| s.viewers),
            allowed(super::can_record_screen()),
            allowed(super::can_control()),
        );
        if let Some(error) = &self.error {
            text.push_str(&format!("\nError: {error}"));
        }
        text
    }
}

impl Engine {
    fn clients_text(&self) -> String {
        let line = |c: &Client| {
            let rights = if c.control { "control" } else { "view" };
            let state = if c.connected { ", connected" } else { "" };
            let (life, shows) = (c.life.name(), c.shows.name());
            format!(
                "{}  {}  ({rights}, {life}, shows {shows}{state})",
                c.id, c.name
            )
        };
        let lines: Vec<String> = self.access.clients().iter().map(line).collect();
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{call, connect, tests::*, Server};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// Records what the session does. 13 fps makes it panic.
    fn hooks(log: Arc<Mutex<Vec<String>>>, store: Arc<Mutex<Values>>) -> Hooks {
        struct Guard(Arc<Mutex<Vec<String>>>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.lock().unwrap().push("drop".into());
            }
        }
        let saved = store.clone();
        Hooks {
            load: Box::new(move || Ok(saved.lock().unwrap().clone())),
            save: Box::new(move |changes| {
                store.lock().unwrap().extend(changes.clone());
                Ok(())
            }),
            changed: Box::new(|_| ()),
            load_grants: Box::new(|| Ok(String::new())),
            save_grants: Box::new(|_| Ok(())),
            session: Box::new(move |settings, status, mut commands| {
                let log = log.clone();
                Box::pin(async move {
                    log.lock().unwrap().push(format!("fps {}", settings.fps));
                    let _guard = Guard(log);
                    assert!(settings.fps != 13);
                    let tunnel = TunnelState::Online;
                    let _ = status.send(Status { tunnel, viewers: 1 });
                    while commands.recv().await.is_some() {
                        let _ = status.send(Status { tunnel, viewers: 0 });
                    }
                })
            }),
        }
    }

    fn test(
        name: &str,
        saved: &[(&'static str, &str)],
        client: impl FnOnce(&dyn Fn(Request) -> Reply) + Send + 'static,
    ) -> Vec<String> {
        let saved = saved.iter().map(|(k, v)| (*k, v.to_string())).collect();
        test_with(name, Arc::new(Mutex::new(saved)), client)
    }

    fn test_with(
        name: &str,
        store: Arc<Mutex<Values>>,
        client: impl FnOnce(&dyn Fn(Request) -> Reply) + Send + 'static,
    ) -> Vec<String> {
        let dir = temp_dir(name);
        let server = Server::bind(&dir).unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = mpsc::unbounded_channel();
        let hooks = hooks(log.clone(), store);
        let client_dir = dir.clone();
        with_client(
            async move {
                tokio::task::spawn_local(server.serve(tx));
                run(hooks, rx).await;
            },
            move || {
                client(&|r| call(connect(&client_dir).unwrap(), &r));
                call(connect(&client_dir).unwrap(), &Request::Stop).unwrap();
            },
        );
        std::fs::remove_dir_all(dir).unwrap();
        let log = log.lock().unwrap().clone();
        log
    }

    fn one(key: &'static str, value: &str) -> Values {
        [(key, value.to_string())].into()
    }

    /// The session runs after the reply, so its status can come later.
    fn wait_for(send: &dyn Fn(Request) -> Reply, text: &str) {
        for _ in 0..200 {
            if send(Request::Status).unwrap().contains(text) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no status with: {text}");
    }

    #[test]
    fn restarts_only_when_settings_change() {
        let saved = [("server", "wss://h/t"), ("fps", "30")];
        let log = test("restart", &saved, |send| {
            let invite = Invite::default();
            assert!(send(Request::Link(invite)).is_err());
            let link = send(Request::Start(Values::new())).unwrap();
            assert!(link.starts_with("https://h/#"));
            // Each link has a new one-time code.
            assert_ne!(send(Request::Start(Values::new())), Ok(link.clone()));
            let code = send(Request::Code(invite)).unwrap();
            assert_eq!(code.len(), "https://h/#".len() + 22);
            wait_for(send, "Tunnel: online\nViewers: 1");
            send(Request::Disconnect).unwrap();
            wait_for(send, "Viewers: 0");
            assert_eq!(send(Request::Clients), Ok(String::new()));
            // An option is stronger than a saved value. A later `set` is stronger than the option.
            send(Request::Start(one("fps", "40"))).unwrap();
            wait_for(send, "Tunnel: online");
            send(Request::Set(one("fps", "50"))).unwrap();
            wait_for(send, "Tunnel: online");
        });
        assert_eq!(log, ["fps 30", "drop", "fps 40", "drop", "fps 50", "drop"]);
    }

    #[test]
    fn missing_server_is_an_error_until_it_is_set() {
        let log = test("server", &[], |send| {
            let error = send(Request::Start(Values::new())).unwrap_err();
            assert!(error.contains("server URL"));
            wait_for(send, "Tunnel: stopped");
            wait_for(send, "Error: Set the server URL");
            send(Request::Set(one("fps", "20"))).unwrap();
            send(Request::Set(one("server", "wss://h/t"))).unwrap();
            wait_for(send, "Tunnel: online");
            assert!(!send(Request::Status).unwrap().contains("Error"));
        });
        assert_eq!(log, ["fps 20", "drop"]);
    }

    #[test]
    fn pause_stops_the_session_until_resume() {
        let log = test("pause", &[("server", "wss://h/t")], |send| {
            send(Request::Start(Values::new())).unwrap();
            wait_for(send, "Tunnel: online");
            send(Request::Pause).unwrap();
            wait_for(send, "Tunnel: paused");
            assert!(send(Request::Link(Invite::default())).is_err());
            send(Request::Set(one("fps", "30"))).unwrap();
            wait_for(send, "Tunnel: paused");
            send(Request::Resume).unwrap();
            wait_for(send, "Tunnel: online");
        });
        assert_eq!(log, ["fps 60", "drop", "fps 30", "drop"]);
    }

    #[test]
    fn session_panic_is_reported() {
        test("panic", &[("server", "wss://h/t")], |send| {
            send(Request::Start(one("fps", "13"))).unwrap();
            wait_for(send, "Error: The session stopped");
            send(Request::Start(one("fps", "20"))).unwrap();
            wait_for(send, "Tunnel: online");
        });
    }
}
