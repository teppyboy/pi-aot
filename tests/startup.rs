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
fn misspelled_help_reports_usage() {
    let output = Command::new(env!("CARGO_BIN_EXE_pi-aot"))
        .arg("--helop")
        .env_clear()
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("--help"));
}
