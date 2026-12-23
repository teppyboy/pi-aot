use std::ffi::OsString;

pub fn show(args: &[OsString]) {
    let mut words = args.iter().map(|word| word.to_str());
    let topic = match words.next().flatten() {
        Some("help") => words.next().flatten(),
        other => other,
    };
    let (usage, description, example) = match topic {
        Some("setup") => (
            "setup [--upstream <path>]",
            "Register this profile and build Pi. Use --upstream to select a Pi installation.",
            "setup --upstream ./pi-install",
        ),
        Some("run") => (
            "run -- [Pi arguments]",
            "Start Pi and pass everything after -- to it.",
            "run -- --help",
        ),
        Some("status") => (
            "status",
            "Show the recorded build, selected compiler and recovery steps for this profile.",
            "status",
        ),
        Some("rebuild") => (
            "rebuild",
            "Build and validate again. Run interactively to answer any consent prompt.",
            "rebuild",
        ),
        Some("rollback") => (
            "rollback",
            "Restore the previous compatible build or fall back to official Pi.",
            "rollback",
        ),
        Some("update-bun") => (
            "update-bun",
            "Fetch Bun Canary and check the new compiler for this profile.",
            "update-bun",
        ),
        Some("daily") => (
            "daily",
            "Check Bun for all registered profiles without prompting. Success is silent.",
            "daily",
        ),
        Some("shim") => match words.next().flatten() {
            Some("install") => (
                "shim install",
                "Create the global pi shim and show which directory to add to PATH.",
                "shim install",
            ),
            Some("uninstall") => (
                "shim uninstall",
                "Remove the global Pi AOT shim without changing PATH.",
                "shim uninstall",
            ),
            _ => (
                "shim install | uninstall",
                "Manage the global pi shim. Your PATH stays unchanged.",
                "shim install",
            ),
        },
        Some("uninstall") => (
            "uninstall",
            "Remove this Pi AOT profile. The upstream Pi installation stays in place.",
            "uninstall",
        ),
        _ => {
            println!("Pi AOT {}\n\nUsage:\n  pi-aot setup [--upstream <path>]\n  pi-aot run -- [Pi arguments]\n  pi-aot status | rebuild | rollback | update-bun | daily\n  pi-aot shim install | uninstall\n  pi-aot uninstall\n\nUse pi-aot help <command> for details.\nExample: pi-aot help rebuild", env!("CARGO_PKG_VERSION"));
            return;
        }
    };
    println!("Usage: pi-aot {usage}\n\n{description}\n\nExample: pi-aot {example}");
}
