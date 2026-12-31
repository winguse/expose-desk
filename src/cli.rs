//! Command line. See "CLI" in `spec/app.md`.

use crate::access::{Invite, Life, Shows, CODE_LIFE};
use crate::config::{self, Kind, Values, KEYS};
use crate::control::{self, Request};
use qrcodegen::{QrCode, QrCodeEcc};
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::time::Duration;

const USAGE: &str = "\
Usage: expose-desk <command>

  start [--key value]...    Start the tunnel, print a link and a QR code (view only)
  status                    Print the state of the tunnel, viewers and permissions
  link [options]            Print a link and a QR code for a new client
                              --control      It can control the Mac
                              --multiple     The other viewers stay connected
                              --keep <time>  session (default), 5m, 15m, 30m, 1h, 2h, 4h, 8h,
                                             12h, 1d, 3d, 1w, or long (until revoked)
                            The QR code works once, for 30 seconds. The link: 10 minutes.
  clients                   List the clients that have access
  view <number>             Stop the control of a client
  control <number>          Permit a client to control the Mac
  revoke <number>           Remove the access of a client
  rename <number> <name>    Change the name of a client
  shows <number> <what>     What a view only client shows: a new display (right, left, above,
                            below), or a copy of a display (main, or its number)
  disconnect                Disconnect all viewers
  pause                     Disconnect all viewers and stop the tunnel
  resume                    Start the tunnel again
  stop                      Stop the tunnel and quit the app
  config                    Print the settings
  config set <key> <value>  Change a setting. An empty value selects the default.
                            For server, - reads from standard input.

Keys: server, public-url, fps, max-kbps, audio, files, clipboard
Environment for start: EXPOSE_DESK_SERVER
";

enum Action {
    Help,
    Config,
    Call(Request),
    /// The value comes from standard input.
    SetFromInput(&'static str),
}

pub fn run(args: &[String]) -> ExitCode {
    let action = match parse(args, |name| std::env::var(name).ok()) {
        Ok(action) => action,
        Err(e) => {
            eprintln!("{e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match execute(action) {
        Ok(text) => {
            // A closed pipe is not an error.
            let _ = std::io::stdout().write_all(text.as_bytes());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn parse(args: &[String], env: impl Fn(&str) -> Option<String>) -> Result<Action, String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Ok(match args[..] {
        [] => Action::Call(Request::Start(start_values(&[], env)?)),
        ["start", ref options @ ..] => Action::Call(Request::Start(start_values(options, env)?)),
        ["status"] => Action::Call(Request::Status),
        ["link", ref options @ ..] => Action::Call(Request::Link(invite(options)?)),
        ["clients"] => Action::Call(Request::Clients),
        ["view", id] => Action::Call(Request::Allow(number(id)?, false)),
        ["control", id] => Action::Call(Request::Allow(number(id)?, true)),
        ["revoke", id] => Action::Call(Request::Revoke(number(id)?)),
        ["rename", id, name] => Action::Call(Request::Rename(number(id)?, name.into())),
        ["shows", id, what] => {
            let shows = Shows::parse(what).ok_or("Wrong display")?;
            Action::Call(Request::Shows(number(id)?, shows))
        }
        ["pause"] => Action::Call(Request::Pause),
        ["resume"] => Action::Call(Request::Resume),
        ["disconnect"] => Action::Call(Request::Disconnect),
        ["stop"] => Action::Call(Request::Stop),
        ["config"] => Action::Config,
        ["config", "set", key, value] => {
            let key = config::find(key)?;
            if key.kind == Kind::Secret && value == "-" {
                return Ok(Action::SetFromInput(key.name));
            }
            config::check(key.name, value)?;
            Action::Call(Request::Set([(key.name, value.into())].into()))
        }
        ["help" | "--help" | "-h"] => Action::Help,
        _ => return Err("Wrong command".into()),
    })
}

fn number(text: &str) -> Result<u32, String> {
    text.parse().map_err(|_| "Wrong client number".into())
}

fn invite(mut options: &[&str]) -> Result<Invite, String> {
    let mut invite = Invite::default();
    loop {
        options = match options {
            [] => return Ok(invite),
            ["--control", rest @ ..] => {
                invite.control = true;
                rest
            }
            ["--multiple", rest @ ..] => {
                invite.multiple = true;
                rest
            }
            ["--keep", time, rest @ ..] => {
                invite.life = Life::parse(time).ok_or("--keep: wrong time, see help")?;
                rest
            }
            _ => return Err("Wrong command".into()),
        };
    }
}

/// Options are stronger than the environment. The app adds the saved values and the defaults.
fn start_values(options: &[&str], env: impl Fn(&str) -> Option<String>) -> Result<Values, String> {
    let mut values = Values::new();
    if let Some(value) = env("EXPOSE_DESK_SERVER").filter(|v| !v.is_empty()) {
        config::check("server", &value).map_err(|e| format!("EXPOSE_DESK_SERVER: {e}"))?;
        values.insert("server", value);
    }
    for pair in options.chunks(2) {
        let name = pair[0]
            .strip_prefix("--")
            .ok_or("Options must have the form --key value")?;
        let key = config::find(name)?.name;
        let value = pair.get(1).ok_or(format!("--{key} needs a value"))?;
        config::check(key, value)?;
        values.insert(key, value.to_string());
    }
    Ok(values)
}

fn execute(action: Action) -> Result<String, String> {
    let dir = config::dir();
    let request = match action {
        Action::Help => return Ok(USAGE.into()),
        Action::Config => return settings_text(),
        Action::SetFromInput(key) => Request::Set([(key, read_secret(key)?)].into()),
        Action::Call(request) => request,
    };
    let stream = match (control::connect(&dir), &request) {
        (Some(stream), _) => stream,
        (None, Request::Start(_)) => open_app()?,
        (None, Request::Set(values)) => {
            config::save(&dir, values)?;
            return Ok(String::new());
        }
        (None, _) => return Err("expose-desk is not running. Use: expose-desk start".into()),
    };
    let reply = control::call(stream, &request)?;
    match request {
        Request::Start(_) => {
            let _ = writeln!(std::io::stdout(), "{reply}\n");
            // The QR code is valid for a short time, so make it last.
            Ok(wait_online()? + &code_text(Invite::default())?)
        }
        Request::Link(invite) => Ok(format!("{reply}\n{}", code_text(invite)?)),
        Request::Status => Ok(reply + "\n"),
        Request::Clients if !reply.is_empty() => Ok(reply + "\n"),
        _ => Ok(String::new()),
    }
}

fn read_secret(key: &str) -> Result<String, String> {
    if std::io::stdin().is_terminal() {
        eprint!("{key}: ");
    }
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| format!("Cannot read standard input: {e}"))?;
    let value = line.trim_end_matches(['\n', '\r']);
    config::check(key, value)?;
    Ok(value.into())
}

fn settings_text() -> Result<String, String> {
    let values = config::load_file(&config::dir())?;
    let mut text = String::new();
    for key in &KEYS {
        let value = match values.get(key.name) {
            _ if key.kind == Kind::Secret && config::keychain_has(key.name) => "(hidden)",
            Some(value) => value,
            None if key.kind == Kind::Secret || key.name == "public-url" => {
                &format!("({})", key.default)
            }
            None => key.default,
        };
        text.push_str(&format!("{} = {value}\n", key.name));
    }
    Ok(text)
}

/// The `.app` folder that contains this binary.
fn bundle() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().and_then(|p| p.canonicalize());
    exe.ok()
        .and_then(|p| Some(p.parent()?.parent()?.parent()?.to_path_buf()))
        .filter(|p| p.extension().is_some_and(|e| e == "app"))
        .ok_or_else(|| {
            "This binary is not in expose-desk.app. Run scripts/bundle.sh, then use \
             expose-desk.app/Contents/MacOS/expose-desk"
                .into()
        })
}

/// `open` uses LaunchServices, so macOS gives the permissions to the app and not to the terminal.
fn open_app() -> Result<std::os::unix::net::UnixStream, String> {
    let bundle = bundle()?;
    // Open it again if there is no answer: an old app that is closing can hide the first try.
    for _ in 0..3 {
        let status = Command::new("/usr/bin/open")
            .arg("-g")
            .arg(&bundle)
            .args(["--args", crate::app::BACKGROUND])
            .status();
        if !status.is_ok_and(|s| s.success()) {
            return Err(format!("Cannot open {}", bundle.display()));
        }
        for _ in 0..50 {
            if let Some(stream) = control::connect(&config::dir()) {
                return Ok(stream);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    Err("The app did not start".into())
}

fn wait_online() -> Result<String, String> {
    for _ in 0..50 {
        let stream = control::connect(&config::dir()).ok_or("The app stopped")?;
        let status = control::call(stream, &Request::Status)?;
        if status.starts_with("Tunnel: online") {
            return Ok("Tunnel: online\n".into());
        }
        if status.starts_with("Tunnel: stopped") {
            return Err(status);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Err("The tunnel is not connected yet. The app continues to try. Check the server URL.".into())
}

/// A new QR code with a one-time code.
fn code_text(invite: Invite) -> Result<String, String> {
    let stream = control::connect(&config::dir()).ok_or("The app stopped")?;
    let link = control::call(stream, &Request::Code(invite))?;
    let qr = QrCode::encode_text(&link, QrCodeEcc::Medium)
        .map_err(|_| "The link is too long for a QR code.")?;
    let life = CODE_LIFE.as_secs();
    Ok(format!(
        "\n{}\nThe QR code works once, for {life} seconds. For a new one: expose-desk link\n",
        qr_text(&qr)
    ))
}

/// Two modules for each character. Sets both colors, so that it is correct on all terminals.
fn qr_text(qr: &QrCode) -> String {
    const BORDER: i32 = 4;
    let range = -BORDER..qr.size() + BORDER;
    // 16 is black and 231 is white. The terminal theme does not change them.
    let color = |dark| if dark { 16 } else { 231 };
    let mut out = String::new();
    for y in range.clone().step_by(2) {
        for x in range.clone() {
            let (top, bottom) = (qr.get_module(x, y), qr.get_module(x, y + 1));
            let (top, bottom) = (color(top), color(bottom));
            out.push_str(&format!("\x1b[38;5;{top};48;5;{bottom}m▀"));
        }
        out.push_str("\x1b[0m\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_with(args: &[&str], env: &[(&str, &str)]) -> Result<Action, String> {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        parse(&args, |name| {
            let found = env.iter().find(|(k, _)| *k == name);
            found.map(|(_, v)| v.to_string())
        })
    }

    fn start(args: &[&str], env: &[(&str, &str)]) -> Values {
        match parse_with(args, env) {
            Ok(Action::Call(Request::Start(values))) => values,
            _ => panic!("not start"),
        }
    }

    #[test]
    fn options_are_stronger_than_the_environment() {
        let env = [("EXPOSE_DESK_SERVER", "wss://env/t")];
        assert_eq!(start(&[], &env), [("server", "wss://env/t".into())].into());
        let args = ["start", "--server", "wss://opt/t", "--fps", "30"];
        let expected = [("server", "wss://opt/t".into()), ("fps", "30".into())];
        assert_eq!(start(&args, &env), expected.into());
        assert!(parse_with(&["start"], &[("EXPOSE_DESK_SERVER", "x")]).is_err());
    }

    #[test]
    fn parses_commands() {
        let call = |args: &[&str]| match parse_with(args, &[]) {
            Ok(Action::Call(request)) => request,
            _ => panic!("not a call"),
        };
        assert!(call(&["status"]) == Request::Status);
        assert!(call(&["stop"]) == Request::Stop);
        let set = Request::Set([("fps", "30".into())].into());
        assert!(call(&["config", "set", "fps", "30"]) == set);
        assert!(matches!(parse_with(&["config"], &[]), Ok(Action::Config)));
        assert!(matches!(
            parse_with(&["config", "set", "server", "-"], &[]),
            Ok(Action::SetFromInput("server"))
        ));
        assert!(call(&["link"]) == Request::Link(Invite::default()));
        let all = ["link", "--control", "--keep", "long", "--multiple"];
        let invite = Invite {
            control: true,
            multiple: true,
            life: Life::Long,
        };
        assert!(call(&all) == Request::Link(invite));
        assert!(call(&["view", "3"]) == Request::Allow(3, false));
        assert!(call(&["revoke", "3"]) == Request::Revoke(3));
    }

    #[test]
    fn rejects_wrong_usage() {
        for args in [
            &["other"][..],
            &["status", "x"],
            &["start", "fps", "30"],
            &["start", "--fps"],
            &["start", "--fps", "0"],
            &["start", "--other", "1"],
            &["config", "set", "fps"],
            &["config", "set", "fps", "-"],
            &["config", "set", "other", "1"],
            &["link", "--keep", "year"],
            &["shows", "1", "behind"],
            &["revoke", "x"],
        ] {
            assert!(parse_with(args, &[]).is_err(), "{args:?}");
        }
    }

    #[test]
    fn qr_code_has_both_colors_and_a_border() {
        let qr = QrCode::encode_text("https://h/#1234567890123456789012", QrCodeEcc::Medium);
        let qr = qr.unwrap();
        let text = qr_text(&qr);
        let lines: Vec<&str> = text.lines().collect();
        let width = qr.size() + 8;
        assert_eq!(lines.len() as i32, (width + 1) / 2);
        let white = "\x1b[38;5;231;48;5;231m▀";
        assert_eq!(lines[0], white.repeat(width as usize) + "\x1b[0m");
        // The first line of the finder pattern: 7 dark modules above a light line with dark ends.
        let finder = format!(
            "{}\x1b[38;5;16;48;5;16m▀\x1b[38;5;16;48;5;231m▀",
            white.repeat(4)
        );
        assert!(lines[2].starts_with(&finder));
    }
}
