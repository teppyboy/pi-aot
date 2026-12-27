use std::ffi::{OsStr, OsString};
use std::io::IsTerminal;
use std::path::PathBuf;

use crate::lock::{self, SyncFn};
use crate::model::{Command, Env, Mode, Outcome, Profile, Result, Route};

pub fn mutate(p: &Profile, args: &[OsString], sync: SyncFn) -> Result<Outcome> {
    let reconcile = matches!(crate::route::classify_pi(args), Route::Official(Some(_)));
    if !reconcile {
        return crate::forward::invoke(&p.upstream.executable, args);
    }
    let guard = lock::acquire(&crate::profile::install_state_root(p))?;
    guard.mark()?;
    let outcome = crate::forward::invoke(&p.upstream.executable, args)?;
    if cancelled(outcome) {
        return Ok(outcome);
    }

    let updated = match re_resolve(p) {
        Ok(updated) => updated,
        Err(err) => {
            warn_acceleration(&err);
            return Ok(outcome);
        }
    };
    // Ask only someone who is watching. A hidden console could wait for an answer forever.
    let watched = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    let sync = || sync(&guard, &updated, Mode::Mutation);
    let synced = if watched {
        crate::cli::build(Command::Rebuild, sync)
    } else {
        sync()
    };
    match synced {
        Ok(_) => {
            if let Err(err) = guard.clear() {
                warn_acceleration(&err);
            }
        }
        Err(err) => warn_acceleration(&err),
    }
    Ok(outcome)
}

fn cancelled(outcome: Outcome) -> bool {
    match outcome {
        Outcome::Signal(_) => true,
        Outcome::Exit(129 | 130 | 131 | 143) => true,
        Outcome::Exit(_) => false,
    }
}

fn re_resolve(p: &Profile) -> Result<Profile> {
    let env = Env {
        argv0: OsString::from("pi"),
        cwd: p.agent_dir.clone(),
        path: OsString::new(),
        home: None,
        agent_override: Some(p.agent_dir.clone()),
        state_root: global_state_root(p),
    };
    let upstream = crate::resolve::resolve(&env, Some(&p.upstream.executable))?;
    let updated = crate::profile::select(&env, &upstream, &[])?;
    if updated.id != p.id || updated.state_root != p.state_root {
        return Err(crate::model::Error::new(
            "mutation",
            "installation or agent directory moved; run setup for the new profile",
        ));
    }
    Ok(updated)
}

fn global_state_root(p: &Profile) -> PathBuf {
    match p.state_root.parent() {
        Some(profiles) if profiles.file_name() == Some(OsStr::new("profiles")) => {
            profiles.parent().unwrap_or(profiles).to_path_buf()
        }
        _ => p.state_root.clone(),
    }
}

fn warn_acceleration(err: &crate::model::Error) {
    eprintln!("pi-aot: acceleration reconciliation failed: {err}");
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::lock::Guard;
    use crate::model::{Decision, Env, Error, Mode};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::sync::Mutex;

    #[derive(Debug, Clone)]
    struct SyncCall {
        id: String,
        version: String,
        agent_dir: std::path::PathBuf,
        executable: std::path::PathBuf,
        mode: Mode,
        dirty: bool,
        epoch: u64,
    }

    static CALLS: Mutex<Vec<SyncCall>> = Mutex::new(Vec::new());

    fn record_call(g: &Guard, p: &Profile, mode: Mode) -> Result<()> {
        let call = SyncCall {
            id: p.id.clone(),
            version: p.upstream.version.clone(),
            agent_dir: p.agent_dir.clone(),
            executable: p.upstream.executable.clone(),
            mode,
            dirty: g.dirty()?,
            epoch: g.epoch()?,
        };
        CALLS.lock().unwrap().push(call);
        Ok(())
    }

    fn record_sync(g: &Guard, p: &Profile, mode: Mode) -> Result<Decision> {
        record_call(g, p, mode)?;
        Ok(Decision::Official)
    }

    fn failing_sync(g: &Guard, p: &Profile, mode: Mode) -> Result<Decision> {
        record_call(g, p, mode)?;
        Err(Error::new("test-sync", "injected reconcile failure"))
    }

    fn calls_for(id: &str) -> Vec<SyncCall> {
        CALLS
            .lock()
            .unwrap()
            .iter()
            .filter(|call| call.id == id)
            .cloned()
            .collect()
    }

    fn args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    fn write_executable(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, body).unwrap();
        let mut perms = fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).unwrap();
    }

    fn write_release(install: &Path, version: &str) {
        let pkg = install
            .join("releases")
            .join(version)
            .join("node_modules")
            .join("@earendil-works")
            .join("pi-coding-agent");
        fs::create_dir_all(&pkg).unwrap();
        fs::write(
            pkg.join("package.json"),
            format!(
                "{{\"name\":\"@earendil-works/pi-coding-agent\",\"version\":\"{version}\",\"bin\":{{\"pi\":\"cli.js\"}}}}"
            ),
        )
        .unwrap();
        write_executable(&pkg.join("cli.js"), "#!/bin/sh\nexit 0\n");
    }

    fn setup(root: &Path, wrapper: &str, argv: &[OsString]) -> Profile {
        let home = root.join("home");
        let cwd = root.join("project");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        let install = root.join("install");
        write_release(&install, "1.0.0");
        write_release(&install, "2.0.0");
        fs::write(install.join("current-version"), "1.0.0\n").unwrap();
        write_executable(&install.join("bin").join("pi"), wrapper);
        let env = Env {
            argv0: OsString::from("pi"),
            cwd,
            path: OsString::new(),
            home: Some(home),
            agent_override: None,
            state_root: root.join("state"),
        };
        let upstream = crate::resolve::resolve(&env, Some(&install)).unwrap();
        crate::profile::select(&env, &upstream, argv).unwrap()
    }

    fn invocation_count(profile: &Profile) -> usize {
        fs::read_to_string(profile.upstream.install_root.join("invocations"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    fn recorded_args(profile: &Profile) -> Vec<OsString> {
        fs::read_to_string(profile.upstream.install_root.join("argv"))
            .unwrap()
            .lines()
            .map(OsString::from)
            .collect()
    }

    const PARTIAL_SCRIPT: &str = "#!/bin/sh\n\
        DIR=$(cd \"$(dirname \"$0\")/..\" && pwd)\n\
        printf 'x\\n' >> \"$DIR/invocations\"\n\
        for arg in \"$@\"; do printf '%s\\n' \"$arg\"; done > \"$DIR/argv\"\n\
        printf '2.0.0\\n' > \"$DIR/current-version\"\n\
        exit 9\n";

    const CANCEL_SCRIPT: &str = "#!/bin/sh\n\
        DIR=$(cd \"$(dirname \"$0\")/..\" && pwd)\n\
        printf 'x\\n' >> \"$DIR/invocations\"\n\
        printf '2.0.0\\n' > \"$DIR/current-version\"\n\
        kill -TERM $$\n\
        sleep 5\n\
        exit 0\n";

    const SUCCESS_UPDATE_SCRIPT: &str = "#!/bin/sh\n\
        DIR=$(cd \"$(dirname \"$0\")/..\" && pwd)\n\
        printf 'x\\n' >> \"$DIR/invocations\"\n\
        printf '2.0.0\\n' > \"$DIR/current-version\"\n\
        exit 0\n";

    const NOOP_SCRIPT: &str = "#!/bin/sh\n\
        DIR=$(cd \"$(dirname \"$0\")/..\" && pwd)\n\
        printf 'x\\n' >> \"$DIR/invocations\"\n\
        exit 0\n";

    const BROKEN_RELEASE_SCRIPT: &str = "#!/bin/sh\n\
        DIR=$(cd \"$(dirname \"$0\")/..\" && pwd)\n\
        printf 'x\\n' >> \"$DIR/invocations\"\n\
        printf '9.9.9\\n' > \"$DIR/current-version\"\n\
        exit 0\n";

    #[test]
    fn partial() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let custom = root.join("custom agent");
        fs::create_dir_all(&custom).unwrap();
        let custom_text = custom.to_str().unwrap();
        let argv = args(&["update", "--all", "--agent-dir", custom_text]);
        let profile = setup(root, PARTIAL_SCRIPT, &argv);
        assert_eq!(profile.agent_dir, fs::canonicalize(&custom).unwrap());

        let outcome = mutate(&profile, &argv, record_sync).unwrap();
        assert_eq!(outcome, Outcome::Exit(9));
        assert_eq!(invocation_count(&profile), 1, "official invoked once");
        assert_eq!(recorded_args(&profile), argv, "args passed untouched");

        let calls = calls_for(&profile.id);
        assert_eq!(calls.len(), 1, "one caller reconcile");
        assert_eq!(calls[0].version, "2.0.0", "re-resolved after mutation");
        assert_eq!(calls[0].mode, Mode::Mutation);
        assert_eq!(calls[0].agent_dir, profile.agent_dir);
        assert_eq!(calls[0].executable, profile.upstream.executable);
        assert!(calls[0].dirty, "reconcile sees durable dirty state");
        assert_eq!(calls[0].epoch, 1, "siblings invalidated by install epoch");

        let state = crate::profile::install_state_root(&profile);
        assert!(
            !state.join("dirty").exists(),
            "successful reconcile clears dirty"
        );
        assert_eq!(fs::read_to_string(state.join("epoch")).unwrap().trim(), "1");
    }

    #[test]
    fn cancellation_stays_dirty() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let argv = args(&["update", "--all"]);
        let profile = setup(root, CANCEL_SCRIPT, &argv);

        let outcome = mutate(&profile, &argv, record_sync).unwrap();
        assert!(
            matches!(
                outcome,
                Outcome::Signal(_) | Outcome::Exit(143) | Outcome::Exit(130)
            ),
            "cancelled child reports interruption: {outcome:?}"
        );
        assert_eq!(invocation_count(&profile), 1, "official invoked once");
        assert!(
            calls_for(&profile.id).is_empty(),
            "cancellation defers reconcile to next launch"
        );
        let state = crate::profile::install_state_root(&profile);
        assert!(state.join("dirty").exists(), "cancellation retains dirty");
        assert_eq!(fs::read_to_string(state.join("epoch")).unwrap().trim(), "1");
    }

    #[test]
    fn models_and_project_only_skip_reconcile() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let first = args(&["update", "--models"]);
        let profile = setup(root, NOOP_SCRIPT, &first);
        assert_eq!(
            mutate(&profile, &first, record_sync).unwrap(),
            Outcome::Exit(0)
        );
        let second = args(&["install", "--local", "npm:pkg"]);
        assert_eq!(
            mutate(&profile, &second, record_sync).unwrap(),
            Outcome::Exit(0)
        );
        assert_eq!(invocation_count(&profile), 2, "both forwarded once");
        assert!(
            calls_for(&profile.id).is_empty(),
            "no builds for models/project"
        );
        let state = crate::profile::install_state_root(&profile);
        assert!(!state.join("dirty").exists());
        assert!(!state.join("epoch").exists(), "no install epoch advance");
    }

    #[test]
    fn broken_upstream_never_syncs_stale_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let argv = args(&["update", "--all"]);
        let profile = setup(root, BROKEN_RELEASE_SCRIPT, &argv);

        let outcome = mutate(&profile, &argv, record_sync).unwrap();
        assert_eq!(outcome, Outcome::Exit(0), "official exit preserved");
        assert_eq!(invocation_count(&profile), 1, "official invoked once");
        let calls = calls_for(&profile.id);
        assert!(calls.is_empty(), "must not sync against stale upstream");
        let state = crate::profile::install_state_root(&profile);
        assert!(
            state.join("dirty").exists(),
            "unresolvable upstream retains dirty"
        );
        assert_eq!(fs::read_to_string(state.join("epoch")).unwrap().trim(), "1");
    }

    #[test]
    fn reconcile_error_preserves_exit_and_dirty() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let argv = args(&["update", "--all"]);
        let profile = setup(root, SUCCESS_UPDATE_SCRIPT, &argv);

        let outcome = mutate(&profile, &argv, failing_sync).unwrap();
        assert_eq!(outcome, Outcome::Exit(0), "official exit preserved");
        assert_eq!(invocation_count(&profile), 1, "no replay after error");
        let calls = calls_for(&profile.id);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].version, "2.0.0");
        let state = crate::profile::install_state_root(&profile);
        assert!(
            state.join("dirty").exists(),
            "failed reconcile retains dirty"
        );
        assert_eq!(fs::read_to_string(state.join("epoch")).unwrap().trim(), "1");
    }
}
