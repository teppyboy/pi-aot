use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use pi_aot::model::{Command, Env, Error, Outcome};
use pi_aot::{app, cli};

fn main() -> ExitCode {
    let mut raw = std::env::args_os();
    let argv0 = raw.next().unwrap_or_else(|| OsString::from("pi-aot"));
    let args: Vec<OsString> = raw.collect();
    #[cfg(windows)]
    if let Some(code) = pi_aot::shim::hand_over(&args) {
        std::process::exit(code);
    }
    // The shim path: Pi's arguments never reach clap, and nothing here initialises a terminal.
    if args.first().is_some_and(|arg| arg == "run") && args.get(1).is_none_or(|arg| arg == "--") {
        let pi_args = args.get(2..).unwrap_or_default();
        return match environment(argv0).and_then(|env| app::launch(&env, pi_args)) {
            Ok(outcome) => finish(outcome),
            Err(err) => {
                eprintln!("pi-aot: {}", cli::escape(&err.to_string()));
                ExitCode::from(1)
            }
        };
    }
    let request = match cli::args::parse(&args) {
        Ok(request) => request,
        Err(code) => return code,
    };
    let build = matches!(
        request.command,
        Command::Setup | Command::Rebuild | Command::UpdateBun
    );
    let result = cli::build(request.command, || {
        environment(argv0)
            .and_then(|env| app::manage(&env, &request))
            .inspect_err(|err| {
                // A build ends with its own result line, which names no private detail.
                if !build || std::env::var_os("PI_AOT_DEBUG").is_some_and(|value| value == "1") {
                    cli::error(&err.to_string());
                }
            })
    });
    match result {
        Ok(outcome) => finish(outcome),
        Err(_) => ExitCode::from(1),
    }
}

fn environment(argv0: OsString) -> Result<Env, Error> {
    let cwd = std::env::current_dir()
        .map_err(|err| Error::new("environment", format!("cannot read cwd: {err}")))?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let home = home_dir();
    let agent_override = std::env::var_os("PI_CODING_AGENT_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let state_root = pi_aot::registry::state_root().map_err(|err| {
        Error::new(
            "environment",
            format!("cannot locate pi-aot state root: {err}"),
        )
    })?;
    Ok(Env {
        argv0,
        cwd,
        path,
        home,
        agent_override,
        state_root,
    })
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    }
}

fn finish(outcome: Outcome) -> ExitCode {
    match outcome {
        Outcome::Exit(code) => ExitCode::from((code & 0xff) as u8),
        Outcome::Signal(signal) => finish_signal(signal),
    }
}

#[cfg(unix)]
fn finish_signal(signal: i32) -> ExitCode {
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
    ExitCode::from(((128 + signal).clamp(0, 255)) as u8)
}

#[cfg(not(unix))]
fn finish_signal(signal: i32) -> ExitCode {
    ExitCode::from(((128 + signal).clamp(0, 255)) as u8)
}
