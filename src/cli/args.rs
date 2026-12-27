//! Manager arguments, help and usage errors. Pi's own arguments never come through here.
use super::view::Look;
use crate::model;
use clap::builder::{styling::AnsiColor, OsStringValueParser, StyledStr, Styles, TypedValueParser};
use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

/// Commands that belong to Pi, not to the manager.
const PI_COMMANDS: [&str; 5] = ["install", "remove", "update", "list", "config"];

/// Run Pi as a compiled native executable
#[derive(Parser)]
#[command(
    name = "pi-aot",
    version,
    styles = styles(),
    after_help = example("setup", "\n\nUse pi-aot help <command> for details.")
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Register this profile and build Pi
    #[command(after_help = example("setup --upstream ./pi-install", ""))]
    Setup {
        /// Pi installation to use instead of the one on PATH
        #[arg(long, value_name = "PATH", value_parser = path(), allow_hyphen_values = true, overrides_with = "upstream")]
        upstream: Option<PathBuf>,
        #[command(flatten)]
        profile: Profile,
    },
    /// Start Pi and pass it everything after --
    #[command(
        override_usage = "pi-aot run -- [Pi arguments]",
        after_help = example("run -- --help", "")
    )]
    Run,
    /// Show the active build and anything that needs attention
    #[command(after_help = example("status --verbose", ""))]
    Status {
        /// Include IDs, digests and full paths
        #[arg(short, long, overrides_with = "verbose")]
        verbose: bool,
        #[command(flatten)]
        profile: Profile,
    },
    /// Build and validate again
    #[command(after_help = example("rebuild", ""))]
    Rebuild(Profile),
    /// Go back to the previous build, or to official Pi
    #[command(after_help = example("rollback", ""))]
    Rollback(Profile),
    /// Download the latest Bun Canary and build with it
    #[command(after_help = example("update-bun", ""))]
    UpdateBun(Profile),
    /// Make the pi command start Pi AOT
    #[command(
        subcommand,
        arg_required_else_help = false,
        after_help = example("shim install", "")
    )]
    Shim(Shim),
    /// Remove this Pi AOT profile. Pi itself stays installed
    #[command(after_help = example("uninstall", ""))]
    Uninstall(Profile),
    /// The scheduled check: update Bun for every profile, without prompts
    #[command(after_help = example("daily", ""))]
    Daily,
}

#[derive(Subcommand)]
enum Shim {
    /// Add the pi shim and edit your PATH so new terminals use it
    #[command(after_help = example("shim install", ""))]
    Install(Profile),
    /// Remove the pi shim and the PATH entry Pi AOT added
    #[command(after_help = example("shim uninstall", ""))]
    Uninstall {
        // Accepted for compatibility: the shim is shared by all profiles.
        #[arg(long, hide = true, value_parser = path(), allow_hyphen_values = true, overrides_with = "agent_dir")]
        agent_dir: Option<PathBuf>,
    },
}

#[derive(Args)]
struct Profile {
    /// Pi agent directory of the profile
    #[arg(long, value_name = "DIR", value_parser = path(), allow_hyphen_values = true, overrides_with = "agent_dir")]
    agent_dir: Option<PathBuf>,
}

fn path() -> impl TypedValueParser<Value = PathBuf> {
    OsStringValueParser::new().try_map(|value| {
        if value.is_empty() || value.as_encoded_bytes().starts_with(b"-") {
            Err("not a path")
        } else {
            Ok(PathBuf::from(value))
        }
    })
}

fn styles() -> Styles {
    let heading = AnsiColor::Cyan.on_default().bold();
    Styles::styled()
        .header(heading)
        .usage(heading)
        .literal(AnsiColor::Green.on_default())
        .placeholder(AnsiColor::BrightBlack.on_default())
}

fn example(command: &str, rest: &str) -> StyledStr {
    let styles = styles();
    let (head, code) = (styles.get_header(), styles.get_literal());
    format!("{head}Example:{head:#} {code}pi-aot {command}{code:#}{rest}").into()
}

/// A manager command that is safe to start.
#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub command: model::Command,
    pub upstream: Option<PathBuf>,
    pub agent_dir: Option<PathBuf>,
    pub verbose: bool,
}

/// Parse a manager command, or show help, the version or a usage error and return its exit code.
pub fn parse(args: &[OsString]) -> Result<Request, ExitCode> {
    let look = Look::stdout();
    let err = match request(args, look.width) {
        Ok(request) => return Ok(request),
        Err(err) => err,
    };
    if matches!(
        err.kind(),
        ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
    ) {
        let text = err.render();
        let text = if look.color {
            text.ansi().to_string()
        } else {
            text.to_string()
        };
        // A closed pipe is not an error for help.
        let _ = io::stdout().lock().write_all(text.as_bytes());
        return Err(ExitCode::SUCCESS);
    }
    super::error(&explain(&err, args));
    Err(ExitCode::from(2))
}

fn request(args: &[OsString], width: usize) -> Result<Request, clap::Error> {
    let help = [OsString::from("--help")];
    let args = if args.is_empty() { &help } else { args };
    let mut command = Cli::command().term_width(width);
    command.build();
    let about = |help: clap::Command| help.about("Show help for a command");
    let mut command = command
        .mut_subcommand("help", about)
        .mut_subcommand("shim", |shim| shim.mut_subcommand("help", about));
    let matches =
        command.try_get_matches_from_mut([OsString::from("pi-aot")].iter().chain(args))?;
    let mut request = Request {
        command: model::Command::Status,
        upstream: None,
        agent_dir: None,
        verbose: false,
    };
    let (command, agent_dir) = match Cli::from_arg_matches(&matches)?.command {
        Cmd::Setup { upstream, profile } => {
            request.upstream = upstream;
            (model::Command::Setup, profile.agent_dir)
        }
        Cmd::Status { verbose, profile } => {
            request.verbose = verbose;
            (model::Command::Status, profile.agent_dir)
        }
        // main starts Pi itself for the only valid forms.
        Cmd::Run => return Err(clap::Error::new(ErrorKind::UnknownArgument)),
        Cmd::Rebuild(profile) => (model::Command::Rebuild, profile.agent_dir),
        Cmd::Rollback(profile) => (model::Command::Rollback, profile.agent_dir),
        Cmd::UpdateBun(profile) => (model::Command::UpdateBun, profile.agent_dir),
        Cmd::Shim(Shim::Install(profile)) => (model::Command::ShimInstall, profile.agent_dir),
        Cmd::Shim(Shim::Uninstall { agent_dir }) => (model::Command::ShimUninstall, agent_dir),
        Cmd::Uninstall(profile) => (model::Command::Uninstall, profile.agent_dir),
        Cmd::Daily => (model::Command::Daily, None),
    };
    Ok(Request {
        command,
        agent_dir,
        ..request
    })
}

/// Reword clap's error. Names are repeated to show the typo; values may be private and are not.
fn explain(err: &clap::Error, args: &[OsString]) -> String {
    // clap suggests nothing for `help <typo>`, but does for the same words without help.
    if args.len() > 1 && args[0] == "help" {
        if let Err(err) = request(&args[1..], 80) {
            if err.use_stderr() {
                return explain(&err, &args[1..]);
            }
        }
    }
    let mut topic = String::from("pi-aot");
    let mut command = &Cli::command();
    for arg in args {
        let Some(found) = command.find_subcommand(arg) else {
            break;
        };
        topic += &format!(" {}", found.get_name());
        command = found;
    }
    if topic == "pi-aot run" {
        return "Put -- before arguments for Pi: pi-aot run -- [Pi arguments]".into();
    }
    // clap puts its best match last.
    let text = |kind| match err.get(kind) {
        Some(ContextValue::String(text)) => text.as_str(),
        Some(ContextValue::Strings(texts)) => texts.last().map_or("", String::as_str),
        _ => "",
    };
    let arg = text(ContextKind::InvalidArg);
    let mut suggestion = text(ContextKind::SuggestedArg);
    let mut for_pi = false;
    let problem = match err.kind() {
        ErrorKind::InvalidSubcommand => {
            let name = text(ContextKind::InvalidSubcommand);
            suggestion = text(ContextKind::SuggestedSubcommand);
            // Never answer Pi's `install` with the manager's `uninstall`.
            if topic == "pi-aot" && suggestion == "uninstall" && !name.starts_with("un") {
                suggestion = "";
            }
            for_pi = topic == "pi-aot" && (suggestion.is_empty() || PI_COMMANDS.contains(&name));
            // Text with spaces or after -- is a prompt meant for Pi, not a mistyped name.
            if name.contains(char::is_whitespace) || args.iter().any(|a| a == "--") {
                "Unknown command.".into()
            } else if name.starts_with('-') {
                let name = name.split('=').next().unwrap_or_default();
                format!("Unknown option {name}.")
            } else {
                format!("Unknown command {name}.")
            }
        }
        ErrorKind::UnknownArgument if arg.starts_with('-') && !args.iter().any(|a| a == "--") => {
            for_pi = topic == "pi-aot";
            format!("Unknown option {arg}.")
        }
        ErrorKind::UnknownArgument => {
            for_pi = true;
            format!("Unexpected value after {topic}.")
        }
        ErrorKind::InvalidValue | ErrorKind::ValueValidation => {
            let option = arg.split(' ').next().unwrap_or_default();
            format!("{option} needs a path.")
        }
        ErrorKind::TooManyValues => format!("{arg} takes no value."),
        ErrorKind::MissingSubcommand => format!("{topic} needs a command."),
        _ => "These arguments are not valid.".into(),
    };
    let mut message = problem;
    if !suggestion.is_empty() {
        message += &format!(" Did you mean {suggestion}?");
    }
    if for_pi {
        message += " For Pi commands and options, use pi-aot run -- [Pi arguments].";
    }
    message + &format!(" See {topic} --help.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(items: &[&str]) -> Result<Request, clap::Error> {
        request(&items.iter().map(OsString::from).collect::<Vec<_>>(), 80)
    }

    #[test]
    fn options() {
        let setup = parsed(&["setup", "--agent-dir", "a", "--upstream=/x y"]).unwrap();
        assert_eq!(setup.command, model::Command::Setup);
        assert_eq!(setup.agent_dir, Some("a".into()));
        assert_eq!(setup.upstream, Some("/x y".into()));
        assert!(parsed(&["status", "-v"]).unwrap().verbose);
        assert!(!parsed(&["status"]).unwrap().verbose);
        for command in [
            "setup",
            "status",
            "rebuild",
            "rollback",
            "update-bun",
            "uninstall",
            "shim install",
            "shim uninstall",
        ] {
            let mut items: Vec<_> = command.split(' ').collect();
            items.extend(["--agent-dir", "first", "--agent-dir", "last"]);
            assert_eq!(parsed(&items).unwrap().agent_dir, Some("last".into()));
        }
    }

    #[test]
    fn rejected() {
        for items in [
            &["status", "--upstream", "path"][..],
            &["daily", "--agent-dir", "dir"],
            &["uninstall", "--agent-dir", "--unknown"],
            &["uninstall", "--agent-dir", ""],
            &["uninstall", "--agent-dir"],
            &["setup", "--upstream", "-"],
            &["setup", "--upstream="],
            &["setup", "--upstream=-x"],
            &["status", "--verbose=yes"],
            &["shim"],
            &["run"],
        ] {
            let err = parsed(items).unwrap_err();
            assert_eq!(err.exit_code(), 2, "{items:?}");
            let args: Vec<_> = items.iter().map(OsString::from).collect();
            let message = explain(&err, &args);
            if items[0] == "uninstall" {
                assert!(
                    message.starts_with("--agent-dir needs a path."),
                    "{message}"
                );
            }
            if items[0] == "setup" {
                assert!(message.starts_with("--upstream needs a path."), "{message}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn paths_keep_their_bytes() {
        use std::os::unix::ffi::OsStringExt;
        let dir = OsString::from_vec(b"caf\xe9".to_vec());
        let joined = OsString::from_vec(b"--upstream=caf\xe9".to_vec());
        let args = ["setup".into(), "--agent-dir".into(), dir.clone(), joined];
        let request = request(&args, 80).unwrap();
        assert_eq!(request.agent_dir, Some(dir.clone().into()));
        assert_eq!(request.upstream, Some(dir.into()));
    }

    fn topics(command: &clap::Command, prefix: &[OsString], out: &mut Vec<Vec<OsString>>) {
        out.push(prefix.to_vec());
        for sub in command.get_subcommands() {
            topics(sub, &[prefix, &[sub.get_name().into()]].concat(), out);
        }
    }

    #[test]
    fn every_help_page_fits_a_narrow_terminal() {
        let mut all = Vec::new();
        topics(&Cli::command(), &[], &mut all);
        assert_eq!(all.len(), 12);
        for topic in all {
            let flag = [topic.clone(), vec!["--help".into()]].concat();
            let word = [vec!["help".into()], topic.clone()].concat();
            let page = request(&flag, 45).unwrap_err().render();
            assert_eq!(
                page.to_string(),
                request(&word, 45).unwrap_err().render().to_string()
            );
            assert!(page.ansi().to_string().contains('\x1b'));
            let page = page.to_string();
            assert!(page.contains("Usage: pi-aot") && page.contains("Example: pi-aot"));
            assert!(!page.contains('\x1b'));
            for line in page.lines() {
                assert!(console::measure_text_width(line) <= 45, "{topic:?}: {line}");
            }
        }
    }
}
