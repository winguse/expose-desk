//! Owns the settings and the session. Runs on the network thread.

use crate::config::{self, Values};
use crate::control::{Call, Reply, Request};
use crate::session::{Codes, Command, Settings, Status};
use crate::tunnel::TunnelState;
use std::{future::Future, pin::Pin};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

pub type Session = Pin<Box<dyn Future<Output = ()>>>;

/// The connections to the disk, the session and the window.
#[allow(clippy::type_complexity)]
pub struct Hooks {
    pub load: Box<dyn Fn() -> Result<Values, String>>,
    pub save: Box<dyn Fn(&Values) -> Result<(), String>>,
    pub session: Box<dyn Fn(Settings, watch::Sender<Status>, mpsc::Receiver<Command>) -> Session>,
    pub changed: Box<dyn Fn(Snapshot)>,
}

/// What the window shows. Contains secrets.
#[derive(Clone, Default)]
pub struct Snapshot {
    /// `None` if no session runs.
    pub status: Option<Status>,
    pub link: Option<String>,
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

    pub fn viewer(&self) -> bool {
        self.status.is_some_and(|s| s.viewer)
    }
}

struct Running {
    values: Values,
    link: String,
    codes: Codes,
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
}

/// Runs until `Request::Stop`. Must run in a `LocalSet`.
pub async fn run(hooks: Hooks, mut calls: mpsc::UnboundedReceiver<Call>) {
    let mut engine = Engine {
        hooks,
        saved: None,
        overrides: Values::new(),
        running: None,
        error: None,
    };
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
            ended = session_event(&mut engine.running) => if ended {
                engine.running = None;
                engine.error = Some("The session stopped because of an internal error".into());
            },
        }
        (engine.hooks.changed)(engine.snapshot());
    }
    engine.stop().await;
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
                self.apply().await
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
            Request::Link => match &self.running {
                Some(r) => Ok(r.link.clone()),
                None => Err("The tunnel is not started. Use: expose-desk start".into()),
            },
            Request::Code => match &mut self.running {
                Some(r) => {
                    let origin = r.link.split('#').next().unwrap_or_default();
                    let link = format!("{origin}#{}", r.codes.add());
                    r.code = Some(link.clone());
                    Ok(link)
                }
                None => Err("The tunnel is not started. Use: expose-desk start".into()),
            },
            Request::Disconnect => {
                if let Some(r) = &self.running {
                    let _ = r.commands.try_send(Command::DisconnectViewer);
                }
                Ok(String::new())
            }
            Request::Stop => unreachable!("`run` handles it"),
        }
    }

    /// Starts the session, or restarts it if the settings changed. Returns the link.
    async fn apply(&mut self) -> Reply {
        let result = self.try_apply().await;
        self.error = result.as_ref().err().cloned();
        result
    }

    async fn try_apply(&mut self) -> Reply {
        if self.saved.is_none() {
            self.saved = Some((self.hooks.load)()?);
        }
        self.fill_password()?;
        let values = self.values().unwrap_or_default();
        if let Some(r) = &self.running {
            if r.values == values {
                return Ok(r.link.clone());
            }
        }
        self.stop().await;
        let (settings, link) = config::resolve(&values)?;
        let (status_tx, status) = watch::channel(Status {
            tunnel: TunnelState::Connecting,
            viewer: false,
        });
        let (commands, commands_rx) = mpsc::channel(4);
        self.running = Some(Running {
            values,
            link: link.clone(),
            codes: settings.codes.clone(),
            code: None,
            task: tokio::task::spawn_local((self.hooks.session)(settings, status_tx, commands_rx)),
            status,
            commands,
        });
        Ok(link)
    }

    /// Makes and saves a random password if there is none.
    fn fill_password(&mut self) -> Result<(), String> {
        // An empty option must not replace the saved password.
        self.overrides
            .retain(|key, value| *key != "password" || !value.is_empty());
        let values = self.values().unwrap_or_default();
        if values.get("password").is_some_and(|p| !p.is_empty()) {
            return Ok(());
        }
        let password = Values::from([("password", config::random_password())]);
        (self.hooks.save)(&password)?;
        self.saved.get_or_insert_default().extend(password);
        Ok(())
    }

    /// Returns after the session is dropped, so that it releases keys, displays and files.
    async fn stop(&mut self) {
        if let Some(r) = self.running.take() {
            r.task.abort();
            let _ = r.task.await;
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
            link: self.running.as_ref().map(|r| r.link.clone()),
            code: self.running.as_ref().and_then(|r| r.code.clone()),
            values: self.values(),
            error: self.error.clone(),
        }
    }

    fn status_text(&self) -> String {
        let snapshot = self.snapshot();
        let allowed = |v| if v { "allowed" } else { "not allowed" };
        let mut text = format!(
            "Tunnel: {}\nViewer: {}\nScreen Recording: {}\nAccessibility: {}",
            snapshot.tunnel(),
            if snapshot.viewer() {
                "connected"
            } else {
                "not connected"
            },
            allowed(super::can_record_screen()),
            allowed(super::can_control()),
        );
        if let Some(error) = &self.error {
            text.push_str(&format!("\nError: {error}"));
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{call, connect, tests::*, Server};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// Records what the session does. The password `panic now please` makes it panic.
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
            session: Box::new(move |settings, status, mut commands| {
                let log = log.clone();
                Box::pin(async move {
                    log.lock().unwrap().push(format!("fps {}", settings.fps));
                    let _guard = Guard(log);
                    assert!(settings.password != "panic now please");
                    let tunnel = TunnelState::Online;
                    let _ = status.send(Status {
                        tunnel,
                        viewer: true,
                    });
                    while commands.recv().await.is_some() {
                        let _ = status.send(Status {
                            tunnel,
                            viewer: false,
                        });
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
            assert!(send(Request::Link).is_err());
            let link = send(Request::Start(Values::new())).unwrap();
            assert!(link.starts_with("https://h/#"));
            assert_eq!(send(Request::Start(Values::new())), Ok(link.clone()));
            assert_eq!(send(Request::Link), Ok(link.clone()));
            let code = send(Request::Code).unwrap();
            assert!(code.starts_with("https://h/#"));
            // A QR code must never contain the password.
            assert!(!code.contains(link.split_once('#').unwrap().1));
            wait_for(send, "Tunnel: online\nViewer: connected");
            send(Request::Disconnect).unwrap();
            wait_for(send, "Viewer: not connected");
            // An option is stronger than a saved value. A later `set` is stronger than the option.
            assert_eq!(send(Request::Start(one("fps", "40"))), Ok(link.clone()));
            wait_for(send, "Tunnel: online");
            send(Request::Set(one("fps", "50"))).unwrap();
            wait_for(send, "Tunnel: online");
            assert_eq!(send(Request::Link), Ok(link));
        });
        assert_eq!(log, ["fps 30", "drop", "fps 40", "drop", "fps 50", "drop"]);
    }

    #[test]
    fn random_password_stays_until_it_is_cleared() {
        let store = Arc::new(Mutex::new(one("server", "wss://h/t")));
        let links = Arc::new(Mutex::new(Vec::new()));
        for run in ["first", "second"] {
            let links = links.clone();
            test_with(run, store.clone(), move |send| {
                let link = send(Request::Start(Values::new())).unwrap();
                // An empty option does not change it.
                assert_eq!(send(Request::Start(one("password", ""))), Ok(link.clone()));
                links.lock().unwrap().push(link);
                if run == "second" {
                    send(Request::Set(one("password", ""))).unwrap();
                    links.lock().unwrap().push(send(Request::Link).unwrap());
                }
            });
        }
        let links = links.lock().unwrap();
        assert_eq!(links[0], links[1]);
        assert_ne!(links[1], links[2]);
        assert!(links[2].ends_with(&store.lock().unwrap()["password"]));
        assert_eq!(links[2].len(), "https://h/#".len() + 22);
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
    fn session_panic_is_reported() {
        test("panic", &[("server", "wss://h/t")], |send| {
            send(Request::Start(one("password", "panic now please"))).unwrap();
            wait_for(send, "Error: The session stopped");
            send(Request::Start(one("password", ""))).unwrap();
            wait_for(send, "Tunnel: online");
        });
    }
}
