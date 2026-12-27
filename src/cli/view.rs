//! Framed output on a capable terminal, the same words as plain text elsewhere.
use super::escape;
use cliclack::Theme;
use console::{style, Term};
use std::env;
use std::io::{self, Write};

/// What one output stream can show. Decide per stream, never globally.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Look {
    /// Frame, symbols, spinner and cursor movement.
    pub rich: bool,
    pub color: bool,
    pub width: usize,
}

impl Look {
    #[cfg(test)]
    pub const PLAIN: Look = Look {
        rich: false,
        color: false,
        width: 80,
    };

    pub fn stdout() -> Look {
        Self::of(&Term::stdout())
    }

    pub fn stderr() -> Look {
        Self::of(&Term::stderr())
    }

    pub fn of(term: &Term) -> Look {
        Self::new(term.is_term() && ansi(term), term.size().1.into())
    }

    /// For a terminal that `Term` cannot wrap. `ansi` says whether it obeys escape sequences.
    pub fn new(ansi: bool, width: usize) -> Look {
        let rich = ansi && !console::is_dumb() && utf8();
        Look {
            rich,
            color: rich && env::var_os("NO_COLOR").is_none_or(|v| v.is_empty()),
            width: width.max(20),
        }
    }

    /// cliclack styles follow console's process-wide switch, which misreads an empty NO_COLOR.
    pub fn apply(self) {
        console::set_colors_enabled(self.color);
        console::set_colors_enabled_stderr(self.color);
    }
}

/// The frame needs UTF-8. macOS terminals always have it and Windows consoles take UTF-16.
fn utf8() -> bool {
    cfg!(any(windows, target_os = "macos"))
        || ["LC_ALL", "LC_CTYPE", "LANG"]
            .iter()
            .find_map(|name| env::var(name).ok().filter(|v| !v.is_empty()))
            .is_some_and(|v| {
                let v = v.to_ascii_uppercase();
                v.ends_with("UTF-8") || v.ends_with("UTF8")
            })
}

#[cfg(windows)]
fn ansi(term: &Term) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Console::{
        GetConsoleMode, SetConsoleMode, ENABLE_VIRTUAL_TERMINAL_PROCESSING as VT,
    };
    let handle = term.as_raw_handle();
    let mut mode = 0;
    // Older consoles refuse the flag and get plain text. MSYS terminals have no console mode.
    unsafe {
        if GetConsoleMode(handle, &mut mode) == 0 {
            return term.features().is_msys_tty();
        }
        mode & VT != 0 || SetConsoleMode(handle, mode | VT) != 0
    }
}

#[cfg(not(windows))]
fn ansi(_: &Term) -> bool {
    true
}

/// cliclack's default theme, used as a formatter so output can go to any stream.
pub(crate) struct Frame;
impl Theme for Frame {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tone {
    Good,
    Info,
    Warn,
    Bad,
}

impl Tone {
    fn symbol(self) -> String {
        match self {
            Tone::Good => Frame.active_symbol(),
            Tone::Info => Frame.info_symbol(),
            Tone::Warn => Frame.warning_symbol(),
            Tone::Bad => Frame.error_symbol(),
        }
    }
}

/// Raw text: rendering escapes it, so callers never do.
#[derive(Clone, Debug)]
pub(crate) enum Line {
    Field(String, String),
    Text(String),
    Detail(String),
}

#[derive(Clone, Debug)]
pub(crate) struct Section {
    pub tone: Tone,
    pub title: String,
    pub lines: Vec<Line>,
}

impl Section {
    pub fn new(tone: Tone, title: impl Into<String>) -> Self {
        Section {
            tone,
            title: title.into(),
            lines: Vec::new(),
        }
    }

    pub fn field(mut self, label: &str, value: impl Into<String>) -> Self {
        self.lines.push(Line::Field(label.into(), value.into()));
        self
    }

    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.lines.push(Line::Text(text.into()));
        self
    }

    pub fn detail(mut self, text: impl Into<String>) -> Self {
        self.lines.push(Line::Detail(text.into()));
        self
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Report {
    /// Shown only in the frame, such as "Pi AOT rollback".
    pub heading: String,
    pub sections: Vec<Section>,
    pub end: String,
    /// Quieter text after `end`.
    pub hint: String,
}

const LABEL: usize = 10;
const GUTTER: usize = 3;

impl Report {
    pub fn new(heading: &str, end: &str) -> Self {
        Report {
            heading: heading.into(),
            sections: Vec::new(),
            end: end.into(),
            hint: String::new(),
        }
    }

    pub fn print(&self) {
        // A closed pipe is not an error for a report.
        let _ = io::stdout()
            .lock()
            .write_all(self.render(Look::stdout()).as_bytes());
    }

    pub fn render(&self, look: Look) -> String {
        if !look.rich {
            return self.plain();
        }
        look.apply();
        let mut out = intro(&self.heading);
        for section in &self.sections {
            out += &Frame.format_log(&section.body(look.width), &section.tone.symbol());
        }
        out + &outro(&self.end, &self.hint, look.width)
    }

    fn plain(&self) -> String {
        let mut out = String::new();
        for section in &self.sections {
            out += &escape(&section.title);
            out.push('\n');
            for line in &section.lines {
                out += &match line {
                    Line::Field(k, v) => format!("  {:<LABEL$}  {}\n", escape(k), escape(v)),
                    Line::Text(t) => format!("  {}\n", escape(t)),
                    Line::Detail(t) => format!("    {}\n", escape(t)),
                };
            }
            out.push('\n');
        }
        out += &escape(&self.end);
        if !self.hint.is_empty() {
            out.push(' ');
            out += &escape(&self.hint);
        }
        out.push('\n');
        out
    }
}

impl Section {
    fn body(&self, width: usize) -> String {
        let mut out: Vec<String> = wrap(&self.title, width - GUTTER)
            .into_iter()
            .map(|l| style(l).bold().to_string())
            .collect();
        for line in &self.lines {
            match line {
                Line::Field(label, value) => out.extend(field(label, value, width - GUTTER)),
                Line::Text(text) => out.extend(wrap(text, width - GUTTER)),
                Line::Detail(text) => out.extend(
                    wrap(text, width - GUTTER - 2)
                        .into_iter()
                        .map(|l| style(format!("  {l}")).dim().to_string()),
                ),
            }
        }
        out.join("\n")
    }
}

/// A dim label column and a value that wraps under itself. Very narrow terminals stack them.
pub(crate) fn field(label: &str, value: &str, width: usize) -> Vec<String> {
    let label = escape(label);
    if width < LABEL + 18 {
        let mut lines = vec![style(label).dim().to_string()];
        lines.extend(
            wrap(value, width.saturating_sub(2))
                .into_iter()
                .map(|l| format!("  {l}")),
        );
        return lines;
    }
    wrap(value, width - LABEL - 2)
        .into_iter()
        .enumerate()
        .map(|(i, line)| {
            let key = if i == 0 { label.as_str() } else { "" };
            format!("{}  {line}", style(format!("{key:<LABEL$}")).dim())
        })
        .collect()
}

/// Escape, then wrap at spaces. Long paths break rather than lose characters.
pub(crate) fn wrap(text: &str, width: usize) -> Vec<String> {
    // The default optimal fit may overflow a line to save another.
    let options = textwrap::Options::new(width.max(8))
        .wrap_algorithm(textwrap::WrapAlgorithm::FirstFit)
        .word_splitter(textwrap::WordSplitter::NoHyphenation);
    textwrap::wrap(&escape(text), options)
        .into_iter()
        .map(|l| l.into_owned())
        .collect()
}

pub(crate) fn intro(heading: &str) -> String {
    let heading = format!(" {} ", escape(heading));
    Frame.format_intro(&style(heading).black().on_cyan().to_string())
}

pub(crate) fn outro(end: &str, hint: &str, width: usize) -> String {
    let mut lines = wrap(end, width - GUTTER);
    let used = lines.last().map_or(0, |l| console::measure_text_width(l));
    let hint = escape(hint);
    if hint.is_empty() {
    } else if lines.len() == 1 && used + 1 + console::measure_text_width(&hint) <= width - GUTTER {
        lines[0] += &format!(" {}", style(&hint).dim());
    } else {
        lines.extend(
            wrap(&hint, width - GUTTER)
                .into_iter()
                .map(|l| style(l).dim().to_string()),
        );
    }
    Frame.format_outro(&lines.join("\n   "))
}

/// A framed message between other output.
pub(crate) fn log(tone: Tone, message: &str, look: Look) -> String {
    look.apply();
    let text = wrap(message, look.width - GUTTER).join("\n");
    Frame.format_log_with_spacing(&text, &tone.symbol(), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> Report {
        let mut report = Report::new("Pi AOT", "Nothing to do.");
        report.hint = "pi-aot status --verbose shows paths".into();
        report.sections.push(
            Section::new(Tone::Warn, "One\x1b[2J")
                .field(
                    "Local",
                    "alpha, beta-gamma, delta, 漢字漢字漢字, epsilon-zeta",
                )
                .text("/a/very/long/path/that/does/not/fit/in/a/narrow/terminal/index.ts")
                .detail("why \u{202e}"),
        );
        report
    }

    #[test]
    fn plain_has_no_frame_or_active_characters() {
        let text = report().render(Look::PLAIN);
        assert_eq!(
            text,
            "One\\u{1b}[2J\n  Local       alpha, beta-gamma, delta, 漢字漢字漢字, epsilon-zeta\n  /a/very/long/path/that/does/not/fit/in/a/narrow/terminal/index.ts\n    why \\u{202e}\n\nNothing to do. pi-aot status --verbose shows paths\n"
        );
    }

    #[test]
    fn frame_fits_the_terminal_without_losing_text() {
        for width in [20, 45, 90] {
            let look = Look {
                rich: true,
                color: false,
                width,
            };
            let text = report().render(look);
            for line in text.lines() {
                assert!(
                    console::measure_text_width(line) <= width,
                    "{width}: {line}"
                );
            }
            assert!(!text.contains('\u{202e}') && !text.contains("\x1b[2J"));
            let joined: String = text
                .lines()
                .map(|l| l.chars().skip(GUTTER).collect::<String>())
                .collect();
            assert!(
                joined.contains("/terminal/index.ts") || width == 20,
                "{text}"
            );
        }
    }
}
