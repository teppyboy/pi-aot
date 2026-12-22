use std::process::Command;

#[test]
fn help_without_state_or_pi() {
    for args in [&[][..], &["--help"], &["-h"], &["help"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_pi-aot"))
            .args(args)
            .env_clear()
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("pi-aot setup"));
    }
}

#[test]
fn management_help_needs_no_environment() {
    for command in [
        "setup",
        "setup --upstream missing",
        "status",
        "rebuild",
        "rollback",
        "update-bun",
        "daily",
        "uninstall",
        "shim",
        "shim install",
        "shim uninstall",
    ] {
        for flag in ["-h", "--help"] {
            let output = Command::new(env!("CARGO_BIN_EXE_pi-aot"))
                .args(command.split_whitespace())
                .arg(flag)
                .env_clear()
                .output()
                .unwrap();
            assert!(output.status.success(), "{command} {flag}: {output:?}");
            assert!(String::from_utf8_lossy(&output.stdout).contains("Usage:"));
        }
    }
}

#[test]
fn shim_arguments_do_not_trigger_management_help() {
    for args in [
        &["--help"][..],
        &["setup", "--help"],
        &["shim", "install", "-h"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_pi-aot"))
            .args(["run", "--"])
            .args(args)
            .env_clear()
            .output()
            .unwrap();
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("state root"),
            "{output:?}"
        );
    }
}

#[test]
fn misspelled_help_reports_usage() {
    let output = Command::new(env!("CARGO_BIN_EXE_pi-aot"))
        .arg("--helop")
        .env_clear()
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--help"));
}
