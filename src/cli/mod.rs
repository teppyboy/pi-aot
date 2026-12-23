//! Human-readable manager output. Never route Pi's forwarded bytes through here.
pub mod help;

use crate::model::{Command, Result};
use std::{
    cell::Cell,
    env,
    io::{self, Write},
    time::Instant,
};

pub fn escape(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control()
            || matches!(c, '\u{61c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{206f}')
        {
            safe.extend(c.escape_debug());
        } else {
            safe.push(c);
        }
    }
    safe
}

#[cfg(windows)]
pub(crate) fn supports_color(stream: &impl std::os::windows::io::AsRawHandle) -> bool {
    use windows_sys::Win32::System::Console::{GetConsoleMode, ENABLE_VIRTUAL_TERMINAL_PROCESSING};
    let mut mode = 0;
    // Borrow the live destination handle without changing Pi's console mode.
    unsafe {
        GetConsoleMode(stream.as_raw_handle(), &mut mode) != 0
            && mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0
    }
}

#[cfg(not(windows))]
pub(crate) fn supports_color(stream: &impl io::IsTerminal) -> bool {
    stream.is_terminal()
}

pub(crate) fn style(label: &str, supported: bool) -> String {
    if !supported
        || env::var_os("NO_COLOR").is_some_and(|s| !s.is_empty())
        || env::var_os("TERM").as_deref() == Some("dumb".as_ref())
    {
        return label.to_owned();
    }
    let code = match label.trim_end() {
        "Ready" | "Reused" | "Approved" => 32,
        "Git" => 35,
        "npm" => 34,
        "Pending" | "Official" => 33,
        "Failed" => 31,
        _ => 36,
    };
    format!("\x1b[{code}m{label}\x1b[0m")
}

pub fn field(label: &str, value: &str) {
    let out = io::stdout();
    let _ = writeln!(
        out.lock(),
        "{}: {}",
        style(&escape(label), supports_color(&out)),
        escape(value)
    );
}

type Disposition = (&'static str, &'static str, Option<usize>);

#[derive(Clone, Copy)]
struct Build {
    command: &'static str,
    start: Instant,
    phase_start: Instant,
    phase: &'static str,
    trace: bool,
    color: bool,
    recorded: Option<Disposition>,
}

thread_local! { static ACTIVE: Cell<Option<Build>> = const { Cell::new(None) }; }

struct Restore(Option<Build>);
impl Drop for Restore {
    fn drop(&mut self) {
        ACTIVE.set(self.0);
    }
}

impl Build {
    fn log(&mut self, label: &'static str, detail: &str) {
        let now = Instant::now();
        let ms = now.duration_since(self.start).as_millis();
        let duration = now.duration_since(self.phase_start).as_millis();
        self.phase_start = now;
        let mut err = io::stderr().lock();
        if self.trace {
            let _ =
                writeln!(err,
                "pi-aot trace command={} phase={} duration_ms={duration} next={} elapsed_ms={ms}",
                self.command, self.phase.replace(' ', "_"), label.replace(' ', "_")
            );
        }
        self.phase = label;
        let pad = 9usize.saturating_sub(label.len());
        let _ = writeln!(err, "{}{:pad$}  {detail}", style(label, self.color), "");
    }
}

/// Only for controlled details known where the error originated, never child output.
pub(crate) fn diagnostic(detail: &str) {
    if reporting() {
        let _ = writeln!(io::stderr().lock(), "pi-aot: {}", escape(detail));
    }
}

pub(crate) fn reporting() -> bool {
    ACTIVE.get().is_some()
}

pub(crate) fn step(label: &'static str, detail: &'static str) {
    if let Some(mut build) = ACTIVE.get() {
        build.log(label, detail);
        ACTIVE.set(Some(build));
    }
}

pub(crate) fn result(outcome: &'static str, reason: &'static str, embedded: Option<usize>) {
    if let Some(mut build) = ACTIVE.get() {
        build.recorded = Some((outcome, reason, embedded));
        ACTIVE.set(Some(build));
    }
}

fn failure(err: &crate::model::Error) -> &'static str {
    match err.cause.as_str() {
        "compiler digest mismatch" => return "compiler digest mismatch; run pi-aot update-bun",
        "selected compiler is held against automatic selection; run `pi-aot rebuild`" => {
            return "compiler held after rollback; run pi-aot rebuild"
        }
        "invalid pending compiler; run pi-aot update-bun" => {
            return "invalid pending compiler; run pi-aot update-bun"
        }
        "--upstream requires a path" => return "--upstream requires a path",
        "--agent-dir requires a directory" => return "--agent-dir requires a directory",
        _ => {}
    }
    match err.phase.as_str() {
        "environment" => "cannot locate working directory or state root; check PI_AOT_HOME",
        "resolve" => "cannot locate official Pi; check PATH or use pi-aot setup --upstream <path>",
        "app" => "unexpected manager argument; use pi-aot run -- for Pi commands",
        "profile" => "cannot select the profile; check --agent-dir",
        "fetch" => "cannot obtain a verified compiler; check connectivity and retry setup",
        "manage" => "cannot prepare Pi or its compiler; check pi-aot status and run setup",
        "stage" | "patch" | "compile" => {
            "build failed; check Pi compatibility or retry with PI_AOT_DEBUG=1"
        }
        "probe" => "validation failed; check pi-aot status",
        "store" | "shim" => "activation incomplete; check pi-aot status before retrying",
        _ => "build did not complete; check pi-aot status or retry with PI_AOT_DEBUG=1",
    }
}

pub fn build<T>(cmd: Command, action: impl FnOnce() -> Result<T>) -> Result<T> {
    let command = match cmd {
        Command::Setup => "setup",
        Command::Rebuild => "rebuild",
        Command::UpdateBun => "update-bun",
        _ => return action(),
    };
    let scope = Build {
        command,
        start: Instant::now(),
        phase_start: Instant::now(),
        phase: "Start",
        trace: env::var_os("PI_AOT_TRACE").as_deref() == Some("1".as_ref()),
        color: supports_color(&io::stderr()),
        recorded: None,
    };
    let _restore = Restore(ACTIVE.replace(Some(scope)));
    match cmd {
        Command::Setup => step("Setup", "Register and check this profile"),
        Command::Rebuild => step("Rebuild", "Build this profile from scratch"),
        _ => step("Update", "Check Bun Canary"),
    }
    let response = action();
    let mut scope = ACTIVE.get().unwrap_or(scope);
    let (label, reason, count) = match &response {
        Ok(_) => scope
            .recorded
            .unwrap_or(("Official", "build state unavailable", None)),
        Err(err) => ("Failed", failure(err), None),
    };
    let embedded = count.map(|n| format!("  {n} embedded")).unwrap_or_default();
    scope.log(
        label,
        &format!(
            "{reason}{embedded}  {} ms",
            scope.start.elapsed().as_millis()
        ),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_only_unsafe_characters() {
        assert_eq!(
            escape("C:\\café\n\x1b\u{85}\u{2028}\u{202e}\u{2066}"),
            r"C:\café\n\u{1b}\u{85}\u{2028}\u{202e}\u{2066}"
        );
    }

    #[test]
    fn scoped_transcript() {
        const CHILD: &str = "PI_AOT_TEST_TRANSCRIPT";
        if env::var_os(CHILD).is_some() {
            step("Outside", "");
            field("path", "one\ntwo");
            let value = build(Command::Setup, || {
                step("Prepare", "Bundle extensions");
                result("Ready", "activated", Some(2));
                Ok(42)
            })
            .unwrap();
            assert_eq!(value, 42);
            let failure = build::<()>(Command::Rebuild, || {
                result("Ready", "premature", Some(1));
                Err(crate::model::Error::new("private", "canary"))
            });
            assert_eq!(failure.unwrap_err().cause, "canary");
            step("Outside", "");
            return;
        }
        let output = std::process::Command::new(env::current_exe().unwrap())
            .args(["--exact", "cli::tests::scoped_transcript", "--nocapture"])
            .env(CHILD, "1")
            .env("PI_AOT_TRACE", "1")
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains(r"path: one\ntwo"));
        let err = String::from_utf8(output.stderr).unwrap();
        let lines: Vec<_> = err.lines().collect();
        assert_eq!(lines.len(), 10, "{err}");
        assert_eq!(lines[3], "Prepare    Bundle extensions");
        assert!(lines[5].starts_with("Ready      activated  2 embedded  "));
        assert!(lines[9].starts_with("Failed  "));
        for line in lines.iter().step_by(2) {
            assert!(line.starts_with("pi-aot trace command="));
            line.split_once("elapsed_ms=")
                .unwrap()
                .1
                .parse::<u128>()
                .unwrap();
        }
        assert!(!err.contains("canary"));
    }

    #[test]
    fn held_compiler_recommends_rebuild() {
        let err = crate::model::Error::new(
            "manage",
            "selected compiler is held against automatic selection; run `pi-aot rebuild`",
        );
        assert!(failure(&err).contains("pi-aot rebuild"));
    }
}
