//! Ask for permission on the controlling terminal, never on redirected input.
use super::names::{groups, name_all};
use super::view::{field, wrap, Frame, Look, Report, Section, Tone};
use cliclack::{Theme, ThemeState};
use console::{measure_text_width, style, Emoji};
use std::{io, ops::ControlFlow, path::Path};

const TITLE: &str = "Extensions to test";
const NONE: &str = "None. Pi will be tested without extensions.";
const RISK: &str = "Testing runs their code in a temporary profile. It is not a sandbox: \
                    it can read and change your files and use the network.";
const QUESTION: &str = "Run this test?";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    Yes,
    No,
    /// No controlling terminal to ask on.
    Unavailable,
}

/// Show what a test would run and its risk, then ask. Anything but an explicit yes is not a yes.
pub(crate) fn ask(agent: &Path, entries: &[String]) -> Answer {
    let Some((mut tty, look)) = tty::open() else {
        return Answer::Unavailable;
    };
    match converse(&mut tty, look, agent, entries) {
        Ok(true) => Answer::Yes,
        _ => Answer::No,
    }
}

/// A terminal in raw mode: no echo, no signals from keys. Dropping it restores the modes.
trait Terminal {
    fn write(&mut self, text: &str) -> io::Result<()>;
    /// Discard input typed so far.
    fn flush(&mut self) -> io::Result<()>;
    fn key(&mut self) -> io::Result<Key>;
    fn width(&self) -> usize;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Char(char),
    Enter,
    Erase,
    Move,
    /// Ctrl-C, Ctrl-D, Esc or end of input.
    Stop,
    Other,
}

fn key_of(c: char) -> Key {
    match c {
        '\r' | '\n' => Key::Enter,
        '\u{3}' | '\u{4}' | '\u{1b}' => Key::Stop,
        '\u{8}' | '\u{7f}' => Key::Erase,
        c if c.is_control() => Key::Other,
        c => Key::Char(c),
    }
}

fn converse(
    t: &mut impl Terminal,
    look: Look,
    agent: &Path,
    entries: &[String],
) -> io::Result<bool> {
    let groups = groups(&name_all(agent, entries, true));
    if look.rich {
        look.apply();
        t.write(&framed(&groups, look.width))?;
        t.flush()?;
        ask_widget(t)
    } else {
        t.write(&plain(&groups))?;
        t.flush()?;
        ask_line(t)
    }
}

fn plain(groups: &[(&str, String)]) -> String {
    let mut section = Section::new(Tone::Info, TITLE);
    if groups.is_empty() {
        section = section.text(NONE);
    }
    for (label, names) in groups {
        section = section.field(label, names);
    }
    let mut report = Report::new("", RISK);
    report.sections.push(section);
    report.render(Look {
        rich: false,
        color: false,
        width: 80,
    })
}

/// cliclack's note box, which itself wraps to the width of stderr.
fn framed(groups: &[(&str, String)], width: usize) -> String {
    let max = width.min(80) - 6;
    let mut body = vec![String::new()];
    if groups.is_empty() {
        body.extend(wrap(NONE, max));
    }
    for (label, names) in groups {
        body.extend(field(label, names, max));
    }
    body.push(String::new());
    body.extend(
        wrap(RISK, max)
            .into_iter()
            .map(|l| style(l).dim().to_string()),
    );
    let title = wrap(TITLE, max);
    let inner = body
        .iter()
        .chain(&title)
        .map(|l| measure_text_width(l))
        .max()
        .unwrap_or(0);

    let color = Frame.bar_color(&ThemeState::Submit);
    let bar = color.apply_to(Emoji("│", "|")).to_string();
    let rule = |n: usize, corner: Emoji| {
        let line = Emoji("─", "-").to_string().repeat(n);
        color.apply_to(format!("{line}{corner}")).to_string()
    };
    let mut out = String::new();
    for (i, line) in title.iter().enumerate() {
        let start = if i == 0 {
            Frame.state_symbol(&ThemeState::Submit)
        } else {
            bar.clone()
        };
        out += &format!("{start}  {line}");
        if i + 1 == title.len() {
            let left = inner + 1 - measure_text_width(line);
            out += &format!(" {}", rule(left, Emoji("╮", "+")));
        }
        out.push('\n');
    }
    for line in &body {
        let pad = " ".repeat(inner - measure_text_width(line));
        out += &format!("{bar}  {line}{pad}  {bar}\n");
    }
    out + &format!(
        "{}{}\n{bar}\n",
        Frame.remark_symbol(),
        rule(inner + 4, Emoji("╯", "+"))
    )
}

fn question(state: &ThemeState, yes: bool) -> String {
    Frame.format_header(state, QUESTION)
        + &Frame.format_confirm(state, yes)
        + &Frame.format_footer(state)
}

/// The next selection, or the answer.
fn press(yes: bool, key: Key) -> ControlFlow<bool, bool> {
    match key {
        Key::Char('y' | 'Y') => ControlFlow::Break(true),
        Key::Char('n' | 'N') | Key::Stop => ControlFlow::Break(false),
        Key::Enter => ControlFlow::Break(yes),
        Key::Move => ControlFlow::Continue(!yes),
        _ => ControlFlow::Continue(yes),
    }
}

fn ask_widget(t: &mut impl Terminal) -> io::Result<bool> {
    let mut yes = false;
    let mut drawn = question(&ThemeState::Active, yes);
    t.write(&drawn)?;
    loop {
        let (state, answer) = match press(yes, t.key()?) {
            ControlFlow::Continue(same) if same == yes => continue,
            ControlFlow::Continue(other) => {
                yes = other;
                (ThemeState::Active, None)
            }
            ControlFlow::Break(answer) => (ThemeState::Submit, Some(answer)),
        };
        let next = question(&state, answer.unwrap_or(yes));
        let up = rows(&drawn, t.width());
        t.write(&format!("\x1b[{up}A\r\x1b[J{next}"))?;
        if let Some(answer) = answer {
            return Ok(answer);
        }
        drawn = next;
    }
}

/// Terminal rows `text` takes once lines wider than the terminal wrap.
fn rows(text: &str, width: usize) -> usize {
    text.lines()
        .map(|l| measure_text_width(l).div_ceil(width.max(1)).max(1))
        .sum()
}

fn ask_line(t: &mut impl Terminal) -> io::Result<bool> {
    t.write(&format!("{QUESTION} [y/N] "))?;
    let mut line = String::new();
    let entered = loop {
        match t.key()? {
            Key::Char(c) => {
                line.push(c);
                // One column per key, so erasing one stays correct.
                let echo = if c.is_ascii() { c } else { '?' };
                t.write(&echo.to_string())?;
            }
            Key::Erase if line.pop().is_some() => t.write("\u{8} \u{8}")?,
            Key::Enter => break true,
            Key::Stop => break false,
            _ => {}
        }
    };
    t.write("\n")?;
    Ok(entered && matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

/// Read one key from raw bytes. `next(false)` waits only briefly, to tell Esc from a sequence.
#[cfg(unix)]
fn decode(mut next: impl FnMut(bool) -> io::Result<Option<u8>>) -> io::Result<Key> {
    let Some(first) = next(true)? else {
        return Ok(Key::Stop);
    };
    if first != 0x1b {
        return Ok(key_of(first.into()));
    }
    match next(false)? {
        None | Some(0x1b) => Ok(Key::Stop),
        Some(b'[' | b'O') => loop {
            match next(false)? {
                Some(b'A'..=b'D') => return Ok(Key::Move),
                None | Some(0x40..=0x7e) => return Ok(Key::Other),
                _ => {}
            }
        },
        // Alt with a key, which is not that key.
        Some(_) => Ok(Key::Other),
    }
}

#[cfg(unix)]
mod tty {
    use super::{decode, Key, Look, Terminal};
    use console::Term;
    use std::{
        fs::{File, OpenOptions},
        io::{self, Read, Write},
        mem::MaybeUninit,
        os::fd::AsRawFd,
    };

    pub(super) struct Tty {
        file: File,
        term: Term,
        original: libc::termios,
        raw: libc::termios,
    }

    fn check(result: libc::c_int) -> io::Result<()> {
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) fn open() -> Option<(Tty, Look)> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .ok()?;
        let term = Term::read_write_pair(file.try_clone().ok()?, file.try_clone().ok()?);
        let look = Look::of(&term);
        let mut original = MaybeUninit::uninit();
        check(unsafe { libc::tcgetattr(file.as_raw_fd(), original.as_mut_ptr()) }).ok()?;
        let original = unsafe { original.assume_init() };
        let mut raw = original;
        // Without ISIG, Ctrl-C is a key and Ctrl-Z cannot stop us with these modes set.
        raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ECHONL | libc::ISIG | libc::IEXTEN);
        raw.c_cc[libc::VMIN] = 1;
        raw.c_cc[libc::VTIME] = 0;
        let tty = Tty {
            file,
            term,
            original,
            raw,
        };
        tty.set(libc::TCSAFLUSH, &raw).ok()?;
        Some((tty, look))
    }

    impl Tty {
        fn set(&self, when: libc::c_int, modes: &libc::termios) -> io::Result<()> {
            check(unsafe { libc::tcsetattr(self.file.as_raw_fd(), when, modes) })
        }

        /// None is end of input or, without `wait`, a tenth of a second of silence.
        /// Uses the terminal's own timer because macOS cannot poll /dev/tty.
        fn byte(&mut self, wait: bool) -> io::Result<Option<u8>> {
            if (self.raw.c_cc[libc::VMIN] == 1) != wait {
                self.raw.c_cc[libc::VMIN] = wait.into();
                self.raw.c_cc[libc::VTIME] = (!wait).into();
                self.set(libc::TCSANOW, &self.raw)?;
            }
            let mut byte = [0];
            loop {
                match self.file.read(&mut byte) {
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    read => return Ok((read? == 1).then_some(byte[0])),
                }
            }
        }
    }

    impl Terminal for Tty {
        fn write(&mut self, text: &str) -> io::Result<()> {
            self.file.write_all(text.as_bytes())
        }

        fn flush(&mut self) -> io::Result<()> {
            check(unsafe { libc::tcflush(self.file.as_raw_fd(), libc::TCIFLUSH) })
        }

        fn key(&mut self) -> io::Result<Key> {
            decode(|wait| self.byte(wait))
        }

        fn width(&self) -> usize {
            self.term.size().1.into()
        }
    }

    impl Drop for Tty {
        fn drop(&mut self) {
            // Also discards the rest of a typed "yes", which would reach the shell.
            let _ = self.set(libc::TCSAFLUSH, &self.original);
        }
    }
}

#[cfg(windows)]
mod tty {
    use super::{key_of, Key, Look, Terminal};
    use std::{
        fs::{File, OpenOptions},
        io,
        mem::zeroed,
        os::windows::io::AsRawHandle,
        ptr::null,
    };
    use windows_sys::Win32::System::Console::*;

    const LEFT: u16 = 0x25;
    const DOWN: u16 = 0x28;

    pub(super) struct Tty {
        input: File,
        output: File,
        modes: (u32, u32),
    }

    fn check(result: i32) -> io::Result<()> {
        if result != 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// Fails when the handle is not a console. Needs read access, also for output.
    fn mode(file: &File) -> Option<u32> {
        let mut mode = 0;
        check(unsafe { GetConsoleMode(file.as_raw_handle(), &mut mode) }).ok()?;
        Some(mode)
    }

    pub(super) fn open() -> Option<(Tty, Look)> {
        let open = |name| OpenOptions::new().read(true).write(true).open(name).ok();
        let (input, output) = (open("CONIN$")?, open("CONOUT$")?);
        let tty = Tty {
            modes: (mode(&input)?, mode(&output)?),
            input,
            output,
        };
        // Key events only. Without processed input, Ctrl-C is a key and not a signal.
        let raw = tty.modes.0
            & !(ENABLE_PROCESSED_INPUT
                | ENABLE_LINE_INPUT
                | ENABLE_ECHO_INPUT
                | ENABLE_WINDOW_INPUT
                | ENABLE_MOUSE_INPUT
                | ENABLE_VIRTUAL_TERMINAL_INPUT);
        check(unsafe { SetConsoleMode(tty.input.as_raw_handle(), raw) }).ok()?;
        let vt = tty.modes.1
            | ENABLE_PROCESSED_OUTPUT
            | ENABLE_WRAP_AT_EOL_OUTPUT
            | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
        // Older consoles refuse this and get the line form.
        let ansi = unsafe { SetConsoleMode(tty.output.as_raw_handle(), vt) } != 0;
        let look = Look::new(ansi, tty.width());
        Some((tty, look))
    }

    impl Terminal for Tty {
        /// UTF-16, because a plain file write goes through the console code page.
        fn write(&mut self, text: &str) -> io::Result<()> {
            let text: Vec<u16> = text.encode_utf16().collect();
            let mut rest = text.as_slice();
            while !rest.is_empty() {
                let mut written = 0;
                check(unsafe {
                    WriteConsoleW(
                        self.output.as_raw_handle(),
                        rest.as_ptr().cast(),
                        rest.len().min(8192) as u32,
                        &mut written,
                        null(),
                    )
                })?;
                if written == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                rest = &rest[written as usize..];
            }
            Ok(())
        }

        fn flush(&mut self) -> io::Result<()> {
            check(unsafe { FlushConsoleInputBuffer(self.input.as_raw_handle()) })
        }

        fn key(&mut self) -> io::Result<Key> {
            loop {
                let mut record: INPUT_RECORD = unsafe { zeroed() };
                let mut read = 0;
                check(unsafe {
                    ReadConsoleInputW(self.input.as_raw_handle(), &mut record, 1, &mut read)
                })?;
                if read == 0 {
                    return Ok(Key::Stop);
                }
                if u32::from(record.EventType) != KEY_EVENT {
                    continue;
                }
                let (event, unit) = unsafe {
                    let event = record.Event.KeyEvent;
                    (event, event.uChar.UnicodeChar)
                };
                if event.bKeyDown == 0 {
                    continue;
                }
                return Ok(match (event.wVirtualKeyCode, unit) {
                    (LEFT..=DOWN, 0) => Key::Move,
                    (_, 0) => Key::Other,
                    // Ctrl-Z ends console input here.
                    (_, 0x1a) => Key::Stop,
                    _ if event.dwControlKeyState & (LEFT_ALT_PRESSED | RIGHT_ALT_PRESSED) != 0 => {
                        Key::Other
                    }
                    _ => key_of(char::from_u32(unit.into()).unwrap_or('\u{fffd}')),
                });
            }
        }

        fn width(&self) -> usize {
            let mut info: CONSOLE_SCREEN_BUFFER_INFO = unsafe { zeroed() };
            let ok = unsafe { GetConsoleScreenBufferInfo(self.output.as_raw_handle(), &mut info) };
            let width = i32::from(info.srWindow.Right) - i32::from(info.srWindow.Left) + 1;
            if ok == 0 {
                80
            } else {
                width.max(1) as usize
            }
        }
    }

    impl Drop for Tty {
        fn drop(&mut self) {
            // Also discards the rest of a typed "yes", which would reach the shell.
            let _ = self.flush();
            unsafe {
                SetConsoleMode(self.input.as_raw_handle(), self.modes.0);
                SetConsoleMode(self.output.as_raw_handle(), self.modes.1);
            }
        }
    }
}

#[cfg(test)]
struct Script<'a> {
    keys: std::collections::VecDeque<Key>,
    out: &'a mut String,
    width: usize,
}

#[cfg(test)]
impl Terminal for Script<'_> {
    fn write(&mut self, text: &str) -> io::Result<()> {
        self.out.push_str(text);
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn key(&mut self) -> io::Result<Key> {
        Ok(self.keys.pop_front().unwrap_or(Key::Stop))
    }
    fn width(&self) -> usize {
        self.width
    }
}

/// The line form over scripted input that then ends.
#[cfg(test)]
pub(crate) fn replay(agent: &Path, entries: &[String], input: &str, out: &mut String) -> bool {
    let mut script = Script {
        keys: input.chars().map(key_of).collect(),
        out,
        width: 80,
    };
    converse(&mut script, Look::PLAIN, agent, entries).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use console::strip_ansi_codes;

    const AGENT: &str = if cfg!(windows) { r"C:\agent" } else { "/agent" };

    fn ids(paths: &[&str]) -> Vec<String> {
        paths
            .iter()
            .map(|p| {
                let path = format!("{AGENT}/{p}");
                let path = if cfg!(windows) {
                    path.replace('/', "\\")
                } else {
                    path
                };
                format!("global:{path}")
            })
            .collect()
    }

    fn sample() -> Vec<String> {
        ids(&[
            "extensions/alpha.ts",
            "extensions/beta/index.ts",
            "git/example.com/one/tool/index.ts",
            "git/example.com/two/tool/index.ts",
            "npm/node_modules/@scope/pkg/index.js",
            "npm/node_modules/@scope/pkg/other.js",
            "somewhere/else/with/a/long/path/that/must/wrap/inside/the/frame/entry-point.ts",
            "extensions/漢字漢字漢字漢字漢字漢字漢字.ts",
        ])
    }

    fn boxed(entries: &[String], width: usize) -> String {
        let groups = groups(&name_all(Path::new(AGENT), entries, true));
        strip_ansi_codes(&framed(&groups, width)).into_owned()
    }

    #[test]
    fn frame_shows_every_extension_and_fits() {
        for width in [20, 45, 90] {
            let text = boxed(&sample(), width);
            let lines: Vec<_> = text.lines().collect();
            let full = measure_text_width(lines[lines.len() - 2]);
            assert!(full <= width, "{width}:\n{text}");
            for line in &lines[wrap(TITLE, width - 6).len() - 1..lines.len() - 1] {
                assert_eq!(measure_text_width(line), full, "{width}:\n{text}");
            }
            // Rejoin what wrapping split.
            let joined: String = text
                .chars()
                .filter(|c| !c.is_whitespace() && !"│|".contains(*c))
                .collect();
            for name in [
                "alpha,beta,漢字漢字漢字漢字漢字漢字漢字",
                "one/tool,two/tool",
                "@scope/pkg/index.js,@scope/pkg/other.js",
                "entry-point.ts",
                "It is not a sandbox: it can read and change your files and use the network.",
            ] {
                let name = name.replace(' ', "");
                assert!(joined.contains(&name), "{width} {name}:\n{text}");
            }
        }
    }

    #[test]
    fn both_forms_escape_and_explain_an_empty_list() {
        let bad = ids(&["extensions/bad\n\x1b[2J\u{202e}.ts"]);
        let mut line = String::new();
        assert!(!replay(Path::new(AGENT), &bad, "n\n", &mut line));
        for text in [line, boxed(&bad, 90)] {
            assert!(text.contains(r"bad\n\u{1b}[2J\u{202e}"), "{text}");
            assert!(!text.contains(['\x1b', '\u{202e}']));
        }
        let mut line = String::new();
        assert!(!replay(Path::new(AGENT), &[], "", &mut line));
        for text in [line, boxed(&[], 90)] {
            assert!(text.contains("Pi will be tested without extensions."));
        }
    }

    #[test]
    fn line_form_text() {
        let mut text = String::new();
        assert!(replay(Path::new(AGENT), &sample()[..5], "y\n", &mut text));
        assert_eq!(
            text,
            "Extensions to test\n  Local       alpha, beta\n  Git         one/tool, two/tool\n  npm         @scope/pkg\n\nTesting runs their code in a temporary profile. It is not a sandbox: it can read and change your files and use the network.\nRun this test? [y/N] y\n"
        );
    }

    #[test]
    fn line_form_needs_a_whole_yes_line() {
        let ask = |input| replay(Path::new(AGENT), &[], input, &mut String::new());
        for yes in ["y\n", "Y\r", "yes\n", "YES\n", "nx\u{8}\u{7f}y\n", " y \n"] {
            assert!(ask(yes), "{yes:?}");
        }
        for no in [
            "",
            "\n",
            "n\n",
            "y",
            "yes",
            "ye\n",
            "yy\n",
            "yes please\n",
            "yé\n",
            "y\u{3}\n",
            "y\u{4}\n",
            "\u{1b}y\n",
            "x\ny\n",
        ] {
            assert!(!ask(no), "{no:?}");
        }
    }

    #[test]
    fn keys_answer_or_move() {
        use ControlFlow::{Break, Continue};
        for yes in [false, true] {
            for (key, expect) in [
                (Key::Char('y'), Break(true)),
                (Key::Char('Y'), Break(true)),
                (Key::Char('n'), Break(false)),
                (Key::Char('N'), Break(false)),
                (Key::Enter, Break(yes)),
                (Key::Stop, Break(false)),
                (Key::Move, Continue(!yes)),
                (Key::Char(' '), Continue(yes)),
                (Key::Erase, Continue(yes)),
                (Key::Other, Continue(yes)),
            ] {
                assert_eq!(press(yes, key), expect, "{key:?}");
            }
        }
    }

    /// Apply our output to a screen where the cursor only moves the ways we use.
    fn screen(out: &str, width: usize) -> Vec<String> {
        let mut rows = vec![String::new()];
        let (mut row, mut chars) = (0, out.chars().peekable());
        while let Some(c) = chars.next() {
            match c {
                '\x1b' => {
                    let mut seq = String::new();
                    while !seq.ends_with(|c: char| c.is_ascii_alphabetic()) {
                        seq.push(chars.next().unwrap());
                    }
                    if let Some(n) = seq.strip_suffix('A') {
                        row -= n[1..].parse::<usize>().unwrap();
                    } else if seq == "[J" {
                        rows.truncate(row);
                        rows.push(String::new());
                    }
                }
                '\r' => {}
                '\n' => {
                    row += 1;
                    rows.push(String::new());
                }
                c => {
                    if rows[row].chars().count() == width {
                        row += 1;
                        rows.push(String::new());
                    }
                    rows[row].push(c);
                }
            }
        }
        rows
    }

    #[test]
    fn redraw_erases_exactly_what_it_drew() {
        for width in [9, 16, 17, 20, 45, 90] {
            let mut out = "kept\n".to_owned();
            let mut script = Script {
                keys: [Key::Move, Key::Other, Key::Move, Key::Move, Key::Enter].into(),
                out: &mut out,
                width,
            };
            assert!(ask_widget(&mut script).unwrap());
            let expect = format!("kept\n{}", question(&ThemeState::Submit, true));
            assert_eq!(screen(&out, width), screen(&expect, width), "{width}");
        }
        let done = question(&ThemeState::Submit, true);
        let done = strip_ansi_codes(&done);
        let words: Vec<_> = done
            .lines()
            .map(|l| l.trim_start_matches(|c: char| !c.is_whitespace()).trim())
            .collect();
        assert!(words[0].ends_with(QUESTION));
        assert_eq!(words[1], "Yes");
    }

    #[cfg(unix)]
    mod pty {
        use super::*;
        use std::{
            fs::File,
            io::{Read, Write},
            os::fd::{AsRawFd, FromRawFd},
            process::{Child, Command, Stdio},
            time::{Duration, Instant},
        };

        const CHILD: &str = "PI_AOT_TEST_PROMPT";
        const TTY: &str = "PI_AOT_TEST_PROMPT_TTY";
        const WIDGET: &str = "xterm-256color";

        #[test]
        fn decoding() {
            let keys = |bytes: &[u8]| {
                // A zero stands for silence.
                let mut bytes = bytes.iter().copied();
                let mut next = |_| Ok(bytes.next().filter(|b| *b != 0));
                std::iter::from_fn(|| match decode(&mut next).unwrap() {
                    Key::Stop => None,
                    key => Some(key),
                })
                .collect::<Vec<_>>()
            };
            assert_eq!(
                keys(b"\x1b[A\x1bOB\x1b[1;5Cy"),
                [Key::Move, Key::Move, Key::Move, Key::Char('y')]
            );
            // Alt-y, keypad and unknown sequences never contain an answer.
            assert_eq!(
                keys(b"\x1by\x1bOy\x1b[200~\x1a\r"),
                [Key::Other, Key::Other, Key::Other, Key::Other, Key::Enter]
            );
            for stop in [&b"\x1b\0y"[..], b"\x03y", b"\x04y", b""] {
                assert_eq!(keys(stop), []);
            }
        }

        #[test]
        fn child() {
            let Some(mode) = std::env::var_os(CHILD) else {
                return;
            };
            unsafe {
                // Survive the hangup, so the test sees the answer and not the signal.
                libc::signal(libc::SIGHUP, libc::SIG_IGN);
                assert!(libc::setsid() > 0);
            }
            if let Some(path) = std::env::var_os(TTY) {
                let tty = File::open(path).unwrap();
                assert_eq!(
                    unsafe { libc::ioctl(tty.as_raw_fd(), libc::TIOCSCTTY as _, 0) },
                    0
                );
            }
            if mode == "panic" {
                let _ = std::panic::catch_unwind(|| {
                    let mut tty = tty::open().unwrap().0;
                    tty.write(QUESTION).unwrap();
                    tty.key().unwrap();
                    panic!("on purpose");
                });
                std::process::exit(9);
            }
            std::process::exit(match ask(Path::new(AGENT), &sample()) {
                Answer::Yes => 10,
                Answer::No => 11,
                Answer::Unavailable => 12,
            });
        }

        struct Pty {
            master: Option<File>,
            _slave: File,
            child: Child,
            out: String,
            before: Vec<u64>,
        }

        impl Drop for Pty {
            fn drop(&mut self) {
                let _ = self.child.kill();
                let _ = self.child.wait();
            }
        }

        fn modes(tty: &File) -> Vec<u64> {
            let mut t = std::mem::MaybeUninit::uninit();
            assert_eq!(
                unsafe { libc::tcgetattr(tty.as_raw_fd(), t.as_mut_ptr()) },
                0
            );
            let t: libc::termios = unsafe { t.assume_init() };
            #[allow(clippy::unnecessary_cast)]
            [t.c_iflag, t.c_oflag, t.c_cflag, t.c_lflag]
                .into_iter()
                .map(|f| f as u64)
                .chain(t.c_cc.into_iter().map(u64::from))
                .collect()
        }

        /// Run the prompt in its own session with every standard stream redirected.
        fn start(mode: &str, term: &str, terminal: bool, ahead: &[u8]) -> Pty {
            let (mut master, mut slave) = (0, 0);
            let mut size: libc::winsize = unsafe { std::mem::zeroed() };
            (size.ws_row, size.ws_col) = (24, 45);
            let mut name = [0; 128];
            let opened = unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    name.as_mut_ptr(),
                    std::ptr::null_mut(),
                    &raw mut size,
                )
            };
            assert_eq!(opened, 0);
            let (mut master, slave) =
                unsafe { (File::from_raw_fd(master), File::from_raw_fd(slave)) };
            unsafe {
                libc::fcntl(master.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
                libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
                libc::fcntl(slave.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
            }
            let before = modes(&master);
            master.write_all(ahead).unwrap();
            let mut input = tempfile::tempfile().unwrap();
            input.write_all(b"y\nyes\n").unwrap();
            io::Seek::rewind(&mut input).unwrap();
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "cli::prompt::tests::pty::child",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(CHILD, mode)
                .env("TERM", term)
                .env("LC_ALL", "C.UTF-8")
                .env("LANG", "C.UTF-8")
                .stdin(input)
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if terminal {
                let name = unsafe { std::ffi::CStr::from_ptr(name.as_ptr()) };
                command.env(TTY, name.to_str().unwrap());
            }
            Pty {
                child: command.spawn().unwrap(),
                master: Some(master),
                _slave: slave,
                out: String::new(),
                before,
            }
        }

        impl Pty {
            fn pump(&mut self) {
                let mut buffer = [0; 4096];
                if let Some(Ok(n)) = self.master.as_mut().map(|m| m.read(&mut buffer)) {
                    self.out += &String::from_utf8_lossy(&buffer[..n]);
                }
                std::thread::sleep(Duration::from_millis(2));
            }

            fn wait_for(&mut self, text: &str) {
                let end = Instant::now() + Duration::from_secs(20);
                while !self.out.contains(text) {
                    assert!(Instant::now() < end, "no {text:?} in {}", self.out);
                    self.pump();
                }
            }

            fn send(&mut self, keys: &[u8]) {
                self.master.as_mut().unwrap().write_all(keys).unwrap();
            }

            fn code(&mut self) -> i32 {
                let end = Instant::now() + Duration::from_secs(20);
                loop {
                    self.pump();
                    if let Some(status) = self.child.try_wait().unwrap() {
                        self.pump();
                        if let Some(master) = &self.master {
                            assert_eq!(modes(master), self.before);
                        }
                        return status.code().expect("killed by a signal");
                    }
                    assert!(Instant::now() < end, "no answer: {}", self.out);
                }
            }
        }

        #[test]
        fn answers_and_restores_the_terminal() {
            for (term, keys, code) in [
                (WIDGET, &b"y"[..], 10),
                (WIDGET, b"yes\r", 10),
                (WIDGET, b"\x1b[C\r", 10),
                (WIDGET, b"\x1b[C\x1b[D\r", 11),
                (WIDGET, b"n", 11),
                (WIDGET, b"\r", 11),
                (WIDGET, b"\x1b", 11),
                (WIDGET, b"\x03", 11),
                (WIDGET, b"\x04", 11),
                ("dumb", b"y\r", 10),
                ("dumb", b"yes\n", 10),
                ("dumb", b"no\r", 11),
                ("dumb", b"\r", 11),
                ("dumb", b"y\x03", 11),
                ("dumb", b"y\x04", 11),
            ] {
                let mut pty = start("ask", term, true, b"");
                pty.wait_for(if term == WIDGET { "└" } else { "[y/N] " });
                pty.send(keys);
                assert_eq!(pty.code(), code, "{term} {keys:?}\n{}", pty.out);
                if term == WIDGET {
                    let last = strip_ansi_codes(pty.out.rsplit("\x1b[J").next().unwrap())
                        .replace('\r', "");
                    let word = if code == 10 { "Yes" } else { "No" };
                    let lines: Vec<_> = last.lines().map(str::trim_end).collect();
                    assert_eq!(lines, ["◇  Run this test?", &format!("│  {word}"), "│"]);
                } else {
                    assert!(!pty.out.contains('\x1b'));
                }
            }
        }

        #[test]
        fn typing_ahead_does_not_answer() {
            for (term, ahead) in [(WIDGET, &b"y"[..]), (WIDGET, b"y\n"), ("dumb", b"yes\n")] {
                let mut pty = start("ask", term, true, ahead);
                pty.wait_for(if term == WIDGET { "└" } else { "[y/N] " });
                std::thread::sleep(Duration::from_millis(100));
                assert!(pty.child.try_wait().unwrap().is_none(), "{term}");
                pty.send(b"\r");
                assert_eq!(pty.code(), 11, "{term}");
            }
        }

        #[test]
        fn hangup_declines() {
            for term in [WIDGET, "dumb"] {
                let mut pty = start("ask", term, true, b"");
                pty.wait_for(QUESTION);
                pty.master = None;
                assert_eq!(pty.code(), 11, "{term}");
            }
        }

        #[test]
        fn panic_restores_the_terminal() {
            let mut pty = start("panic", WIDGET, true, b"");
            pty.wait_for(QUESTION);
            pty.send(b"x");
            assert_eq!(pty.code(), 9);
        }

        #[test]
        fn no_terminal_is_unavailable() {
            let mut pty = start("ask", WIDGET, false, b"");
            assert_eq!(pty.code(), 12);
            assert_eq!(pty.out, "");
        }
    }
}
