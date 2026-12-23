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
            let help = String::from_utf8_lossy(&output.stdout);
            let topic = command.split(" --").next().unwrap();
            assert!(help.contains(&format!("Usage: pi-aot {topic}")), "{help}");
            assert!(help.contains("Example:"));
            assert!(output.stderr.is_empty());
        }
    }
}

#[test]
fn help_run_explains_forwarding() {
    let output = Command::new(env!("CARGO_BIN_EXE_pi-aot"))
        .args(["help", "run"])
        .env_clear()
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("Example: pi-aot run -- --help"));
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
fn build_environment_failure_has_one_private_result() {
    for command in ["setup", "rebuild"] {
        let output = Command::new(env!("CARGO_BIN_EXE_pi-aot"))
            .args([command, "secret-canary"])
            .env_clear()
            .env("PI_AOT_TRACE", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert_eq!(
            stderr
                .lines()
                .filter(|line| line.starts_with("Failed"))
                .count(),
            1,
            "{stderr}"
        );
        assert!(!stderr.contains("secret-canary"));
        assert!(!stderr.contains('\x1b'));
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
