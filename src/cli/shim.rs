//! Results of `shim install` and `shim uninstall`.
use super::names::display_path;
use super::view::{Report, Section, Tone};
use crate::shim::{Added, Installed, PathRemoved, Uninstalled};
use std::path::Path;

fn show(path: &Path) -> String {
    display_path(&path.to_string_lossy(), cfg!(windows))
}

pub(crate) fn installed(done: &Installed) -> Report {
    let bin = show(&done.bin);
    let mut report = Report::new("Pi AOT shim", "");
    let title = if done.new {
        "Shim installed"
    } else {
        "Shim already installed"
    };
    report
        .sections
        .push(Section::new(Tone::Good, title).field("Directory", &bin));
    let ready = match &done.path.change {
        Added::Already if done.new => "The directory is already on your PATH.",
        Added::Already => "Nothing changed.",
        Added::Changed(place) => {
            report
                .sections
                .push(Section::new(Tone::Good, "PATH updated").field("Changed", place));
            "Open a new terminal, then run pi."
        }
        Added::Manual { reason, step } => {
            report.sections.push(
                Section::new(Tone::Warn, "Add the directory to PATH yourself")
                    .text(reason)
                    .text(step),
            );
            "Then open a new terminal and run pi."
        }
    };
    if let Some(other) = &done.path.shadowed_by {
        report.sections.push(
            Section::new(Tone::Warn, "Another pi comes first on PATH")
                .text(show(other))
                .detail(format!("Move {bin} ahead of it, or remove that file.")),
        );
        report.end = "New terminals will not use the shim yet.".into();
    } else {
        report.end = ready.into();
    }
    report
}

/// Only what the user should know. Empty when there was nothing to remove.
pub(crate) fn removed(done: &Uninstalled) -> Vec<Section> {
    let mut sections = Vec::new();
    if done.removed {
        sections.push(Section::new(Tone::Good, "Shim removed"));
    }
    if let Some(file) = &done.foreign {
        sections.push(
            Section::new(Tone::Warn, "Left another pi command in place")
                .text(show(file))
                .detail("Pi AOT did not create this file."),
        );
    }
    match &done.path {
        PathRemoved::Nothing => {}
        PathRemoved::Changed(place) => {
            sections.push(Section::new(Tone::Good, "PATH entry removed").field("Changed", place))
        }
        PathRemoved::Manual { reason, step } => sections.push(
            Section::new(Tone::Warn, "Check your PATH")
                .text(reason)
                .text(step),
        ),
    }
    sections
}

pub(crate) fn uninstalled(done: &Uninstalled) -> Report {
    let mut report = Report::new("Pi AOT shim", "Nothing to remove.");
    report.sections = removed(done);
    if done.removed || matches!(done.path, PathRemoved::Changed(_)) {
        report.end = "Terminals that are already open may still look for the shim.".into();
    } else if !report.sections.is_empty() {
        report.end = "No Pi AOT shim is installed.".into();
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::view::Look;
    use crate::shim::PathAdded;

    fn install(new: bool, change: Added, other: Option<&str>) -> String {
        installed(&Installed {
            new,
            bin: "/state/bin".into(),
            path: PathAdded {
                change,
                shadowed_by: other.map(Into::into),
            },
        })
        .render(Look::PLAIN)
    }

    #[test]
    fn install_outcomes() {
        let first = install(true, Added::Changed("~/.bashrc".into()), None);
        assert!(first.contains("~/.bashrc") && first.contains("Open a new terminal"));
        let again = install(false, Added::Already, None);
        assert!(again.ends_with("Nothing changed.\n") && !again.contains("terminal"));
        let hidden = install(true, Added::Already, Some("/usr/bin/pi"));
        assert!(hidden.contains("/usr/bin/pi") && hidden.contains("will not use the shim"));
        let manual = Added::Manual {
            reason: "linked".into(),
            step: "export PATH=x".into(),
        };
        assert!(install(true, manual, None).contains("  export PATH=x\n"));
    }

    #[test]
    fn a_foreign_command_is_not_reported_as_success() {
        let report = uninstalled(&Uninstalled {
            removed: false,
            foreign: Some("/state/bin/pi".into()),
            path: PathRemoved::Nothing,
        });
        assert!(report.sections.iter().all(|s| s.tone == Tone::Warn));
        assert!(report
            .render(Look::PLAIN)
            .contains("Left another pi command in place"));
    }
}
