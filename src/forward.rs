use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
#[cfg(unix)]
use std::process::ExitStatus;

use crate::model::{Error, Outcome, Result};

pub fn invoke(exe: &Path, args: &[OsString]) -> Result<Outcome> {
    run(exe, args, false)
}

pub fn invoke_reconciled(exe: &Path, args: &[OsString]) -> Result<Outcome> {
    run(exe, args, true)
}

fn run(exe: &Path, args: &[OsString], reconciled: bool) -> Result<Outcome> {
    #[cfg(unix)]
    let signals = unix::SignalForwarding::install()?;
    let mut command = Command::new(exe);
    const MARKER: &str = "PI_AOT_RECONCILED_EXECUTABLE";
    if reconciled {
        command.env(
            MARKER,
            exe.canonicalize()
                .map_err(|e| Error::new("forward", e.to_string()))?,
        );
    } else {
        command.env_remove(MARKER);
    }
    let mut child = command
        .args(args)
        .spawn()
        .map_err(|err| Error::new("forward", format!("spawn {}: {err}", exe.display())))?;
    #[cfg(unix)]
    unix::set_child(child.id());
    let status = child.wait();
    #[cfg(unix)]
    {
        unix::clear_child();
        drop(signals);
    }
    let status = status
        .map_err(|err| Error::new("forward", format!("wait for {}: {err}", exe.display())))?;
    #[cfg(unix)]
    return outcome_from_status(status)
        .ok_or_else(|| Error::new("forward", "child ended without an exit status"));
    #[cfg(not(unix))]
    status
        .code()
        .map(|code| Outcome::Exit(code as i32))
        .ok_or_else(|| Error::new("forward", "child ended without an exit status"))
}

#[cfg(unix)]
fn outcome_from_status(status: ExitStatus) -> Option<Outcome> {
    use std::os::unix::process::ExitStatusExt;
    match status.code() {
        Some(code) => Some(Outcome::Exit(code)),
        None => status.signal().map(Outcome::Signal),
    }
}

#[cfg(unix)]
mod unix {
    use std::sync::atomic::{AtomicI32, Ordering};

    use crate::model::{Error, Result};

    static CHILD_PID: AtomicI32 = AtomicI32::new(0);
    static PENDING: AtomicI32 = AtomicI32::new(0);

    const FORWARDED: [libc::c_int; 6] = [
        libc::SIGINT,
        libc::SIGTERM,
        libc::SIGHUP,
        libc::SIGQUIT,
        libc::SIGUSR1,
        libc::SIGUSR2,
    ];

    extern "C" fn forward_signal(signal: libc::c_int) {
        // Queue first so a signal racing spawn cannot fall between registration and drain.
        if let Some(index) = FORWARDED.iter().position(|&s| s == signal) {
            PENDING.fetch_or(1 << index, Ordering::SeqCst);
        }
        drain();
    }

    fn drain() {
        let pid = CHILD_PID.load(Ordering::SeqCst);
        if pid > 0 {
            let pending = PENDING.swap(0, Ordering::SeqCst);
            for (index, signal) in FORWARDED.into_iter().enumerate() {
                if pending & (1 << index) != 0 {
                    unsafe {
                        libc::kill(pid, signal);
                    }
                }
            }
        }
    }

    pub(super) fn set_child(pid: u32) {
        CHILD_PID.store(pid as i32, Ordering::SeqCst);
        drain();
    }

    pub(super) fn clear_child() {
        CHILD_PID.store(0, Ordering::SeqCst);
    }

    pub(super) struct SignalForwarding {
        previous: Vec<(libc::c_int, libc::sigaction)>,
    }

    impl SignalForwarding {
        pub(super) fn install() -> Result<Self> {
            PENDING.store(0, Ordering::SeqCst);
            let mut previous = Vec::with_capacity(FORWARDED.len());
            for &signal in &FORWARDED {
                let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
                action.sa_sigaction = forward_signal as *const () as libc::sighandler_t;
                let mut old: libc::sigaction = unsafe { std::mem::zeroed() };
                let rc = unsafe {
                    libc::sigemptyset(&mut action.sa_mask);
                    libc::sigaction(signal, &action, &mut old)
                };
                if rc != 0 {
                    let cause = std::io::Error::last_os_error();
                    for (prev_signal, prev_action) in previous.iter().rev() {
                        unsafe {
                            libc::sigaction(*prev_signal, prev_action, std::ptr::null_mut());
                        }
                    }
                    return Err(Error::new(
                        "forward",
                        format!("install signal handler: {cause}"),
                    ));
                }
                previous.push((signal, old));
            }
            Ok(Self { previous })
        }
    }

    impl Drop for SignalForwarding {
        fn drop(&mut self) {
            clear_child();
            for (signal, action) in self.previous.iter().rev() {
                unsafe {
                    libc::sigaction(*signal, action, std::ptr::null_mut());
                }
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::env;
    use std::fs::{self, File};
    use std::io::Write;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const ECHO42_SCRIPT: &str = "FORWARD_ECHO42_SCRIPT";
    const SIGNAL_SCRIPT: &str = "FORWARD_SIGNAL_SCRIPT";
    const SIGNAL_READY: &str = "FORWARD_SIGNAL_READY";

    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
        path
    }

    fn echo42_args() -> Vec<OsString> {
        vec![
            OsString::from("--approve"),
            OsString::from(""),
            OsString::from("--no-approve"),
            OsString::from("--yes"),
            OsString::from("some value"),
            OsString::from_vec(vec![b'a', 0xff, 0xfe, b'b']),
            OsString::from("--"),
        ]
    }

    fn has_subslice(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    fn between<'a>(haystack: &'a [u8], start: &[u8], end: &[u8]) -> &'a [u8] {
        let start_at = haystack
            .windows(start.len())
            .position(|window| window == start)
            .expect("start marker in child output");
        let rest = &haystack[start_at + start.len()..];
        let end_at = rest
            .windows(end.len())
            .position(|window| window == end)
            .expect("end marker in child output");
        &rest[..end_at]
    }

    fn read_helper_output(stdout: &Path, stderr: &Path) -> String {
        format!(
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&fs::read(stdout).unwrap_or_default()),
            String::from_utf8_lossy(&fs::read(stderr).unwrap_or_default())
        )
    }

    #[test]
    fn echo42() {
        if env::var_os("FORWARD_ECHO42_HELPER").is_some() {
            let script = PathBuf::from(env::var_os(ECHO42_SCRIPT).expect("helper script path"));
            let outcome = invoke(&script, &echo42_args()).expect("invoke echo42 helper");
            assert_eq!(outcome, Outcome::Exit(42));
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let script = write_script(
            dir.path(),
            "echo42.sh",
            "#!/bin/sh\n\
             printf 'FORWARD_STDOUT_BEGIN\\n'\n\
             cat\n\
             printf '\\nFORWARD_STDOUT_END\\n'\n\
             printf 'FORWARD_CWD_BEGIN\\n'\n\
             pwd -P\n\
             printf 'FORWARD_CWD_END\\n'\n\
             printf 'FORWARD_ARGV_BEGIN\\n'\n\
             printf '%s\\000' \"$@\"\n\
             printf 'FORWARD_ARGV_END\\n'\n\
             printf 'FORWARD_ENV_BEGIN:%s:FORWARD_ENV_END\\n' \"$FORWARD_ECHO42_ENV\"\n\
             exit 42\n",
        );
        let stdin_payload = b"line one\nline two\x00with nul\n";
        let exe = std::env::current_exe().unwrap();
        let mut helper = Command::new(exe)
            .args(["--exact", "forward::tests::echo42", "--nocapture"])
            .env("FORWARD_ECHO42_HELPER", "1")
            .env(ECHO42_SCRIPT, &script)
            .env("FORWARD_ECHO42_ENV", "inherited-value")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = helper.stdin.take().unwrap().write_all(stdin_payload);
        let output = helper.wait_with_output().unwrap();
        let stdout = &output.stdout;
        assert!(
            output.status.success(),
            "helper failed: {}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );

        let mut expected_stdout = b"FORWARD_STDOUT_BEGIN\n".to_vec();
        expected_stdout.extend_from_slice(stdin_payload);
        expected_stdout.extend_from_slice(b"\nFORWARD_STDOUT_END\n");
        assert!(
            has_subslice(stdout, &expected_stdout),
            "stdin/stdout mismatch: {}",
            String::from_utf8_lossy(stdout)
        );

        let cwd_slice = between(stdout, b"FORWARD_CWD_BEGIN\n", b"FORWARD_CWD_END\n");
        let cwd = cwd_slice.strip_suffix(b"\n").unwrap_or(cwd_slice);
        let expected_cwd = env::current_dir().unwrap();
        assert_eq!(cwd, expected_cwd.as_os_str().as_bytes(), "cwd mismatch");

        let argv_slice = between(stdout, b"FORWARD_ARGV_BEGIN\n", b"FORWARD_ARGV_END\n");
        assert!(argv_slice.ends_with(b"\0"), "argv is not NUL terminated");
        let actual: Vec<&[u8]> = argv_slice[..argv_slice.len() - 1]
            .split(|byte| *byte == 0)
            .collect();
        let args = echo42_args();
        let expected: Vec<&[u8]> = args.iter().map(|arg| arg.as_bytes()).collect();
        assert_eq!(actual, expected, "argv mismatch");

        assert!(
            has_subslice(stdout, b"FORWARD_ENV_BEGIN:inherited-value:FORWARD_ENV_END"),
            "environment not inherited: {}",
            String::from_utf8_lossy(stdout)
        );
    }

    #[test]
    fn signal_before_pid_registration() {
        let _handlers = unix::SignalForwarding::install().unwrap();
        let mut child = Command::new("sleep").arg("1").spawn().unwrap();
        unsafe {
            libc::raise(libc::SIGTERM);
        }
        unix::set_child(child.id());
        let result = child.wait().unwrap();
        unix::clear_child();
        assert_eq!(
            outcome_from_status(result),
            Some(Outcome::Signal(libc::SIGTERM))
        );
    }

    #[test]
    fn forwards_signals() {
        if env::var_os("FORWARD_SIGNAL_HELPER").is_some() {
            let script = PathBuf::from(env::var_os(SIGNAL_SCRIPT).expect("signal script path"));
            let ready = PathBuf::from(env::var_os(SIGNAL_READY).expect("ready path"));
            let outcome = invoke(&script, &[ready.into_os_string()]).expect("invoke signal helper");
            assert_eq!(outcome, Outcome::Signal(libc::SIGTERM));
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let script = write_script(
            dir.path(),
            "signal.sh",
            "#!/bin/sh\n: > \"$1\"\nexec sleep 10\n",
        );
        let ready = dir.path().join("ready");
        let helper_stdout = dir.path().join("helper.stdout");
        let helper_stderr = dir.path().join("helper.stderr");
        let stdout_file = File::create(&helper_stdout).unwrap();
        let stderr_file = File::create(&helper_stderr).unwrap();
        let exe = std::env::current_exe().unwrap();
        let mut helper = Command::new(exe)
            .args(["--exact", "forward::tests::forwards_signals", "--nocapture"])
            .env("FORWARD_SIGNAL_HELPER", "1")
            .env(SIGNAL_SCRIPT, &script)
            .env(SIGNAL_READY, &ready)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(stderr_file))
            .spawn()
            .unwrap();

        let ready_deadline = Instant::now() + Duration::from_secs(5);
        while !ready.exists() {
            if let Some(status) = helper.try_wait().unwrap() {
                panic!(
                    "helper exited before child readiness: {status}\n{}",
                    read_helper_output(&helper_stdout, &helper_stderr)
                );
            }
            if Instant::now() >= ready_deadline {
                let _ = helper.kill();
                let _ = helper.wait();
                panic!(
                    "timed out waiting for child readiness\n{}",
                    read_helper_output(&helper_stdout, &helper_stderr)
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }

        let rc = unsafe { libc::kill(helper.id() as libc::pid_t, libc::SIGTERM) };
        assert_eq!(rc, 0, "kill helper: {}", std::io::Error::last_os_error());

        let exit_deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = helper.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= exit_deadline {
                let _ = helper.kill();
                let _ = helper.wait();
                panic!(
                    "timed out waiting for forwarded signal\n{}",
                    read_helper_output(&helper_stdout, &helper_stderr)
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(
            status.success(),
            "signal helper failed: {status}\n{}",
            read_helper_output(&helper_stdout, &helper_stderr)
        );
    }
}
