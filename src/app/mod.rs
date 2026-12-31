//! App mode: AppKit on the main thread, the engine and the control socket on the network thread.

mod engine;
mod ui;

pub use ui::preview;

use crate::{config, control, session};
use objc2::MainThreadMarker;
use objc2_app_kit::NSApplication;
use objc2_application_services::AXIsProcessTrusted;
use objc2_core_foundation::{CFString, CFUserNotification};
use objc2_core_graphics::CGPreflightScreenCaptureAccess;
use std::process::ExitCode;
use tokio::sync::mpsc;

/// The CLI opens the app with this argument: no window, and wait for `start`.
pub const BACKGROUND: &str = "--background";

pub(crate) fn can_record_screen() -> bool {
    CGPreflightScreenCaptureAccess()
}

pub(crate) fn can_control() -> bool {
    // SAFETY: the function has no requirements.
    unsafe { AXIsProcessTrusted() }
}

pub fn run(background: bool) -> ExitCode {
    let dir = config::dir();
    let server = match control::Server::bind(&dir) {
        Ok(server) => server,
        Err(e) => {
            alert(&e);
            return ExitCode::FAILURE;
        }
    };
    // A release build aborts on a panic, and an app has no visible stderr.
    // The panic text can contain secrets, so show only the location.
    std::panic::set_hook(Box::new(|info| {
        let place = info.location().map(|l| l.to_string()).unwrap_or_default();
        alert(&format!("Internal error at {place}"));
    }));

    let mtm = MainThreadMarker::new().expect("main thread");
    let (calls, calls_rx) = mpsc::unbounded_channel();
    let socket_calls = calls.clone();
    let network = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let load_dir = dir.clone();
        let hooks = engine::Hooks {
            load: Box::new(move || config::load(&load_dir)),
            save: Box::new(move |changes| config::save(&dir, changes)),
            load_grants: Box::new(config::load_grants),
            save_grants: Box::new(config::save_grants),
            session: Box::new(|settings, status, commands| {
                Box::pin(session::run(settings, status, commands))
            }),
            changed: Box::new(ui::show),
        };
        tokio::task::LocalSet::new().block_on(&runtime, async {
            tokio::task::spawn_local(server.serve(socket_calls));
            engine::run(hooks, calls_rx).await;
        });
        ui::quit();
    });
    ui::start(mtm, calls, network, background);
    NSApplication::sharedApplication(mtm).run();
    ExitCode::SUCCESS
}

/// Can run on each thread. Another process shows the text, so it stays after an abort.
fn alert(text: &str) {
    eprintln!("{text}");
    CFUserNotification::display_notice(
        0.0,
        0,
        None,
        None,
        None,
        Some(&CFString::from_static_str("expose-desk")),
        Some(&CFString::from_str(text)),
        None,
    );
}
