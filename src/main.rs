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
        println!(
            "Pi AOT {}\n\nUsage:\n  pi-aot setup [--upstream <path>]\n  pi-aot run -- [Pi arguments]\n  pi-aot status | rebuild | rollback | update-bun | daily\n  pi-aot shim install | uninstall\n  pi-aot uninstall",
            env!("CARGO_PKG_VERSION")
        );
        return ExitCode::SUCCESS;
    }
    if let Some(option) = first.filter(|s| s.starts_with('-')) {
        if matches!(option, "--version" | "-V") {
            println!("pi-aot {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        eprintln!("pi-aot: unknown option {option:?}. See pi-aot --help or use pi-aot run -- for Pi options.");
        return ExitCode::from(2);
    }
    let env = match environment(argv0) {
        Ok(env) => env,
        Err(cause) => {
            eprintln!("pi-aot: {cause}");
            return ExitCode::from(1);
        }
    };
    match pi_aot::app::dispatch(&env, &args) {
        Ok(outcome) => finish(outcome),
        Err(err) => {
            eprintln!("pi-aot: {err}");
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
