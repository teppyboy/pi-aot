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
            .args([command, "--agent-dir", "secret-canary"])
            .env_clear()
            .env("PI_AOT_TRACE", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1));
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

/// Run with a synthetic home and check that a usage error did nothing.
fn usage_error(args: &[&str]) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_pi-aot"))
        .args(args)
        .env_clear()
        .env("HOME", tmp.path())
        .env("USERPROFILE", tmp.path())
        .env("PI_AOT_HOME", tmp.path().join("state"))
        .env("PI_AOT_TRACE", "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
    assert!(output.stdout.is_empty(), "{args:?}");
    assert!(stderr.starts_with("pi-aot: "), "{args:?}: {stderr}");
    assert!(!stderr.contains("Failed") && !stderr.contains("trace"));
    assert!(!stderr.contains('\x1b'), "{args:?}: {stderr}");
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    stderr
}

#[test]
fn stray_operands_do_nothing_and_stay_private() {
    for command in [
        "setup",
        "status",
        "rebuild",
        "rollback",
        "update-bun",
        "uninstall",
        "daily",
        "shim install",
        "shim uninstall",
        "rollback --",
        "--",
        "run",
    ] {
        let mut args: Vec<_> = command.split(' ').collect();
        args.push("secret-canary");
        let stderr = usage_error(&args);
        assert!(!stderr.contains("secret-canary"), "{stderr}");
        assert!(stderr.contains("pi-aot run -- "), "{stderr}");
    }
    assert!(!usage_error(&["rollback", "--", "--secret-canary"]).contains("canary"));
}

#[test]
fn typos_get_suggestions() {
    for (args, name, suggestion) in [
        (&["rebuid"][..], "rebuid", "Did you mean rebuild?"),
        (&["help", "rebuid"], "rebuid", "Did you mean rebuild?"),
        (&["shim", "instal"], "instal", "Did you mean install?"),
        (&["--helop"], "--helop", "Did you mean --help?"),
        (
            &["setup", "--upsteam", "secret"],
            "--upsteam",
            "Did you mean --upstream?",
        ),
        (
            &["bad\u{1b}\u{202e}"],
            r"bad\u{1b}\u{202e}",
            "pi-aot run -- ",
        ),
    ] {
        let stderr = usage_error(args);
        assert!(
            stderr.contains(name) && stderr.contains(suggestion),
            "{stderr}"
        );
        assert!(!stderr.contains("secret"), "{stderr}");
    }
}

#[test]
fn pi_arguments_point_to_run() {
    for args in [
        &["install", "secret"][..],
        &["update", "secret"],
        &["-p", "secret"],
        &["-psecret"],
        &["--model=secret"],
        &["a secret prompt"],
        &["run", "-p", "secret"],
        &["help", "status", "--agent-dir=secret"],
    ] {
        let stderr = usage_error(args);
        assert!(stderr.contains("pi-aot run -- "), "{stderr}");
        assert!(!stderr.contains("secret") && !stderr.contains("uninstall"));
    }
}

#[test]
fn version_is_one_line() {
    for flag in ["--version", "-V"] {
        let output = Command::new(env!("CARGO_BIN_EXE_pi-aot"))
            .arg(flag)
            .env_clear()
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            concat!("pi-aot ", env!("CARGO_PKG_VERSION"), "\n")
        );
    }
}

#[cfg(unix)]
#[test]
fn run_forwards_exact_bytes() {
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
    let tmp = tempfile::tempdir().unwrap();
    let pi = tmp.path().join("pi");
    std::fs::write(&pi, "#!/bin/sh\nprintf '%s\\n' \"$@\"\nexit 42\n").unwrap();
    std::fs::set_permissions(&pi, std::fs::Permissions::from_mode(0o755)).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_pi-aot"))
        .args(["run", "--", "--hlep", "--", ""])
        .arg(std::ffi::OsStr::from_bytes(b"caf\xe9"))
        .env_clear()
        .env("PATH", tmp.path())
        .env("HOME", tmp.path())
        .env("PI_AOT_HOME", tmp.path().join("state"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(42), "{output:?}");
    assert_eq!(output.stdout, b"--hlep\n--\n\ncaf\xe9\n");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert!(!tmp.path().join("state").exists());

    let output = Command::new(env!("CARGO_BIN_EXE_pi-aot"))
        .arg("run")
        .env_clear()
        .env("PATH", tmp.path())
        .env("HOME", tmp.path())
        .env("PI_AOT_HOME", tmp.path().join("state"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(42), "{output:?}");
}
