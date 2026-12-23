use std::ffi::OsString;
use std::path::PathBuf;

use crate::model::{Command, Decision, Env, Error, Mode, Outcome, Profile, Result, Route};
use crate::{forward, lock, manage, mutate, profile, reconcile, resolve, route, store};

pub fn dispatch(env: &Env, args: &[OsString]) -> Result<Outcome> {
    match route::classify(args) {
        Route::Manage(cmd) => dispatch_manage(env, args, cmd),
        Route::Launch => dispatch_launch(env, args),
        Route::Official(_) => dispatch_official(env, args),
    }
}

fn invocation_args(args: &[OsString]) -> &[OsString] {
    let run = args.first().and_then(|arg| arg.to_str()) == Some("run");
    let separator = args.get(1).and_then(|arg| arg.to_str()) == Some("--");
    if run && args.len() == 1 {
        &[]
    } else if run && separator {
        &args[2..]
    } else {
        args
    }
}

fn dispatch_manage(env: &Env, args: &[OsString], cmd: Command) -> Result<Outcome> {
    let explicit = manager_options(args, cmd)?;
    if cmd == Command::Daily {
        return manage::run_daily(reconcile::reconcile);
    }
    if cmd == Command::ShimUninstall {
        return manage::uninstall_shim();
    }
    let upstream = resolve::resolve(env, explicit.as_deref())?;
    let profile = profile::select(env, &upstream, args)?;
    manage::manage(cmd, &profile, reconcile::reconcile)
}

fn manager_options(args: &[OsString], cmd: Command) -> Result<Option<PathBuf>> {
    let shim = matches!(cmd, Command::ShimInstall | Command::ShimUninstall);
    let mut options = args.iter().skip(if shim { 2 } else { 1 });
    let mut explicit = None;
    while let Some(arg) = options.next() {
        let path =
            |value: &&OsString| !value.is_empty() && !value.as_encoded_bytes().starts_with(b"-");
        match arg.to_str() {
            Some("--agent-dir") if cmd != Command::Daily => {
                options
                    .next()
                    .filter(path)
                    .ok_or_else(|| Error::new("app", "--agent-dir requires a directory"))?;
            }
            Some("--upstream") if cmd == Command::Setup => {
                explicit =
                    Some(PathBuf::from(options.next().filter(path).ok_or_else(
                        || Error::new("app", "--upstream requires a path"),
                    )?));
            }
            Some(text) if cmd == Command::Setup && text.starts_with("--upstream=") => {
                let value = &text["--upstream=".len()..];
                if value.is_empty() {
                    return Err(Error::new("app", "--upstream requires a path"));
                }
                explicit = Some(PathBuf::from(value));
            }
            _ => {
                return Err(Error::new(
                    "app",
                    "unexpected manager argument; use pi-aot run -- for Pi commands",
                ))
            }
        }
    }
    Ok(explicit)
}

fn enrolled(env: &Env, profile: &Profile) -> bool {
    crate::registry::enrolled(&env.state_root, profile).unwrap_or_else(|err| {
        eprintln!("pi-aot: invalid registry; using official Pi: {err}");
        false
    })
}

fn dispatch_launch(env: &Env, args: &[OsString]) -> Result<Outcome> {
    let pi_args = invocation_args(args);
    let upstream = resolve::resolve(env, None)?;
    let profile = match profile::select(env, &upstream, pi_args) {
        Ok(profile) => profile,
        Err(err) => {
            eprintln!("pi-aot: profile selection failed; using official Pi: {err}");
            return forward::invoke(&upstream.executable, pi_args);
        }
    };
    if !enrolled(env, &profile) {
        return forward::invoke(&upstream.executable, pi_args);
    }
    let guard = match lock::acquire(&profile::install_state_root(&profile)) {
        Ok(guard) => guard,
        Err(err) => {
            eprintln!("pi-aot: cannot lock install state; using official Pi: {err}");
            return forward::invoke(&upstream.executable, pi_args);
        }
    };
    let generation = match reconcile::reconcile(&guard, &profile, Mode::Launch) {
        Ok(Decision::Active(generation)) => Some(*generation),
        Ok(_) => None,
        Err(err) => {
            eprintln!("pi-aot: reconciliation failed; using official Pi: {err}");
            None
        }
    };
    let Some(generation) = generation else {
        drop(guard);
        return forward::invoke(&upstream.executable, pi_args);
    };
    let lease = match store::lease(&generation) {
        Ok(lease) => lease,
        Err(err) => {
            drop(guard);
            eprintln!("pi-aot: cannot lease generation; using official Pi: {err}");
            return forward::invoke(&upstream.executable, pi_args);
        }
    };
    if let Some(path) = std::env::var_os("PI_AOT_BENCH_LAUNCH_FILE") {
        record_launch(&generation, &PathBuf::from(path))?;
    }
    drop(guard);
    let outcome = forward::invoke_reconciled(&generation.candidate.executable, pi_args);
    drop(lease);
    outcome
}

fn record_launch(generation: &crate::model::Generation, path: &std::path::Path) -> Result<()> {
    if !path.is_absolute() {
        return Err(Error::new("benchmark", "launch path must be absolute"));
    }
    let c = &generation.candidate;
    let bundled: Vec<_> = c
        .snapshot
        .entries
        .iter()
        .filter(|e| e.bundle.is_some())
        .cloned()
        .collect();
    if crate::keys::keys(&c.snapshot, &bundled) != c.keys {
        return Err(Error::new(
            "benchmark",
            "bundle selection does not match generation",
        ));
    }
    let embedded = bundled
        .iter()
        .map(|e| e.source.canonicalize())
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|e| Error::new("benchmark", e.to_string()))?;
    let key = c
        .executable
        .strip_prefix(&c.stage)
        .map_err(|e| Error::new("benchmark", e.to_string()))?;
    let artifact = generation
        .checksums
        .get(&crate::store::relative_key(key)?)
        .ok_or_else(|| Error::new("benchmark", "missing executable digest"))?;
    let file =
        std::fs::File::create_new(path).map_err(|e| Error::new("benchmark", e.to_string()))?;
    serde_json::to_writer(
        file,
        &serde_json::json!({"mode":"aot", "embedded":embedded, "artifact":artifact}),
    )
    .map_err(|e| Error::new("benchmark", e.to_string()))
}

fn dispatch_official(env: &Env, args: &[OsString]) -> Result<Outcome> {
    let pi_args = invocation_args(args);
    let upstream = resolve::resolve(env, None)?;
    let profile = match profile::select(env, &upstream, pi_args) {
        Ok(profile) => profile,
        Err(err) => {
            eprintln!("pi-aot: profile selection failed; using official Pi: {err}");
            return forward::invoke(&upstream.executable, pi_args);
        }
    };
    if !enrolled(env, &profile) {
        return forward::invoke(&upstream.executable, pi_args);
    }
    mutate::mutate(&profile, pi_args, reconcile::reconcile)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::model::{
        Candidate, Compiler, Outcome, Profile, Upstream, ValidationRecord, Verdict,
    };
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    fn write(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn executable(path: &Path, body: &str) {
        write(path, body.as_bytes());
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    const OFFICIAL: &str = "#!/bin/sh\n\
        DIR=$(cd \"$(dirname \"$0\")/..\" && pwd)\n\
        printf 'x\\n' >> \"$DIR/invocations\"\n\
        for arg in \"$@\"; do printf '%s\\n' \"$arg\"; done > \"$DIR/argv\"\n\
        exit 42\n";

    fn release(install: &Path, version: &str) {
        let node_modules = install.join("releases").join(version).join("node_modules");
        let pkg = node_modules.join("@earendil-works").join("pi-coding-agent");
        write(
            &pkg.join("package.json"),
            format!(
                "{{\"name\":\"@earendil-works/pi-coding-agent\",\"version\":\"{version}\",\"bin\":{{\"pi\":\"dist/bun/cli.js\"}}}}"
            )
            .as_bytes(),
        );
        executable(&pkg.join("dist/bun/cli.js"), "#!/bin/sh\nexit 0\n");
        executable(&node_modules.join(".bin/pi"), OFFICIAL);
    }

    fn managed(root: &Path) -> (Env, Upstream, Profile) {
        let home = root.join("home");
        let cwd = root.join("project");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&cwd).unwrap();
        let install = root.join("install");
        release(&install, "1.10.0");
        write(&install.join("current-version"), b"1.10.0\n");
        executable(&install.join("bin/pi"), OFFICIAL);
        let env = Env {
            argv0: OsString::from("pi"),
            cwd,
            path: std::env::join_paths([install.join("bin")]).unwrap(),
            home: Some(home),
            agent_override: None,
            state_root: root.join("state"),
        };
        let upstream = crate::resolve::resolve(&env, None).unwrap();
        let profile = crate::profile::select(&env, &upstream, &[]).unwrap();
        (env, upstream, profile)
    }

    fn lines(path: &Path) -> Vec<String> {
        fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn manager_operands() {
        for items in [
            &["uninstall", "npm:pkg"][..],
            &["rollback", "--", "extra"],
            &["setup", "--upstream=/explicit", "extra"],
            &["status", "--upstream", "path"],
            &["daily", "--agent-dir", "dir"],
            &["shim", "uninstall", "extra"],
            &["uninstall", "--agent-dir", "--unknown"],
        ] {
            let argv = args(items);
            let Route::Manage(cmd) = route::classify(&argv) else {
                panic!()
            };
            assert!(manager_options(&argv, cmd).is_err(), "{items:?}");
        }
    }

    #[test]
    fn dispatch_boundaries() {
        assert!(invocation_args(&args(&["run"])).is_empty());
        let tmp = tempfile::tempdir().unwrap();
        let (env, _, profile) = managed(tmp.path());
        write(
            &env.state_root.join("registry.json"),
            &serde_json::to_vec(&serde_json::json!([{"id":profile.id}])).unwrap(),
        );
        assert!(!enrolled(&env, &profile));
        assert_eq!(
            manager_options(
                &args(&["setup", "--agent-dir", "dir", "--upstream=/explicit"]),
                Command::Setup
            )
            .unwrap(),
            Some(PathBuf::from("/explicit"))
        );
    }

    #[test]
    fn unknown() {
        if std::env::var_os("PI_AOT_TEST_LAUNCH_CHILD").is_none() {
            let tmp = tempfile::tempdir().unwrap();
            let report = tmp.path().join("launch.json");
            assert!(std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "app::tests::unknown"])
                .env("PI_AOT_TEST_LAUNCH_CHILD", "1")
                .env("PI_AOT_BENCH_LAUNCH_FILE", &report)
                .env(
                    "PI_AOT_BENCH_RUNTIME_EXCLUSIONS_FILE",
                    tmp.path().join("core.json")
                )
                .status()
                .unwrap()
                .success());
            assert!(report.exists());
            launch_fixture(None);
        } else {
            launch_fixture(Some(PathBuf::from(
                std::env::var_os("PI_AOT_BENCH_LAUNCH_FILE").unwrap(),
            )));
        }
    }

    fn launch_fixture(report: Option<PathBuf>) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (env, upstream, _) = managed(root);

        let outcome = dispatch(&env, &args(&["run", "--", "--version"])).unwrap();
        assert_eq!(outcome, Outcome::Exit(42));
        assert_eq!(
            lines(&upstream.install_root.join("invocations")),
            vec!["x"],
            "unregistered profile invokes official once"
        );
        assert_eq!(
            lines(&upstream.install_root.join("argv")),
            vec!["--version"],
            "official receives the original Pi arguments"
        );
        assert!(
            !env.state_root.exists(),
            "unregistered launch writes no launcher state"
        );
        assert!(
            !env.home.as_ref().unwrap().join(".pi").exists(),
            "unregistered launch writes no profile files"
        );

        assert!(report.as_ref().is_none_or(|path| !path.exists()));
        let registered_root = tmp.path().join("registered");
        fs::create_dir_all(&registered_root).unwrap();
        let (registered_env, registered_upstream, profile) = managed(&registered_root);
        fs::create_dir_all(&registered_env.state_root).unwrap();
        write(
            &registered_env.state_root.join("registry.json"),
            serde_json::to_vec(&vec![serde_json::json!({
                "id": profile.id,
                "agentDir": profile.agent_dir,
                "upstream": profile.upstream,
            })])
            .unwrap()
            .as_slice(),
        );

        let compiler = Compiler {
            path: registered_root.join("tools/bun"),
            revision: "synthetic-rev".to_string(),
            digest: "synthetic-digest".to_string(),
        };
        let bun_log = registered_root.join("build-log");
        executable(
            &compiler.path,
            &format!(
                "#!/bin/sh\nprintf 'build\\n' >> '{}'\nexit 77\n",
                bun_log.display()
            ),
        );
        fs::create_dir_all(&profile.state_root).unwrap();
        write(
            &profile.state_root.join("compiler.json"),
            &serde_json::to_vec(&compiler).unwrap(),
        );

        let mut entries = vec![];
        if let Some(report) = &report {
            let source = profile.agent_dir.join("extension.ts");
            write(&source, b"export default () => {}");
            let source = source.canonicalize().unwrap();
            let exclusions = report.with_file_name("core.json");
            write(
                &exclusions,
                &serde_json::to_vec(&serde_json::json!({"variant":"core-aot", "entries":[source]}))
                    .unwrap(),
            );
            let entry = crate::model::Entry {
                id: "opaque".into(),
                origin: "global".into(),
                enabled: true,
                source,
                dependencies: vec![],
                assets: vec![],
                bundle: None,
                chunks: vec![],
            };
            entries.push(entry);
        }
        let snapshot =
            crate::observe::observe_graph(&profile, &entries, &[], &compiler, 0).unwrap();
        let keys = crate::keys::keys(&snapshot, &[]);
        let stage = profile.state_root.join("seed");
        fs::create_dir_all(&stage).unwrap();
        let generated_log = registered_root.join("generation-log");
        let generated = stage.join("pi");
        executable(
            &generated,
            &format!(
                "#!/bin/sh\n[ \"$PI_AOT_RECONCILED_EXECUTABLE\" = \"$0\" ] || exit 99\nfor arg in \"$@\"; do printf '%s\\n' \"$arg\"; done >> '{}'\nexit 0\n",
                generated_log.display()
            ),
        );
        let candidate = Candidate {
            profile: profile.clone(),
            stage: stage.clone(),
            executable: generated,
            snapshot: snapshot.clone(),
            keys: keys.clone(),
            validation: ValidationRecord {
                trusted_smoke: true,
                permit: None,
                verdict: Some(Verdict::Verified),
            },
        };
        {
            let guard =
                crate::lock::acquire(&crate::profile::install_state_root(&profile)).unwrap();
            crate::store::publish(&guard, &candidate, &snapshot).unwrap();
        }

        let adapter = std::env::current_exe()
            .unwrap()
            .parent()
            .unwrap()
            .join("adapter/main.js");
        if !adapter.exists() {
            fs::create_dir_all(adapter.parent().unwrap()).unwrap();
            fs::write(&adapter, b"// synthetic adapter\n").unwrap();
        }

        let outcome = dispatch(&registered_env, &args(&["run", "--", "--version"])).unwrap();
        assert_eq!(outcome, Outcome::Exit(0));
        assert_eq!(
            lines(&generated_log),
            vec!["--version"],
            "validated unchanged launch runs the published generation"
        );
        assert!(
            !bun_log.exists(),
            "validated unchanged launch spawns no build child"
        );
        assert!(
            lines(&registered_upstream.install_root.join("invocations")).is_empty(),
            "validated unchanged launch does not invoke official Pi"
        );
        assert!(!registered_root.join("dirty").exists());
        let Some(report) = report else {
            return;
        };
        let exclusions = report.with_file_name("core.json");
        use sha2::Digest;
        let artifact = format!(
            "{:x}",
            sha2::Sha256::digest(fs::read(stage.join("pi")).unwrap())
        );
        let bytes = fs::read(&report).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            serde_json::json!({"mode":"aot", "embedded":[], "artifact":artifact})
        );
        assert!(dispatch(&registered_env, &args(&["run", "--", "--version"])).is_err());
        assert_eq!(fs::read(&report).unwrap(), bytes);
        fs::rename(&report, report.with_extension("old")).unwrap();
        write(&exclusions, br#"{"variant":"core-aot","entries":[]}"#);
        assert_eq!(
            dispatch(&registered_env, &args(&["run", "--", "--version"])).unwrap(),
            Outcome::Exit(42)
        );
        assert!(!report.exists());
        let mut generation = store::current(&profile).unwrap().unwrap();
        let c = &mut generation.candidate;
        c.snapshot.entries[0].bundle = Some(stage.join("extension.js"));
        c.keys = crate::keys::keys(&c.snapshot, &c.snapshot.entries);
        record_launch(&generation, &report).unwrap();
        let observed: serde_json::Value =
            serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        assert_eq!(observed["embedded"], serde_json::json!([entries[0].source]));
    }
}
