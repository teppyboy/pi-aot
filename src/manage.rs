use std::fs::{self, DirBuilder, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::lock::{acquire, SyncFn};
use crate::model::{Command, Compiler, Decision, Error, Mode, Outcome, Profile, Result, Target};
use crate::profile::install_state_root;
use crate::{fetch, observe, policy, registry, rollback, scheduler, shim, store};

const COMPILER_FILE: &str = "compiler.json";
const PENDING_FILE: &str = "pending.json";
const COMPILERS_DIR: &str = "compilers";

pub fn manage(cmd: Command, p: &Profile, sync: SyncFn) -> Result<Outcome> {
    if matches!(cmd, Command::Setup | Command::Rebuild | Command::UpdateBun)
        && p.upstream.package_root.is_none()
    {
        return Err(manage_err(format!(
            "cannot locate the Pi package for {}; run pi-aot setup --upstream <managed install directory> or use official Pi directly",
            p.upstream.executable.display()
        )));
    }
    match cmd {
        Command::Setup => setup(p, sync),
        Command::Status => status(p),
        Command::Rebuild => rebuild(p, sync),
        Command::Rollback => rollback_command(p),
        Command::UpdateBun => update_bun(p, sync),
        Command::ShimInstall => {
            let root = registry::state_root()?;
            let _guard = acquire(&install_state_root(p))?;
            shim::set_shim(&root, true)?;
            if registry::enrolled(&root, p)? {
                if let Ok(Some(generation)) = store::current(p) {
                    shim::refresh_direct(p, &generation)?;
                } else {
                    shim::select_direct(&root, &[])?;
                }
            }
            Ok(Outcome::Exit(0))
        }
        Command::ShimUninstall => {
            let root = registry::state_root()?;
            shim::set_shim(&root, false)?;
            Ok(Outcome::Exit(0))
        }
        Command::Uninstall => uninstall(p),
        Command::Daily => run_daily(sync),
    }
}

fn manage_err(cause: impl Into<String>) -> Error {
    Error::new("manage", cause)
}

fn io_err(path: &Path, err: io::Error) -> Error {
    manage_err(format!("{}: {err}", path.display()))
}

fn current_target() -> Target {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    let abi = if cfg!(target_os = "linux") {
        "gnu"
    } else if cfg!(target_os = "windows") {
        "msvc"
    } else {
        "none"
    };
    Target {
        os: std::env::consts::OS.to_string(),
        arch: arch.to_string(),
        abi: abi.to_string(),
    }
}

fn ensure_state_root(p: &Profile) -> Result<PathBuf> {
    if !p.state_root.is_absolute() {
        return Err(manage_err("profile state root must be an absolute path"));
    }
    match fs::symlink_metadata(&p.state_root) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(manage_err("profile state root must be a private directory"));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let mut builder = DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder
                .create(&p.state_root)
                .map_err(|err| io_err(&p.state_root, err))?;
        }
        Err(err) => return Err(io_err(&p.state_root, err)),
    }
    Ok(p.state_root.clone())
}

#[cfg(unix)]
fn set_private_file(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|err| io_err(path, err))
}

#[cfg(not(unix))]
fn set_private_file(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> Result<()> {
    let file = File::open(dir).map_err(|err| io_err(dir, err))?;
    file.sync_all().map_err(|err| io_err(dir, err))
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> Result<()> {
    Ok(())
}

fn write_compiler(p: &Profile, compiler: &Compiler) -> Result<()> {
    let root = ensure_state_root(p)?;
    let bytes = serde_json::to_vec(compiler)
        .map_err(|err| manage_err(format!("encode compiler selection: {err}")))?;
    let mut temp = tempfile::NamedTempFile::new_in(&root)
        .map_err(|err| manage_err(format!("create compiler temp file: {err}")))?;
    set_private_file(temp.path())?;
    temp.write_all(&bytes)
        .map_err(|err| manage_err(format!("write compiler selection: {err}")))?;
    temp.as_file()
        .sync_all()
        .map_err(|err| manage_err(format!("sync compiler selection: {err}")))?;
    temp.persist(root.join(COMPILER_FILE))
        .map_err(|err| manage_err(format!("replace compiler selection: {err}")))?;
    sync_dir(&root)
}

fn compiler_usable(compiler: &Compiler) -> bool {
    if compiler.path.as_os_str().is_empty()
        || !compiler.path.is_absolute()
        || compiler.revision.is_empty()
        || compiler.digest.is_empty()
    {
        return false;
    }
    fs::symlink_metadata(&compiler.path)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_file())
}

fn select_compiler(p: &Profile, compiler: &Compiler) -> Result<()> {
    if rollback::held_compiler(p, compiler)? {
        return Err(manage_err(format!(
            "compiler {} is held against automatic selection; run `pi-aot rebuild`",
            compiler.revision
        )));
    }
    write_compiler(p, compiler)
}

fn ensure_compiler(p: &Profile, allow_fetch: bool) -> Result<Compiler> {
    if let Ok(existing) = observe::read_compiler(p) {
        if compiler_usable(&existing) {
            return Ok(existing);
        }
    }
    if let Some(current) = store::current(p)? {
        let validated = current.candidate.snapshot.compiler;
        if compiler_usable(&validated) {
            select_compiler(p, &validated)?;
            return Ok(validated);
        }
    }
    if !allow_fetch {
        return Err(manage_err(
            "no usable compiler is selected; run `pi-aot setup` or `pi-aot update-bun`",
        ));
    }
    let global = registry::state_root()?;
    // Only the CI setup subprocess gets this pipe, never a Pi or Bun child.
    let mut token = String::new();
    if std::env::var_os("PI_AOT_CI_TOKEN_STDIN").is_some() {
        use std::io::Read;
        std::io::stdin()
            .take(4096)
            .read_to_string(&mut token)
            .map_err(|_| manage_err("cannot read CI download credential"))?;
    }
    eprintln!("pi-aot: checking Bun Canary and downloading it if needed...");
    let fetched = fetch::fetch_authenticated(
        &current_target(),
        &global.join(COMPILERS_DIR),
        (!token.is_empty()).then_some(token.as_str()),
    )?;
    if !compiler_usable(&fetched) {
        return Err(manage_err("fetched compiler is unavailable"));
    }
    select_compiler(p, &fetched)?;
    Ok(fetched)
}

fn clear_pending(p: &Profile) -> Result<()> {
    let path = p.state_root.join(PENDING_FILE);
    match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_err(&path, err)),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(manage_err("pending record must be a regular file"))
        }
        Ok(_) => {
            fs::remove_file(&path).map_err(|err| io_err(&path, err))?;
            sync_dir(&p.state_root)
        }
    }
}

fn setup(p: &Profile, sync: SyncFn) -> Result<Outcome> {
    let guard = acquire(&install_state_root(p))?;
    registry::register(p)?;
    let global = registry::state_root()?;
    let compiler = ensure_compiler(p, true)?;
    if rollback::held_compiler(p, &compiler)? {
        return Err(manage_err(
            "selected compiler is held against automatic selection; run `pi-aot rebuild`",
        ));
    }
    if let Err(err) = scheduler::configure(&global, true) {
        eprintln!("pi-aot: {err}");
    }
    eprintln!(
        "pi-aot: checking Pi and building if needed with Bun {}...",
        compiler.revision
    );
    match sync(&guard, p, Mode::Setup)? {
        Decision::Pending => {
            eprintln!("pi-aot: validation pending; run `pi-aot rebuild` interactively");
        }
        Decision::Active(generation) => {
            shim::refresh_direct(p, &generation)?;
            clear_pending(p)?;
            eprintln!("pi-aot: setup complete. Run `pi-aot run --` to start Pi.");
        }
        Decision::Approved(_) => clear_pending(p)?,
        Decision::Official => eprintln!("pi-aot: no AOT build activated; using official Pi"),
    }
    Ok(Outcome::Exit(0))
}

fn rebuild(p: &Profile, sync: SyncFn) -> Result<Outcome> {
    let guard = acquire(&install_state_root(p))?;
    ensure_compiler(p, false)?;
    policy::clear_automatic(p)?;
    match sync(&guard, p, Mode::Rebuild)? {
        Decision::Pending => {
            eprintln!("pi-aot: validation pending; run `pi-aot rebuild` interactively");
        }
        Decision::Active(_) => {
            rollback::clear_hold(p)?;
            clear_pending(p)?;
        }
        Decision::Approved(_) => {}
        Decision::Official => {}
    }
    Ok(Outcome::Exit(0))
}

fn rollback_command(p: &Profile) -> Result<Outcome> {
    let guard = acquire(&install_state_root(p))?;
    let current = store::current(p)?;
    let previous = store::previous(p)?;
    if current.is_none() && previous.is_none() {
        println!("no retained generation is available for rollback");
        return Ok(Outcome::Exit(0));
    }
    let snapshot = observe::observe(p, current.as_ref().map(|g| &g.candidate.snapshot), false)?;
    match rollback::rollback(&guard, p, &snapshot)? {
        Decision::Active(generation) => {
            println!("rolled back to generation {}", generation.id);
        }
        Decision::Official => {
            println!("previous generation no longer matches current inputs; using official Pi");
        }
        Decision::Pending | Decision::Approved(_) => {
            println!("rollback requires validation");
        }
    }
    Ok(Outcome::Exit(0))
}

fn update_bun(p: &Profile, sync: SyncFn) -> Result<Outcome> {
    let cache = registry::state_root()?.join(COMPILERS_DIR);
    let fetched = fetch::fetch(&current_target(), &cache)?;
    sync_compiler(p, sync, Mode::UpdateBun, &fetched)?;
    Ok(Outcome::Exit(0))
}

fn sync_compiler(p: &Profile, sync: SyncFn, mode: Mode, fetched: &Compiler) -> Result<()> {
    let guard = acquire(&install_state_root(p))?;
    if !compiler_usable(fetched) {
        return Err(manage_err("fetched compiler is unavailable"));
    }
    let previous = store::current(p)?
        .map(|g| g.candidate.snapshot.compiler)
        .or_else(|| observe::read_compiler(p).ok());
    select_compiler(p, fetched)?;
    let result = sync(&guard, p, mode);
    if matches!(result, Ok(Decision::Active(_))) {
        return clear_pending(p);
    }
    if let Some(old) = previous.filter(compiler_usable) {
        select_compiler(p, &old)?;
    }
    if matches!(result?, Decision::Pending) {
        eprintln!("pi-aot: compiler validation pending; run pi-aot rebuild interactively");
    }
    Ok(())
}

pub(crate) fn run_daily(sync: SyncFn) -> Result<Outcome> {
    daily_with(sync, fetch::fetch)
}

fn daily_with(
    sync: SyncFn,
    fetch: impl FnOnce(&Target, &Path) -> Result<Compiler>,
) -> Result<Outcome> {
    let profiles = registry::profiles()?;
    if profiles.is_empty() {
        return Ok(Outcome::Exit(0));
    }
    let cache = registry::state_root()?.join(COMPILERS_DIR);
    let fetched = fetch(&current_target(), &cache)?;
    let mut failures = Vec::new();
    for profile in profiles {
        if let Err(err) = sync_compiler(&profile, sync, Mode::Daily, &fetched) {
            failures.push(format!("{}: {err}", profile.id));
        }
    }
    if failures.is_empty() {
        Ok(Outcome::Exit(0))
    } else {
        Err(manage_err(format!("daily failed: {}", failures.join("; "))))
    }
}

fn pending_state(p: &Profile) -> Result<&'static str> {
    let path = p.state_root.join(PENDING_FILE);
    match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok("none"),
        Err(err) => Err(io_err(&path, err)),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => Ok("invalid"),
        Ok(_) => Ok("present"),
    }
}

fn status(p: &Profile) -> Result<Outcome> {
    let target = current_target();
    let compiler = observe::read_compiler(p);
    let current = store::current(p)?;
    let pending = pending_state(p)?;
    let hold_generation = match &current {
        Some(generation) => rollback::held(p, &generation.candidate.keys.native)?,
        None => false,
    };
    let hold_compiler = match &compiler {
        Ok(compiler) => rollback::held_compiler(p, compiler)?,
        Err(_) => false,
    };
    let exclusions = match &current {
        Some(generation) => policy::read(p, &generation.candidate.keys)?,
        None => Vec::new(),
    };
    let upstream_ok = fs::metadata(&p.upstream.executable)
        .map(|meta| meta.is_file())
        .unwrap_or(false);

    let compiler_text = match &compiler {
        Ok(compiler) => format!(
            "{} (revision {}, digest {})",
            compiler.path.display(),
            compiler.revision,
            compiler.digest
        ),
        Err(err) => format!("unavailable ({})", err.cause),
    };
    let package_text = p
        .upstream
        .package_root
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "none".to_string());
    let exclusions_text = if exclusions.is_empty() {
        "none".to_string()
    } else {
        exclusions
            .iter()
            .map(|item| {
                format!(
                    "{}:{}:{}",
                    item.entry_id,
                    if item.manual { "manual" } else { "automatic" },
                    item.reason.escape_debug()
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut recovery = Vec::new();
    if !upstream_ok {
        recovery.push(format!(
            "upstream executable unavailable at {}; reinstall Pi or run `pi-aot setup --upstream <path>`",
            p.upstream.executable.display()
        ));
    }
    if compiler.is_err() {
        recovery
            .push("no selected compiler; run `pi-aot setup` or `pi-aot update-bun`".to_string());
    }
    if pending != "none" {
        recovery.push("validation pending; run `pi-aot rebuild` interactively".to_string());
    }
    if hold_generation || hold_compiler {
        recovery.push("rollback hold active; run `pi-aot rebuild`".to_string());
    }
    let recovery_text = if recovery.is_empty() {
        "none".to_string()
    } else {
        recovery.join("; ")
    };

    println!("profile: {} ({})", p.id, p.agent_dir.display());
    println!(
        "upstream: {} executable={} version={} package={}",
        p.upstream.install_root.display(),
        p.upstream.executable.display(),
        p.upstream.version,
        package_text
    );
    println!("target: {} {} {}", target.os, target.arch, target.abi);
    println!("compiler: {compiler_text}");
    println!("holds: generation={hold_generation} compiler={hold_compiler}");
    println!(
        "pending: {} ({})",
        pending,
        p.state_root.join(PENDING_FILE).display()
    );
    println!("exclusions: {exclusions_text}");
    println!("recovery: {recovery_text}");
    Ok(Outcome::Exit(0))
}

fn owned_profile_state(p: &Profile, global: &Path) -> Result<Option<PathBuf>> {
    let expected = global.join("profiles").join(&p.id);
    if p.state_root != expected {
        return Err(manage_err(
            "refusing to remove state outside the owned profile root",
        ));
    }
    match fs::symlink_metadata(&p.state_root) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(io_err(&p.state_root, err)),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            Err(manage_err("profile state root must be a private directory"))
        }
        Ok(_) => Ok(Some(p.state_root.clone())),
    }
}

fn uninstall(p: &Profile) -> Result<Outcome> {
    let _guard = acquire(&install_state_root(p))?;
    let mut remaining = registry::profiles()?;
    if !remaining.iter().any(|registered| registered.id == p.id) {
        return Err(manage_err("refusing to remove an unregistered profile"));
    }
    let global = registry::state_root()?;
    let state = owned_profile_state(p, &global)?;
    let _leases = state.as_deref().map(store::lock_for_removal).transpose()?;
    remaining.retain(|registered| registered.id != p.id);
    if !remaining.is_empty() {
        shim::select_direct(&global, &remaining)?;
    }
    let final_removal = registry::remove(p)?;
    if let Some(state) = state {
        fs::remove_dir_all(&state).map_err(|err| io_err(&state, err))?;
    }
    if final_removal {
        scheduler::configure(&global, false)?;
        shim::set_shim(&global, false)?;
    }
    println!("removed pi-aot profile {}", p.id);
    println!(
        "upstream Pi left untouched at {}; remove the pi-aot package with its installer",
        p.upstream.executable.display()
    );
    Ok(Outcome::Exit(0))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command as ProcessCommand;
    use std::sync::Mutex;

    use crate::lock::Guard;
    use crate::model::{
        Candidate, Compiler, Decision, Env, Error, Keys, Mode, Profile, Result, Snapshot, Target,
        ValidationRecord, Verdict,
    };
    use crate::profile::install_state_root;

    static SYNC_CALLS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static FAIL_PROFILE: Mutex<Option<String>> = Mutex::new(None);
    static PENDING_PROFILE: Mutex<Option<String>> = Mutex::new(None);

    fn recording_sync(_g: &Guard, p: &Profile, mode: Mode) -> Result<Decision> {
        SYNC_CALLS
            .lock()
            .unwrap()
            .push(format!("{}:{mode:?}", p.id));
        if FAIL_PROFILE.lock().unwrap().as_deref() == Some(p.id.as_str()) {
            return Err(Error::new("test-sync", "profile failed"));
        }
        if PENDING_PROFILE.lock().unwrap().as_deref() == Some(p.id.as_str()) {
            return Ok(Decision::Pending);
        }
        Ok(Decision::Official)
    }

    fn isolated(name: &str) -> bool {
        if std::env::var_os("PI_AOT_MANAGE_TEST").is_some() {
            return false;
        }
        let status = ProcessCommand::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("manage::tests::{name}")])
            .env("PI_AOT_MANAGE_TEST", "1")
            .status()
            .unwrap();
        assert!(status.success());
        true
    }

    fn write(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn release(root: &Path, version: &str) -> PathBuf {
        let node_modules = root.join("releases").join(version).join("node_modules");
        let pkg = node_modules.join("@earendil-works").join("pi-coding-agent");
        write(
            &pkg.join("package.json"),
            format!("{{\"name\":\"@earendil-works/pi-coding-agent\",\"version\":\"{version}\"}}")
                .as_bytes(),
        );
        write(&pkg.join("dist/bun/cli.js"), b"#!/usr/bin/env node\n");
        let bin = node_modules.join(".bin").join("pi");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("../@earendil-works/pi-coding-agent/dist/bun/cli.js", &bin)
            .unwrap();
        #[cfg(not(unix))]
        write(&bin, b"#!/bin/sh\n");
        pkg
    }

    fn managed(root: &Path, version: &str) -> PathBuf {
        let pkg = release(root, version);
        write(
            &root.join("current-version"),
            format!("{version}\n").as_bytes(),
        );
        write(&root.join("bin/pi"), b"#!/bin/sh\n# official launcher\n");
        pkg
    }

    fn compiler(root: &Path, name: &str) -> Compiler {
        let path = root.join("compilers").join(name).join("bun");
        write(&path, name.as_bytes());
        Compiler {
            path,
            revision: format!("rev-{name}"),
            digest: name.repeat(64),
        }
    }

    fn select_compiler(p: &Profile, compiler: &Compiler) {
        fs::create_dir_all(&p.state_root).unwrap();
        fs::write(
            p.state_root.join("compiler.json"),
            serde_json::to_vec(compiler).unwrap(),
        )
        .unwrap();
    }

    fn publish_current(p: &Profile, compiler: &Compiler) {
        let snapshot = Snapshot {
            profile: p.clone(),
            target: Target {
                os: "linux".to_string(),
                arch: "x64".to_string(),
                abi: "gnu".to_string(),
            },
            compiler: compiler.clone(),
            pi_digest: "pi".to_string(),
            adapter_version: "1".to_string(),
            config_digest: "cfg".to_string(),
            entries: Vec::new(),
            watched_paths: Vec::new(),
            install_epoch: 0,
        };
        let stage = p.state_root.join("stage");
        fs::create_dir_all(&stage).unwrap();
        let executable = stage.join("pi");
        write(&executable, b"validated-binary");
        let candidate = Candidate {
            profile: p.clone(),
            stage: stage.clone(),
            executable,
            snapshot: snapshot.clone(),
            keys: Keys {
                bundle_keys: BTreeMap::new(),
                exclusions: BTreeMap::new(),
                native: "native-c1".to_string(),
                probe: "probe-c1".to_string(),
            },
            validation: ValidationRecord {
                trusted_smoke: true,
                permit: None,
                verdict: Some(Verdict::Verified),
            },
        };
        let guard = crate::lock::acquire(&install_state_root(p)).unwrap();
        crate::store::publish(&guard, &candidate, &snapshot).unwrap();
    }

    #[test]
    fn pending() {
        if isolated("pending") {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let home = root.join("home");
        let global = root.join("global");
        let install = root.join("install");
        let agent_a = root.join("agent-a");
        let agent_b = root.join("agent-b");
        for dir in [&home, &home.join(".pi/agent"), &agent_a, &agent_b] {
            fs::create_dir_all(dir).unwrap();
        }
        managed(&install, "1.10.0");
        std::env::set_var("PI_AOT_HOME", &global);
        std::env::remove_var("XDG_DATA_HOME");

        let base_env = Env {
            argv0: OsString::from("pi"),
            cwd: root.to_path_buf(),
            path: OsString::new(),
            home: Some(home.clone()),
            agent_override: None,
            state_root: global.clone(),
        };
        let up = crate::resolve::resolve(&base_env, Some(&install.join("bin/pi"))).unwrap();
        let profile_a = crate::profile::select(
            &base_env,
            &up,
            &[
                OsString::from("--agent-dir"),
                agent_a.clone().into_os_string(),
            ],
        )
        .unwrap();
        let profile_b = crate::profile::select(
            &base_env,
            &up,
            &[
                OsString::from("--agent-dir"),
                agent_b.clone().into_os_string(),
            ],
        )
        .unwrap();
        crate::registry::register(&profile_a).unwrap();
        crate::registry::register(&profile_b).unwrap();

        let (failing, pending) = if profile_a.id < profile_b.id {
            (&profile_a, &profile_b)
        } else {
            (&profile_b, &profile_a)
        };

        let c1 = compiler(root, "c1");
        let c2 = compiler(root, "c2");
        select_compiler(failing, &c1);
        select_compiler(pending, &c1);
        publish_current(pending, &c1);

        *FAIL_PROFILE.lock().unwrap() = Some(failing.id.clone());
        *PENDING_PROFILE.lock().unwrap() = Some(pending.id.clone());
        SYNC_CALLS.lock().unwrap().clear();

        let mut checks = 0;
        let result = super::daily_with(recording_sync, |_, _| {
            checks += 1;
            Ok(c2.clone())
        });
        assert_eq!(checks, 1, "check Canary once even with existing compilers");
        assert_eq!(crate::observe::read_compiler(failing).unwrap(), c1);
        assert!(result.is_err(), "daily reports the failed profile");

        let calls = SYNC_CALLS.lock().unwrap().clone();
        assert_eq!(calls.len(), 2, "daily checked both profiles: {calls:?}");
        assert!(
            calls[0].starts_with(&failing.id) && calls[0].ends_with(":Daily"),
            "first profile ran daily before failing: {calls:?}"
        );
        assert!(
            calls[1].starts_with(&pending.id) && calls[1].ends_with(":Daily"),
            "daily continued to the next profile after failure: {calls:?}"
        );
        assert_eq!(
            crate::observe::read_compiler(pending).unwrap(),
            c1,
            "pending compiler selection keeps matching the validated current generation"
        );
    }
}
