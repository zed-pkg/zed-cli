//! Restore pinned public Go modules, and build a command from verified inputs.

use std::ffi::OsString;
use std::process::ExitCode;

const USAGE: &str = "usage: zed-go [--offline] [--install MODULE/CMD]";

fn main() -> ExitCode {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let Some((offline, command)) = parse(&args) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    #[cfg(unix)]
    let result = zed_cli::go_install::install(
        std::path::Path::new("."),
        offline,
        command,
        &mut std::io::stdout(),
    );
    #[cfg(not(unix))]
    let result: Result<(), &str> = Err("only Linux is supported");
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("zed-go: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn parse(args: &[OsString]) -> Option<(bool, Option<&str>)> {
    args.split_first()
        .map_or(Some((false, None)), |(arg, rest)| {
            if arg == "--offline" {
                return parse(rest).map(|(_, command)| (true, command));
            }
            let (command, rest) = rest.split_first().filter(|_| arg == "--install")?;
            let (offline, other) = parse(rest)?;
            other
                .is_none()
                .then_some((offline, Some(command.to_str()?)))
        })
}
