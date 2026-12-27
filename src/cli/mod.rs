//! Human-readable manager output. Never route Pi's forwarded bytes through here.
//!
//! Only this module tree may use cliclack, console or clap.
pub mod args;
pub(crate) mod build;
pub(crate) mod names;
pub(crate) mod prompt;
mod reasons;
pub(crate) mod shim;
pub(crate) mod status;
pub(crate) mod view;

pub use build::build;
pub(crate) use build::{diagnostic, reporting, result, step};

use std::io::{self, Write};
use view::{Look, Tone};

/// Make control and bidirectional characters visible instead of active.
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

/// One result line on stdout for a command with nothing else to show.
pub(crate) fn finish(heading: &str, message: &str) {
    view::Report::new(heading, message).print();
}

pub fn warning(message: &str) {
    note(Tone::Warn, "pi-aot: warning: ", message);
}

pub fn error(message: &str) {
    note(Tone::Bad, "pi-aot: ", message);
}

fn note(tone: Tone, prefix: &str, message: &str) {
    let look = Look::stderr();
    let text = if look.rich {
        view::log(tone, message, look)
    } else {
        format!("{prefix}{}\n", escape(message))
    };
    build::above(|| {
        let _ = io::stderr().lock().write_all(text.as_bytes());
    });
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
}
