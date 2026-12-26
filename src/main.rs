use expose_desk::{app, cli};
use std::io::IsTerminal;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args = std::env::args_os().skip(1).map(|a| a.into_string());
    let Ok(args) = args.collect::<Result<Vec<_>, _>>() else {
        eprintln!("Arguments must be valid UTF-8");
        return ExitCode::from(2);
    };
    let background = args == [app::BACKGROUND];
    if background || args.is_empty() && !std::io::stdin().is_terminal() {
        app::run(background)
    } else {
        cli::run(&args)
    }
}
