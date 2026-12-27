//! Progress and the single result of `setup`, `rebuild` and `update-bun`, on stderr.
use super::escape;
use super::prompt::Answer;
use super::view::{self, Frame, Look};
use crate::model::{Command, Error, Result};
use cliclack::{Theme, ThemeState};
use console::Style;
use std::{
    cell::RefCell,
    env,
    io::{self, Write},
    time::{Duration, Instant},
};

struct Running {
    doing: &'static str,
    done: String,
    start: Instant,
}

struct Build {
    command: &'static str,
    start: Instant,
    phase_start: Instant,
    phase: &'static str,
    trace: bool,
    look: Look,
    running: Option<Running>,
    /// Dropping it clears its line and joins its thread.
    spinner: Option<cliclack::ProgressBar>,
    recorded: Option<(&'static str, &'static str, Option<usize>)>,
    answer: Option<Answer>,
    keeps: bool,
}

thread_local! { static ACTIVE: RefCell<Option<Build>> = const { RefCell::new(None) }; }

fn with<T>(f: impl FnOnce(&mut Build) -> T) -> Option<T> {
    ACTIVE.with(|active| active.borrow_mut().as_mut().map(f))
}

struct Restore;
impl Drop for Restore {
    fn drop(&mut self) {
        ACTIVE.with(|active| active.take());
    }
}

fn write(text: &str) {
    let _ = io::stderr().lock().write_all(text.as_bytes());
}

impl Build {
    fn spin(&mut self) {
        if let Some(running) = self.running.as_ref().filter(|_| self.look.rich) {
            // One row only: a wrapped spinner leaves copies behind when it redraws.
            let room = Look::stderr().width - 4;
            let spinner = cliclack::spinner();
            spinner.start(console::truncate_str(running.doing, room, "…"));
            self.spinner = Some(spinner);
        }
    }

    fn still(&mut self) {
        if let Some(spinner) = self.spinner.take() {
            spinner.clear();
        }
    }

    fn complete(&mut self) {
        self.still();
        let Some(step) = self.running.take() else {
            return;
        };
        let text = escape(&step.done);
        let took = duration(step.start.elapsed());
        if self.look.rich {
            let lines = paint(&text, &took, Style::new());
            let symbol = Frame.state_symbol(&ThemeState::Submit);
            write(&Frame.format_log(&lines.join("\n"), &symbol));
        } else {
            write(&format!("{text} {took}\n"));
        }
    }

    fn trace(&mut self, next: &'static str) {
        let now = Instant::now();
        let took = now.duration_since(self.phase_start).as_millis();
        let elapsed = now.duration_since(self.start).as_millis();
        if self.trace {
            self.still();
            write(&format!(
                "pi-aot trace command={} phase={} duration_ms={took} next={} elapsed_ms={elapsed}\n",
                self.command,
                self.phase.replace(' ', "_"),
                next.replace(' ', "_")
            ));
        }
        self.phase_start = now;
        self.phase = next;
    }

    fn finish(&mut self, failed: Option<&Error>) {
        let (label, reason, count) = match failed {
            Some(_) => ("Failed", "", None),
            None => self.recorded.unwrap_or(("Pending", "", None)),
        };
        let active = matches!(label, "Ready" | "Reused");
        if active {
            self.complete();
        }
        self.still();
        self.running = None;
        self.trace(label);
        let (lead, color) = match label {
            "Ready" => ("Build active.", Style::new().green()),
            "Reused" => ("Build already active.", Style::new().green()),
            "Failed" => ("Failed.", Style::new().red()),
            "Official" if !self.keeps => ("Using official Pi.", Style::new().yellow()),
            _ => ("Not activated.", Style::new().yellow()),
        };
        let text = match failed {
            Some(err) => failure(err).to_string(),
            None if active => format!("{} compiled in", extensions(count.unwrap_or(0))),
            None if label == "Pending" => self.unapproved().to_string(),
            None => explain(reason).to_string(),
        };
        let rest = format!("{text}, {}", duration(self.start.elapsed()));
        if self.look.rich {
            write(&Frame.format_outro(&paint(lead, &rest, color.bold()).join("\n   ")));
        } else {
            write(&format!("{lead} {rest}\n"));
        }
    }

    fn unapproved(&self) -> &'static str {
        match self.answer {
            Some(Answer::No) if self.keeps => "Test declined. Pi keeps using the previous build",
            Some(Answer::No) => "Test declined. Using official Pi for now",
            Some(Answer::Unavailable) => "Testing needs a terminal. Run pi-aot rebuild in one",
            _ => "The new build needs your approval. Run pi-aot rebuild in a terminal",
        }
    }
}

/// Wrap `lead rest` for the frame, with `lead` styled and `rest` dim across line breaks.
fn paint(lead: &str, rest: &str, style: Style) -> Vec<String> {
    let text = format!("{lead} {rest}");
    let mut at = 0;
    view::wrap(&text, Look::stderr().width - 3)
        .into_iter()
        .map(|line| {
            at += text[at..].len() - text[at..].trim_start().len();
            let (head, tail) = line.split_at(lead.len().saturating_sub(at).min(line.len()));
            at += line.len();
            let mut out = String::new();
            if !head.is_empty() {
                out += &style.apply_to(head).to_string();
            }
            if !tail.is_empty() {
                out += &Style::new().dim().apply_to(tail).to_string();
            }
            out
        })
        .collect()
}

fn duration(time: Duration) -> String {
    let ms = time.as_millis();
    if ms < 59_950 {
        return format!("{:.1}s", ms as f64 / 1000.0);
    }
    let seconds = (ms + 500) / 1000;
    format!("{}m {:02}s", seconds / 60, seconds % 60)
}

pub(crate) fn extensions(count: usize) -> String {
    format!("{count} extension{}", if count == 1 { "" } else { "s" })
}

/// Complete the running step and stop drawing, so a prompt owns the terminal until the next step.
pub(crate) fn pause() {
    with(Build::complete);
}

/// Record how the permission question ended, for the final result.
pub(crate) fn answered(answer: Answer) {
    with(|build| build.answer = Some(answer));
}

/// Record whether Pi still starts the earlier build, when this one was not activated.
pub(crate) fn keeps(earlier: bool) {
    with(|build| build.keeps = earlier);
}

/// Print other output without a running spinner drawing over it.
pub(crate) fn above<T>(print: impl FnOnce() -> T) -> T {
    let spinning = with(|build| {
        let spinning = build.spinner.is_some();
        build.still();
        spinning
    });
    let value = print();
    if spinning == Some(true) {
        with(Build::spin);
    }
    value
}

/// Only for controlled details known where the error originated, never child output.
pub(crate) fn diagnostic(detail: &str) {
    if reporting() {
        super::error(detail);
    }
}

pub(crate) fn reporting() -> bool {
    ACTIVE.with(|active| active.borrow().is_some())
}

/// Start a step, completing the previous one. `phase` names it in traces only.
/// `done` replaces `doing` when it completes. An empty `done` is trace-only.
pub(crate) fn step(phase: &'static str, doing: &'static str, done: &'static str) {
    with(|build| {
        if !done.is_empty() {
            build.complete();
            build.running = Some(Running {
                doing,
                done: done.into(),
                start: Instant::now(),
            });
        }
        build.trace(phase);
        if build.spinner.is_none() {
            build.spin();
        }
    });
}

/// Replace the running step's completed text once its outcome is known.
pub(crate) fn done(text: String) {
    with(|build| {
        if let Some(running) = &mut build.running {
            running.done = text;
        }
    });
}

pub(crate) fn result(outcome: &'static str, reason: &'static str, embedded: Option<usize>) {
    with(|build| build.recorded = Some((outcome, reason, embedded)));
}

/// Why a finished run did not activate its build.
fn explain(reason: &str) -> &'static str {
    match reason {
        "rollback hold" | "build held after rollback" => {
            "This build is on hold after a rollback. Run pi-aot rebuild to lift the hold"
        }
        "compiler held after rollback" => HELD_BUN,
        "inputs changed before validation" | "inputs changed before activation" => CHANGED,
        "approval expired before validation" | "approval expired before activation" => {
            "Your approval no longer matches this build. Run pi-aot rebuild"
        }
        // Setup keeps the recorded exclusion, rebuild would try the extension again.
        "validation failed; exclusion retry required" => {
            "One extension failed its test. Run pi-aot setup to build without it"
        }
        "validation failed" => "The extensions failed their test. Run pi-aot rebuild to try again",
        "validation could not verify the build" => {
            "The test could not confirm that extensions match official Pi. Run pi-aot rebuild to try again"
        }
        "Pi package unavailable" => NO_PACKAGE,
        _ => "No build was activated. Run pi-aot rebuild to try again",
    }
}

const HELD_BUN: &str =
    "This Bun version is on hold after a rollback. Run pi-aot rebuild to lift the hold";
const CHANGED: &str = "Pi or its extensions changed during the build. Run pi-aot rebuild";
const NO_PACKAGE: &str = "Cannot find the Pi package files. Run pi-aot setup --upstream <path>";

fn failure(err: &Error) -> &'static str {
    match err.cause.as_str() {
        "compiler digest mismatch" => {
            return "The saved Bun does not match its checksum. Run pi-aot update-bun"
        }
        "selected compiler is held against automatic selection; run `pi-aot rebuild`" => {
            return HELD_BUN
        }
        "invalid pending compiler; run pi-aot update-bun" => {
            return "The waiting Bun update is damaged. Run pi-aot update-bun"
        }
        "no usable compiler is selected; run `pi-aot setup` or `pi-aot update-bun`" => {
            return "Bun is not installed yet. Run pi-aot setup"
        }
        "inputs changed during preparation"
        | "inputs changed before publish"
        | "snapshot changed during official probe"
        | "candidate snapshot is stale" => return CHANGED,
        "adapter prepare reported failures" => {
            return "Some extensions could not be bundled. Fix or remove them, then run pi-aot rebuild"
        }
        cause if cause.starts_with("cannot locate the Pi package for ") => return NO_PACKAGE,
        _ => {}
    }
    match err.phase.as_str() {
        "environment" => {
            "Cannot find the working directory or the Pi AOT state folder. Check PI_AOT_HOME"
        }
        "resolve" => {
            "Cannot find official Pi. Check your PATH or run pi-aot setup --upstream <path>"
        }
        "profile" => "Cannot find the Pi profile. Check --agent-dir",
        "fetch" => "Could not get a verified Bun. Check your connection and try again",
        "manage" => "Pi or Bun could not be prepared. Run pi-aot status, then pi-aot setup",
        "registry" | "lock" => {
            "Cannot use the Pi AOT state folder. Check its permissions or PI_AOT_HOME"
        }
        "stage" | "patch" | "compile" => {
            "Pi could not be compiled. This Pi version may not be supported. Set PI_AOT_DEBUG=1 for details"
        }
        "probe" => "The compiled Pi did not pass its checks. Set PI_AOT_DEBUG=1 for details",
        "store" | "shim" => "The build could not be activated. Run pi-aot status before retrying",
        _ => "The build did not finish. Run pi-aot status or set PI_AOT_DEBUG=1 for details",
    }
}

/// Why setup went on without the daily Bun check.
pub(crate) fn unscheduled(err: &Error) -> &'static str {
    if err.cause.contains("refusing foreign scheduler definition") {
        "The daily Bun check could not be scheduled. A task with its name was edited or was not made by pi-aot, so it was left alone. Remove that task and run pi-aot setup again, or run pi-aot daily yourself."
    } else if err.cause.contains("scheduler ownership mismatch") {
        "The daily Bun check could not be scheduled. Another copy of pi-aot already schedules it. Run pi-aot setup from that copy, or run pi-aot daily yourself."
    } else {
        "The daily Bun check could not be scheduled. Run pi-aot setup again, or run pi-aot daily yourself."
    }
}

/// A panic message would otherwise land on the spinner's row. indicatif draws nothing while panicking.
fn clear_on_panic() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let report = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let spinner = ACTIVE
                .try_with(|active| active.try_borrow_mut().ok()?.as_mut()?.spinner.take())
                .ok()
                .flatten();
            if spinner.is_some() {
                drop(spinner);
                write("\r\x1b[2K");
            }
            report(info);
        }));
    });
}

pub fn build<T>(cmd: Command, action: impl FnOnce() -> Result<T>) -> Result<T> {
    let command = match cmd {
        Command::Setup => "setup",
        Command::Rebuild => "rebuild",
        Command::UpdateBun => "update-bun",
        _ => return action(),
    };
    let look = Look::stderr();
    let now = Instant::now();
    ACTIVE.set(Some(Build {
        command,
        start: now,
        phase_start: now,
        phase: "Start",
        trace: env::var_os("PI_AOT_TRACE").as_deref() == Some("1".as_ref()),
        look,
        running: None,
        spinner: None,
        recorded: None,
        answer: None,
        keeps: false,
    }));
    let _restore = Restore;
    if look.rich {
        look.apply();
        clear_on_panic();
        write(&view::intro(&format!("Pi AOT {command}")));
    }
    match cmd {
        Command::Setup => step("Setup", "", ""),
        Command::Rebuild => step("Rebuild", "", ""),
        _ => step("Update", "Checking for a Bun update", "Bun ready"),
    }
    let response = action();
    with(|build| build.finish(response.as_ref().err()));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHILD: &str = "PI_AOT_TEST_TRANSCRIPT";

    fn child(test: &str) -> std::process::Command {
        let mut cmd = std::process::Command::new(env::current_exe().unwrap());
        cmd.args([
            "--exact",
            &format!("cli::build::tests::{test}"),
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env_remove("PI_AOT_TRACE")
        .env_remove("NO_COLOR");
        cmd
    }

    #[test]
    fn scoped_transcript() {
        if env::var_os(CHILD).is_some() {
            step("Outside", "", "Outside");
            let value = build(Command::Setup, || {
                step("Prepare", "Bundling extensions", "Bundled extensions");
                done("Bundled 2 extensions".into());
                step("Hidden", "", "");
                step("Compile", "Compiling Pi", "Compiled Pi");
                pause();
                pause();
                result("Ready", "build active", Some(2));
                Ok(42)
            })
            .unwrap();
            assert_eq!(value, 42);
            let failure = build::<()>(Command::Rebuild, || {
                step("Prepare", "Bundling extensions", "Bundled extensions");
                result("Ready", "premature", Some(1));
                Err(Error::new("private", "canary"))
            });
            assert_eq!(failure.unwrap_err().cause, "canary");
            assert!(!reporting());
            step("Outside", "", "Outside");
            diagnostic("Outside");
            return;
        }
        let output = child("scoped_transcript")
            .env("PI_AOT_TRACE", "1")
            .output()
            .unwrap();
        assert!(output.status.success());
        let err = String::from_utf8(output.stderr).unwrap();
        let (trace, lines): (Vec<_>, Vec<_>) = err
            .lines()
            .partition(|l| l.starts_with("pi-aot trace command="));
        let lines: Vec<_> = lines.iter().map(|l| timeless(l)).collect();
        assert_eq!(
            lines,
            [
                "Bundled 2 extensions #",
                "Compiled Pi #",
                "Build active. 2 extensions compiled in, #",
                "Failed. The build did not finish. Run pi-aot status or set PI_AOT_DEBUG=1 for details, #",
            ]
        );
        let phases: Vec<_> = trace
            .iter()
            .map(|line| {
                let words: Vec<_> = line.split(' ').collect();
                assert_eq!(words.len(), 7, "{line}");
                for (word, name) in [(words[4], "duration_ms="), (words[6], "elapsed_ms=")] {
                    word.strip_prefix(name).unwrap().parse::<u128>().unwrap();
                }
                [words[2], words[3], words[5]].join(" ")
            })
            .collect();
        assert_eq!(
            phases,
            [
                "command=setup phase=Start next=Setup",
                "command=setup phase=Setup next=Prepare",
                "command=setup phase=Prepare next=Hidden",
                "command=setup phase=Hidden next=Compile",
                "command=setup phase=Compile next=Ready",
                "command=rebuild phase=Start next=Rebuild",
                "command=rebuild phase=Rebuild next=Prepare",
                "command=rebuild phase=Prepare next=Failed",
            ]
        );
    }

    /// Replace the duration that ends a line.
    fn timeless(line: &str) -> String {
        match line.trim_end().rsplit_once(' ') {
            Some((text, time)) if time.ends_with('s') && time.starts_with(char::is_numeric) => {
                format!("{text} #")
            }
            _ => line.trim_end().to_string(),
        }
    }

    #[test]
    fn durations() {
        for (ms, text) in [
            (0, "0.0s"),
            (420, "0.4s"),
            (16_900, "16.9s"),
            (59_949, "59.9s"),
            (59_950, "1m 00s"),
            (65_400, "1m 05s"),
        ] {
            assert_eq!(duration(Duration::from_millis(ms)), text);
        }
        assert_eq!(extensions(1), "1 extension");
        assert_eq!(extensions(0), "0 extensions");
    }

    #[test]
    fn outcomes_say_what_pi_uses() {
        if env::var_os(CHILD).is_some() {
            for (answer, earlier) in [
                (Some(Answer::No), true),
                (Some(Answer::No), false),
                (Some(Answer::Unavailable), false),
                (None, true),
            ] {
                let _ = build(Command::Rebuild, || {
                    step(
                        "Validate",
                        "Testing extensions",
                        "Extensions match official Pi",
                    );
                    if let Some(answer) = answer {
                        answered(answer);
                    }
                    keeps(earlier);
                    result("Pending", "", None);
                    Ok(())
                });
            }
            for earlier in [true, false] {
                let _ = build(Command::UpdateBun, || {
                    keeps(earlier);
                    result("Official", "validation failed", None);
                    Ok(())
                });
            }
            for count in [1, 3] {
                let _ = build(Command::Setup, || {
                    result("Reused", "existing build active", Some(count));
                    Ok(())
                });
            }
            return;
        }
        let output = child("outcomes_say_what_pi_uses").output().unwrap();
        let err = String::from_utf8(output.stderr).unwrap();
        let lines: Vec<_> = err.lines().map(timeless).collect();
        assert_eq!(
            lines,
            [
                "Not activated. Test declined. Pi keeps using the previous build, #",
                "Not activated. Test declined. Using official Pi for now, #",
                "Not activated. Testing needs a terminal. Run pi-aot rebuild in one, #",
                "Not activated. The new build needs your approval. Run pi-aot rebuild in a terminal, #",
                "Not activated. The extensions failed their test. Run pi-aot rebuild to try again, #",
                "Using official Pi. The extensions failed their test. Run pi-aot rebuild to try again, #",
                "Build already active. 1 extension compiled in, #",
                "Build already active. 3 extensions compiled in, #",
            ]
        );
    }

    #[test]
    fn held_compiler_recommends_rebuild() {
        let err = Error::new(
            "manage",
            "selected compiler is held against automatic selection; run `pi-aot rebuild`",
        );
        assert!(failure(&err).contains("pi-aot rebuild"));
    }

    #[cfg(unix)]
    mod terminal {
        use super::*;
        use std::{fs::File, io::Read, os::fd::FromRawFd, process::Stdio, thread::sleep};

        /// Run a child test with a real terminal as stderr and return every byte it drew.
        fn drawn(test: &str, width: u16, vars: &[(&str, &str)]) -> String {
            let (mut master, mut slave) = (0, 0);
            let size = libc::winsize {
                ws_row: 50,
                ws_col: width,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let opened = unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &size as *const _ as *mut _,
                )
            };
            assert_eq!(opened, 0);
            let (mut master, slave) =
                unsafe { (File::from_raw_fd(master), Stdio::from_raw_fd(slave)) };
            let mut cmd = child(&format!("terminal::{test}"));
            cmd.env("TERM", "xterm-256color")
                .env("LC_ALL", "C.UTF-8")
                .envs(vars.iter().copied())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(slave);
            let mut child = cmd.spawn().unwrap();
            drop(cmd); // The terminal closes with its last writer.
            let mut bytes = Vec::new();
            let mut buffer = [0; 4096];
            while let Ok(n @ 1..) = master.read(&mut buffer) {
                bytes.extend(&buffer[..n]);
            }
            child.wait().unwrap();
            String::from_utf8(bytes).unwrap()
        }

        /// What the terminal shows after those bytes.
        fn screen(bytes: &str, width: usize) -> Vec<String> {
            let mut rows = vec![vec![' '; width]];
            let (mut row, mut col) = (0usize, 0usize);
            let mut chars = bytes.chars();
            while let Some(c) = chars.next() {
                match c {
                    '\r' => col = 0,
                    '\n' => row += 1,
                    '\x1b' => {
                        assert_eq!(chars.next(), Some('['));
                        let mut code = String::new();
                        let end = loop {
                            match chars.next().unwrap() {
                                c if c.is_ascii_alphabetic() => break c,
                                c => code.push(c),
                            }
                        };
                        let n = code.parse().unwrap_or(1);
                        match end {
                            'm' => {}
                            'A' => row = row.saturating_sub(n),
                            'B' => row += n,
                            'K' => rows[row].fill(' '),
                            other => panic!("unexpected sequence {code}{other}"),
                        }
                    }
                    c => {
                        if col == width {
                            (row, col) = (row + 1, 0);
                        }
                        while rows.len() <= row {
                            rows.push(vec![' '; width]);
                        }
                        rows[row][col] = c;
                        col += 1;
                    }
                }
                while rows.len() <= row {
                    rows.push(vec![' '; width]);
                }
            }
            let mut lines: Vec<_> = rows
                .iter()
                .map(|r| timeless(&r.iter().collect::<String>()))
                .collect();
            while lines.last().is_some_and(|l| l.is_empty()) {
                lines.pop();
            }
            lines
        }

        fn tick() {
            sleep(Duration::from_millis(250));
        }

        #[test]
        fn rich() {
            if env::var_os(CHILD).is_some() {
                let _ = build(Command::Rebuild, || {
                    step(
                        "Prepare",
                        "Bundling every extension of this profile",
                        "Bundled 2 extensions",
                    );
                    tick();
                    crate::cli::warning("Careful");
                    tick();
                    step("Smoke", "Starting the compiled Pi", "Compiled Pi starts");
                    tick();
                    pause();
                    tick();
                    write("Run this test?\n");
                    step(
                        "Validate",
                        "Testing extensions",
                        "Extensions match official Pi",
                    );
                    tick();
                    result("Ready", "build active", Some(2));
                    Ok(())
                });
                tick();
                write("end");
                return;
            }
            let bytes = drawn("rich", 90, &[]);
            assert!(bytes.contains("Bundling every extension of this profile"));
            assert!(bytes.contains("\x1b[32m") && !bytes.contains("\x1b[?25l"));
            assert_eq!(
                screen(&bytes, 90),
                [
                    "┌   Pi AOT rebuild",
                    "│",
                    "▲  Careful",
                    "◇  Bundled 2 extensions #",
                    "│",
                    "◇  Compiled Pi starts #",
                    "│",
                    "Run this test?",
                    "◇  Extensions match official Pi #",
                    "│",
                    "└  Build active. 2 extensions compiled in, #",
                    "end",
                ]
            );
            for width in [20, 45] {
                let bytes = drawn("rich", width, &[("NO_COLOR", "1")]);
                assert!(bytes.contains('…') || width == 45);
                assert!(!bytes.contains("\x1b[3") && !bytes.contains("\x1b[1m"));
                let shown = screen(&bytes, width.into());
                assert!(!shown.iter().any(|l| l.contains("ing ")), "{shown:#?}");
                assert_eq!(shown.iter().filter(|l| l.starts_with('◇')).count(), 3);
                assert_eq!(shown.iter().filter(|l| l.starts_with('└')).count(), 1);
            }
        }

        #[test]
        fn interrupted() {
            if let Some(kind) = env::var_os(CHILD) {
                let _ = build::<()>(Command::Rebuild, || {
                    step("Compile", "Compiling Pi", "Compiled Pi");
                    tick();
                    if kind == "panic" {
                        panic!("synthetic");
                    }
                    diagnostic("synthetic detail");
                    tick();
                    Err(Error::new("compile", "canary"))
                });
                return;
            }
            let shown = screen(&drawn("interrupted", 120, &[]), 120).join("\n");
            assert!(
                !shown.contains("Compil") && !shown.contains("canary"),
                "{shown}"
            );
            assert!(
                shown.contains("synthetic detail\n└  Failed. Pi could not"),
                "{shown}"
            );
            let shown = screen(&drawn("interrupted", 120, &[(CHILD, "panic")]), 120).join("\n");
            assert!(shown.contains("synthetic"), "{shown}");
            assert!(!shown.contains("Compil"), "{shown}");
        }
    }
}
