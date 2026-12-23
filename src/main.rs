use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use pi_aot::model::{Env, Outcome};

fn main() -> ExitCode {
    let mut raw = std::env::args_os();
    let argv0 = raw.next().unwrap_or_else(|| OsString::from("pi-aot"));
    let args: Vec<OsString> = raw.collect();
    let first = args.first().and_then(|arg| arg.to_str());
    let management_help = args
        .iter()
        .skip(1)
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "-h" || arg == "--help")
        && (matches!(
            pi_aot::route::classify(&args),
            pi_aot::model::Route::Manage(_)
        ) || (first == Some("shim") && args.len() == 2));
    if args.is_empty() || matches!(first, Some("-h" | "--help" | "help")) || management_help {
        pi_aot::cli::help::show(&args);
        return ExitCode::SUCCESS;
    }
    if let Some(option) = first.filter(|s| s.starts_with('-')) {
        if matches!(option, "--version" | "-V") {
            println!("pi-aot {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        eprintln!(
            "pi-aot: unknown option {}. See pi-aot --help or use pi-aot run -- for Pi options.",
            pi_aot::cli::escape(option)
        );
        return ExitCode::from(2);
    }
    let dispatch = || {
        let env =
            environment(argv0).map_err(|cause| pi_aot::model::Error::new("environment", cause))?;
        pi_aot::app::dispatch(&env, &args)
    };
    use pi_aot::model::{Command, Route};
    let route = pi_aot::route::classify(&args);
    let result = match route {
        Route::Manage(cmd @ (Command::Setup | Command::Rebuild | Command::UpdateBun)) => {
            pi_aot::cli::build(cmd, dispatch)
        }
        _ => dispatch(),
    };
    match result {
        Ok(outcome) => finish(outcome),
        Err(err) => {
            if !matches!(
                route,
                Route::Manage(Command::Setup | Command::Rebuild | Command::UpdateBun)
            ) || std::env::var_os("PI_AOT_DEBUG").as_deref() == Some(std::ffi::OsStr::new("1"))
            {
                eprintln!("pi-aot: {}", pi_aot::cli::escape(&err.to_string()));
            }
            ExitCode::from(1)
        }
    }
}

fn environment(argv0: OsString) -> std::result::Result<Env, String> {
    let cwd = std::env::current_dir().map_err(|err| format!("cannot read cwd: {err}"))?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let home = home_dir();
    let agent_override = std::env::var_os("PI_CODING_AGENT_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let state_root = pi_aot::registry::state_root()
        .map_err(|err| format!("cannot locate pi-aot state root: {err}"))?;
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
