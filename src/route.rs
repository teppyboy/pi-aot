use std::ffi::OsString;

use crate::model::{Command, OfficialScope, Route};

pub fn classify(argv: &[OsString]) -> Route {
    let Some(first) = argv.first().and_then(|arg| arg.to_str()) else {
        return Route::Official(None);
    };
    match first {
        "setup" => Route::Manage(Command::Setup),
        "status" => Route::Manage(Command::Status),
        "rebuild" => Route::Manage(Command::Rebuild),
        "rollback" => Route::Manage(Command::Rollback),
        "update-bun" => Route::Manage(Command::UpdateBun),
        "uninstall" => Route::Manage(Command::Uninstall),
        "daily" => Route::Manage(Command::Daily),
        "shim" => match argv.get(1).and_then(|arg| arg.to_str()) {
            Some("install") => Route::Manage(Command::ShimInstall),
            Some("uninstall") => Route::Manage(Command::ShimUninstall),
            _ => Route::Official(None),
        },
        "run" => match argv.get(1) {
            None => classify_pi(&[]),
            Some(separator) if separator.to_str() == Some("--") => classify_pi(&argv[2..]),
            Some(_) => Route::Official(None),
        },
        _ => Route::Official(None),
    }
}

pub fn classify_pi(argv: &[OsString]) -> Route {
    let Ok((_, argv)) = crate::profile::split_agent_dir(argv) else {
        return Route::Official(None);
    };
    let Some(first) = argv.first().and_then(|arg| arg.to_str()) else {
        return Route::Launch;
    };
    let rest = &argv[1..];
    match first {
        "install" | "remove" | "uninstall" => {
            if has_flag(rest, &["-h", "--help"]) || has_flag(rest, &["-l", "--local"]) {
                Route::Official(None)
            } else {
                Route::Official(Some(OfficialScope::Extensions))
            }
        }
        "list" => Route::Official(None),
        "update" => classify_update(rest),
        "help" | "-h" | "--help" => Route::Official(None),
        _ => Route::Launch,
    }
}

fn has_flag(args: &[OsString], names: &[&str]) -> bool {
    args.iter()
        .take_while(|arg| arg.to_str() != Some("--"))
        .filter_map(|arg| arg.to_str())
        .any(|arg| names.contains(&arg))
}

fn classify_update(args: &[OsString]) -> Route {
    if has_flag(args, &["-h", "--help"]) {
        return Route::Official(None);
    }

    let mut self_only = false;
    let mut extensions = false;
    let mut all = false;
    let mut models = false;
    let mut invalid = false;
    let mut end_of_options = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if end_of_options {
            mark_selector(arg, &mut self_only, &mut extensions);
            index += 1;
            continue;
        }
        let Some(text) = arg.to_str() else {
            extensions = true;
            index += 1;
            continue;
        };
        match text {
            "--" => end_of_options = true,
            "--self" => self_only = true,
            "--extensions" => extensions = true,
            "--models" => models = true,
            "--all" => all = true,
            "--force" | "--approve" | "--no-approve" | "-a" | "-na" => {}
            "--extension" => match args.get(index + 1) {
                Some(value) if !looks_like_option(value) => {
                    extensions = true;
                    index += 2;
                    continue;
                }
                _ => invalid = true,
            },
            _ if text.starts_with("--extension=") => {
                if text.len() == "--extension=".len() {
                    invalid = true;
                } else {
                    extensions = true;
                }
            }
            _ if text.starts_with('-') && text != "-" => invalid = true,
            _ => mark_selector_name(text, &mut self_only, &mut extensions),
        }
        index += 1;
    }

    if invalid || (all && (self_only || extensions)) || (models && (all || self_only || extensions))
    {
        return Route::Official(None);
    }
    if models {
        return Route::Official(None);
    }
    if all {
        return Route::Official(Some(OfficialScope::Both));
    }
    match (self_only, extensions) {
        (true, true) => Route::Official(Some(OfficialScope::Both)),
        (false, true) => Route::Official(Some(OfficialScope::Extensions)),
        _ => Route::Official(Some(OfficialScope::SelfOnly)),
    }
}

fn looks_like_option(arg: &OsString) -> bool {
    arg.to_str()
        .is_some_and(|text| text.starts_with('-') && text != "-")
}

fn mark_selector(arg: &OsString, self_only: &mut bool, extensions: &mut bool) {
    match arg.to_str() {
        Some(text) => mark_selector_name(text, self_only, extensions),
        None => *extensions = true,
    }
}

fn mark_selector_name(text: &str, self_only: &mut bool, extensions: &mut bool) {
    if text == "self" || text == "pi" {
        *self_only = true;
    } else {
        *extensions = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    fn classifies(items: &[&str]) -> Route {
        classify_pi(&args(items))
    }

    fn pi_aot(items: &[&str]) -> Route {
        classify(&args(items))
    }

    #[test]
    fn agent_dir_precedes_routing() {
        let original = args(&[
            "run",
            "--",
            "--agent-dir",
            "a",
            "update",
            "--agent-dir",
            "b",
            "--all",
        ]);
        assert_eq!(
            classify(&original),
            Route::Official(Some(OfficialScope::Both))
        );
        assert_eq!(
            classifies(&["--", "--agent-dir", "a", "install"]),
            Route::Launch
        );
        assert_eq!(
            classifies(&["--agent-dir", "a", "remove", "--local"]),
            Route::Official(None)
        );
        assert_eq!(
            classifies(&["update", "--agent-dir"]),
            Route::Official(None)
        );
    }

    #[test]
    fn routes() {
        assert_eq!(
            classifies(&["update", "--all"]),
            Route::Official(Some(OfficialScope::Both))
        );
        assert_eq!(
            classifies(&["update", "--all", "--all"]),
            Route::Official(Some(OfficialScope::Both))
        );
        assert_eq!(
            classifies(&["update", "--self", "--extensions"]),
            Route::Official(Some(OfficialScope::Both))
        );
        assert_eq!(
            classifies(&["update", "--extensions", "--self"]),
            Route::Official(Some(OfficialScope::Both))
        );
        assert_eq!(
            classifies(&["update", "--all", "--extensions"]),
            Route::Official(None)
        );
        assert_eq!(
            classifies(&["update", "--extensions", "--all"]),
            Route::Official(None)
        );
    }

    #[test]
    fn management_vs_run_and_shim() {
        assert_eq!(pi_aot(&["setup"]), Route::Manage(Command::Setup));
        assert_eq!(pi_aot(&["status"]), Route::Manage(Command::Status));
        assert_eq!(pi_aot(&["rebuild"]), Route::Manage(Command::Rebuild));
        assert_eq!(pi_aot(&["rollback"]), Route::Manage(Command::Rollback));
        assert_eq!(pi_aot(&["update-bun"]), Route::Manage(Command::UpdateBun));
        assert_eq!(pi_aot(&["uninstall"]), Route::Manage(Command::Uninstall));
        assert_eq!(pi_aot(&["daily"]), Route::Manage(Command::Daily));
        assert_eq!(
            pi_aot(&["shim", "install"]),
            Route::Manage(Command::ShimInstall)
        );
        assert_eq!(
            pi_aot(&["shim", "uninstall"]),
            Route::Manage(Command::ShimUninstall)
        );
        assert_eq!(pi_aot(&["shim"]), Route::Official(None));
        assert_eq!(pi_aot(&["shim", "bogus"]), Route::Official(None));

        assert_eq!(pi_aot(&["run", "--"]), Route::Launch);
        assert_eq!(pi_aot(&["run", "--", "--self"]), Route::Launch);
        assert_eq!(
            pi_aot(&["run", "--", "update", "--extensions"]),
            Route::Official(Some(OfficialScope::Extensions))
        );
        assert_eq!(
            pi_aot(&["run", "--", "install", "npm:pkg"]),
            Route::Official(Some(OfficialScope::Extensions))
        );
        assert_eq!(pi_aot(&["run", "--", "--help"]), Route::Official(None));
        assert_eq!(pi_aot(&["run", "update"]), Route::Official(None));

        assert_eq!(classifies(&["--self"]), Route::Launch);
        assert_eq!(
            classifies(&["update"]),
            Route::Official(Some(OfficialScope::SelfOnly))
        );
    }

    #[test]
    fn update_aliases() {
        let self_only = Route::Official(Some(OfficialScope::SelfOnly));
        let extensions = Route::Official(Some(OfficialScope::Extensions));
        let both = Route::Official(Some(OfficialScope::Both));

        assert_eq!(classifies(&["update"]), self_only);
        assert_eq!(classifies(&["update", "--self"]), self_only);
        assert_eq!(classifies(&["update", "self"]), self_only);
        assert_eq!(classifies(&["update", "pi"]), self_only);
        assert_eq!(classifies(&["update", "--force"]), self_only);
        assert_eq!(classifies(&["update", "--self", "--force"]), self_only);

        assert_eq!(classifies(&["update", "--extensions"]), extensions);
        assert_eq!(
            classifies(&["update", "--extension", "npm:pkg"]),
            extensions
        );
        assert_eq!(classifies(&["update", "--extension=npm:pkg"]), extensions);
        assert_eq!(classifies(&["update", "npm:pkg"]), extensions);
        assert_eq!(classifies(&["update", "./pkg"]), extensions);

        assert_eq!(
            classifies(&["update", "--self", "--extension", "npm:pkg"]),
            both
        );
        assert_eq!(classifies(&["update", "--self", "npm:pkg"]), both);
    }

    #[test]
    fn local_scope() {
        let none = Route::Official(None);
        let extensions = Route::Official(Some(OfficialScope::Extensions));

        assert_eq!(classifies(&["install", "-l", "npm:pkg"]), none);
        assert_eq!(classifies(&["install", "--local", "./pkg"]), none);
        assert_eq!(classifies(&["install", "./pkg", "-l", "--approve"]), none);
        assert_eq!(classifies(&["remove", "-l", "npm:pkg"]), none);
        assert_eq!(
            classifies(&["remove", "--local", "git:github.com/a/b@v1"]),
            none
        );
        assert_eq!(classifies(&["uninstall", "-l", "/abs/pkg"]), none);
        assert_eq!(classifies(&["uninstall", "--local", "npm:pkg"]), none);

        assert_eq!(classifies(&["install", "npm:pkg"]), extensions);
        assert_eq!(classifies(&["remove", "npm:pkg"]), extensions);
        assert_eq!(classifies(&["uninstall", "npm:pkg"]), extensions);
    }

    #[test]
    fn help() {
        let none = Route::Official(None);
        for command in [
            &["--help"][..],
            &["-h"][..],
            &["help"][..],
            &["update", "--help"][..],
            &["update", "-h"][..],
            &["update", "--all", "--help"][..],
            &["install", "--help"][..],
            &["remove", "-h"][..],
            &["uninstall", "--help"][..],
            &["list", "--help"][..],
        ] {
            assert_eq!(classifies(command), none, "{command:?}");
        }
    }

    #[test]
    fn models() {
        let none = Route::Official(None);
        assert_eq!(classifies(&["update", "--models"]), none);
        assert_eq!(classifies(&["update", "--models", "--approve"]), none);
        assert_eq!(classifies(&["update", "--models", "--force"]), none);
        assert_eq!(classifies(&["update", "--models", "--self"]), none);
        assert_eq!(classifies(&["update", "--models", "--extensions"]), none);
        assert_eq!(classifies(&["update", "--models", "--all"]), none);
        assert_eq!(classifies(&["update", "--models", "npm:pkg"]), none);
    }

    #[test]
    fn approval_flags() {
        let self_only = Route::Official(Some(OfficialScope::SelfOnly));
        let extensions = Route::Official(Some(OfficialScope::Extensions));
        let both = Route::Official(Some(OfficialScope::Both));
        let none = Route::Official(None);

        assert_eq!(classifies(&["update", "--self", "-a"]), self_only);
        assert_eq!(classifies(&["update", "--self", "--approve"]), self_only);
        assert_eq!(classifies(&["update", "--all", "--approve"]), both);
        assert_eq!(classifies(&["update", "--extensions", "-na"]), extensions);
        assert_eq!(
            classifies(&["update", "--extension", "npm:pkg", "--no-approve"]),
            extensions
        );
        assert_eq!(classifies(&["install", "npm:pkg", "--approve"]), extensions);
        assert_eq!(classifies(&["remove", "npm:pkg", "-a"]), extensions);
        assert_eq!(
            classifies(&["uninstall", "npm:pkg", "--no-approve"]),
            extensions
        );
        assert_eq!(classifies(&["list", "-a"]), none);
        assert_eq!(classifies(&["list", "--no-approve"]), none);

        assert_eq!(classifies(&["-a"]), Route::Launch);
        assert_eq!(classifies(&["--approve"]), Route::Launch);
        assert_eq!(classifies(&["-na"]), Route::Launch);
        assert_eq!(classifies(&["--no-approve"]), Route::Launch);
    }

    #[test]
    fn extension_sources() {
        let extensions = Route::Official(Some(OfficialScope::Extensions));
        let none = Route::Official(None);

        assert_eq!(classifies(&["-e", "./ext.ts"]), Route::Launch);
        assert_eq!(classifies(&["--extension", "npm:pkg"]), Route::Launch);
        assert_eq!(classifies(&["--extension=./ext.ts"]), Route::Launch);

        assert_eq!(
            classifies(&["update", "--extension", "npm:@scope/pkg@1.2.3"]),
            extensions
        );
        assert_eq!(
            classifies(&["update", "--extension", "git:github.com/user/repo@v1"]),
            extensions
        );
        assert_eq!(
            classifies(&["update", "--extension", "/tmp/local ext"]),
            extensions
        );
        assert_eq!(classifies(&["update", "--extension", "self"]), extensions);
        assert_eq!(classifies(&["update", "--extension"]), none);
        assert_eq!(classifies(&["update", "--extension", "--self"]), none);
    }

    #[test]
    fn package_verbs() {
        let extensions = Route::Official(Some(OfficialScope::Extensions));
        let none = Route::Official(None);

        assert_eq!(classifies(&["install", "npm:pkg"]), extensions);
        assert_eq!(
            classifies(&["install", "git:github.com/user/repo@v1"]),
            extensions
        );
        assert_eq!(
            classifies(&["install", "https://github.com/user/repo@v1"]),
            extensions
        );
        assert_eq!(
            classifies(&["install", "ssh://git@github.com/user/repo"]),
            extensions
        );
        assert_eq!(classifies(&["install", "./local-package"]), extensions);
        assert_eq!(classifies(&["list"]), none);
        assert_eq!(classifies(&["list", "-a"]), none);
    }

    #[test]
    fn unknown_syntax_forwarded() {
        assert_eq!(classifies(&[]), Route::Launch);
        assert_eq!(classifies(&["--future-flag"]), Route::Launch);
        assert_eq!(classifies(&["-p", "update"]), Route::Launch);
        assert_eq!(classifies(&["prompt text", "update"]), Route::Launch);
        assert_eq!(classifies(&["--", "update", "--all"]), Route::Launch);
        assert_eq!(classifies(&["config", "-l"]), Route::Launch);
        assert_eq!(
            classifies(&["update", "--future-flag"]),
            Route::Official(None)
        );
        assert_eq!(
            classifies(&["update", "-l", "npm:pkg"]),
            Route::Official(None)
        );
        assert_eq!(pi_aot(&["frobnicate"]), Route::Official(None));
        assert_eq!(pi_aot(&[]), Route::Official(None));
    }
}
