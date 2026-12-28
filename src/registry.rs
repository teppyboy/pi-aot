use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::lock::acquire_registry;
use crate::model::{Env, Error, Profile, Result, Upstream};

const REGISTRY_FILE: &str = "registry.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StoredProfile {
    id: String,
    agent_dir: PathBuf,
    upstream: Upstream,
}

pub fn state_root() -> Result<PathBuf> {
    resolve_state_root(nonempty_env, cfg!(windows), Path::is_dir)
}

fn resolve_state_root(
    get: impl Fn(&str) -> Option<PathBuf>,
    windows: bool,
    exists: impl Fn(&Path) -> bool,
) -> Result<PathBuf> {
    if let Some(home) = get("PI_AOT_HOME") {
        return Ok(home);
    }
    if let Some(xdg) = get("XDG_DATA_HOME") {
        return Ok(xdg.join("pi-aot"));
    }
    let unix = get("HOME").map(|home| home.join(".local").join("share").join("pi-aot"));
    // Git Bash sets HOME and other Windows shells do not, yet all must find the same state.
    if let Some(root) = unix.as_ref().filter(|root| !windows || exists(root)) {
        return Ok(root.clone());
    }
    if windows {
        if let Some(local) = get("LOCALAPPDATA") {
            return Ok(local.join("pi-aot"));
        }
        if let Some(profile) = get("USERPROFILE") {
            return Ok(profile.join("AppData/Local/pi-aot"));
        }
    }
    if let Some(root) = unix {
        return Ok(root);
    }
    Err(Error::new(
        "registry",
        "cannot locate global state root; set PI_AOT_HOME or XDG_DATA_HOME",
    ))
}

fn nonempty_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

pub fn register(p: &Profile) -> Result<()> {
    let global = state_root()?;
    validate_profile(p)?;
    let expected = global.join("profiles").join(&p.id);
    if p.state_root != expected {
        return Err(Error::new(
            "registry",
            format!(
                "profile {} state root {} does not match {}",
                p.id,
                p.state_root.display(),
                expected.display()
            ),
        ));
    }
    let _guard = acquire_registry(&global)?;
    let mut records = load(&global)?;
    records.insert(p.id.clone(), StoredProfile::from_profile(p));
    store(&global, &records)
}

pub(crate) fn enrolled(global: &Path, profile: &Profile) -> Result<bool> {
    Ok(load(global)?.get(&profile.id).is_some_and(|entry| {
        entry.agent_dir == profile.agent_dir
            && entry.upstream.install_root == profile.upstream.install_root
    }))
}

pub fn profiles() -> Result<Vec<Profile>> {
    let global = state_root()?;
    let records = {
        let _guard = acquire_registry(&global)?;
        load(&global)?
    };
    let mut out = Vec::with_capacity(records.len());
    for record in records.into_values() {
        out.push(resolve_record(&global, record)?);
    }
    Ok(out)
}

// Stale siblings cannot be direct-shim targets, but must not block removal.
pub(crate) fn remaining_profiles(global: &Path, p: &Profile) -> Result<Vec<Profile>> {
    Ok(load(global)?
        .into_values()
        .filter(|record| record.id != p.id)
        .filter_map(|record| resolve_record(global, record).ok())
        .collect())
}

pub fn remove(p: &Profile) -> Result<bool> {
    remove_with(p, |_| Ok(()))
}

pub(crate) fn remove_with(p: &Profile, cleanup: impl FnOnce(bool) -> Result<()>) -> Result<bool> {
    let global = state_root()?;
    let _guard = acquire_registry(&global)?;
    let mut records = load(&global)?;
    if records.remove(&p.id).is_none() {
        return Ok(false);
    }
    crate::shim::detach(&global, p)?;
    // Keep the registration as the retry token until all cleanup succeeds.
    cleanup(records.is_empty())?;
    store(&global, &records)?;
    Ok(records.is_empty())
}

impl StoredProfile {
    fn from_profile(p: &Profile) -> Self {
        Self {
            id: p.id.clone(),
            agent_dir: p.agent_dir.clone(),
            upstream: p.upstream.clone(),
        }
    }
}

fn validate_profile(p: &Profile) -> Result<()> {
    if p.id.is_empty() {
        return Err(Error::new("registry", "profile id must not be empty"));
    }
    if !p.agent_dir.is_absolute() {
        return Err(Error::new(
            "registry",
            "profile agent dir must be an absolute path",
        ));
    }
    if !p.upstream.install_root.is_absolute() || !p.upstream.executable.is_absolute() {
        return Err(Error::new(
            "registry",
            "upstream install root and executable must be absolute paths",
        ));
    }
    Ok(())
}

fn resolve_record(global: &Path, record: StoredProfile) -> Result<Profile> {
    let agent_dir = match fs::canonicalize(&record.agent_dir) {
        Ok(path) if path.is_dir() => path,
        Ok(_) => {
            return Err(Error::new(
                "registry",
                format!(
                    "registered agent dir {} is not a directory",
                    record.agent_dir.display()
                ),
            ))
        }
        Err(err) => {
            return Err(Error::new(
                "registry",
                format!(
                    "registered agent dir {} is unavailable: {err}",
                    record.agent_dir.display()
                ),
            ))
        }
    };
    let env = Env {
        argv0: OsString::from("pi"),
        cwd: global.to_path_buf(),
        path: OsString::new(),
        home: None,
        agent_override: Some(agent_dir),
        state_root: global.to_path_buf(),
    };
    let upstream = match crate::resolve::resolve(&env, Some(&record.upstream.executable)) {
        Ok(up) => up,
        Err(first) => match crate::resolve::resolve(&env, Some(&record.upstream.install_root)) {
            Ok(up) => up,
            Err(_) => {
                return Err(Error::new(
                    "registry",
                    format!(
                        "registered upstream for profile {} is unavailable: {}",
                        record.id, first.cause
                    ),
                ))
            }
        },
    };
    let profile = crate::profile::select(&env, &upstream, &[])?;
    if profile.id != record.id {
        return Err(Error::new(
            "registry",
            "registered profile identity changed",
        ));
    }
    Ok(profile)
}

fn load(global: &Path) -> Result<BTreeMap<String, StoredProfile>> {
    let path = global.join(REGISTRY_FILE);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(err) => {
            return Err(Error::new(
                "registry",
                format!("cannot read registry {}: {err}", path.display()),
            ))
        }
    };
    let entries: Vec<StoredProfile> = serde_json::from_slice(&bytes).map_err(|err| {
        Error::new(
            "registry",
            format!("invalid registry {}: {err}", path.display()),
        )
    })?;
    let mut records = BTreeMap::new();
    for entry in entries {
        if entry.id.is_empty() {
            return Err(Error::new("registry", "registry entry has an empty id"));
        }
        if !entry.agent_dir.is_absolute()
            || !entry.upstream.install_root.is_absolute()
            || !entry.upstream.executable.is_absolute()
        {
            return Err(Error::new(
                "registry",
                format!("registry entry {} contains a relative path", entry.id),
            ));
        }
        if records.insert(entry.id.clone(), entry).is_some() {
            return Err(Error::new("registry", "duplicate registration"));
        }
    }
    Ok(records)
}

fn store(global: &Path, records: &BTreeMap<String, StoredProfile>) -> Result<()> {
    let list: Vec<&StoredProfile> = records.values().collect();
    let bytes = serde_json::to_vec_pretty(&list)
        .map_err(|err| Error::new("registry", format!("encode registry: {err}")))?;
    let mut file = tempfile::NamedTempFile::new_in(global)
        .map_err(|err| Error::new("registry", format!("create registry temp file: {err}")))?;
    file.write_all(&bytes)
        .map_err(|err| Error::new("registry", format!("write registry: {err}")))?;
    file.as_file()
        .sync_all()
        .map_err(|err| Error::new("registry", format!("sync registry: {err}")))?;
    file.persist(global.join(REGISTRY_FILE))
        .map_err(|err| Error::new("registry", format!("replace registry: {}", err.error)))?;
    sync_dir(global)
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> Result<()> {
    let file = File::open(dir)
        .map_err(|err| Error::new("registry", format!("open registry dir: {err}")))?;
    file.sync_all()
        .map_err(|err| Error::new("registry", format!("sync registry dir: {err}")))
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn windows_state_without_home() {
        let mut vars = std::collections::HashMap::new();
        for (name, value, expected) in [
            ("USERPROFILE", "profile", "profile/AppData/Local/pi-aot"),
            ("LOCALAPPDATA", "local", "local/pi-aot"),
            ("HOME", "home", "home/.local/share/pi-aot"),
            ("XDG_DATA_HOME", "xdg", "xdg/pi-aot"),
            ("PI_AOT_HOME", "custom", "custom"),
        ] {
            vars.insert(name, value);
            let get = |key: &str| vars.get(key).map(std::path::PathBuf::from);
            assert_eq!(
                super::resolve_state_root(get, true, |_| true).unwrap(),
                std::path::Path::new(expected)
            );
            if matches!(name, "USERPROFILE" | "LOCALAPPDATA") {
                assert!(super::resolve_state_root(get, false, |_| true).is_err());
            }
        }
    }

    #[test]
    fn home_moves_windows_state_only_where_it_already_is() {
        let get = |key: &str| match key {
            "HOME" => Some(PathBuf::from("home")),
            "LOCALAPPDATA" => Some("local".into()),
            _ => None,
        };
        let root = |windows, exists| super::resolve_state_root(get, windows, |_| exists).unwrap();
        assert_eq!(root(true, false), Path::new("local/pi-aot"));
        assert_eq!(root(true, true), Path::new("home/.local/share/pi-aot"));
        assert_eq!(root(false, false), Path::new("home/.local/share/pi-aot"));
        let only_home = |key: &str| get(key).filter(|_| key == "HOME");
        assert_eq!(
            super::resolve_state_root(only_home, true, |_| false).unwrap(),
            Path::new("home/.local/share/pi-aot")
        );
    }

    use super::{profiles, register, remove, state_root};
    use crate::model::{Env, Upstream};
    use crate::profile::select;
    use std::ffi::OsString;
    use std::fs;
    use std::path::{Path, PathBuf};
    fn isolated(name: &str) -> bool {
        if std::env::var_os("PI_AOT_REGISTRY_TEST").is_some() {
            return false;
        }
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("registry::tests::{name}")])
            .env("PI_AOT_REGISTRY_TEST", "1")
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

    fn env(root: &Path, home: &Path, global: &Path) -> Env {
        Env {
            argv0: OsString::from("pi"),
            cwd: root.to_path_buf(),
            path: OsString::new(),
            home: Some(home.to_path_buf()),
            agent_override: None,
            state_root: global.to_path_buf(),
        }
    }

    fn upstream(install: &Path, version: &str) -> Upstream {
        Upstream {
            install_root: install.to_path_buf(),
            executable: install.join("bin/pi"),
            package_root: Some(
                install
                    .join("releases")
                    .join(version)
                    .join("node_modules/@earendil-works/pi-coding-agent"),
            ),
            version: version.to_string(),
        }
    }

    #[test]
    fn remove_one() {
        if isolated("remove_one") {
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
        let alias = root.join("agent-a-alias");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&agent_a, &alias).unwrap();
        #[cfg(not(unix))]
        fs::copy(&agent_a, &alias).unwrap();

        std::env::set_var("PI_AOT_HOME", &global);
        std::env::remove_var("XDG_DATA_HOME");
        assert_eq!(state_root().unwrap(), global);

        let base_env = env(root, &home, &global);
        let up = upstream(&install, "1.10.0");
        let profile_a = select(
            &base_env,
            &up,
            &[
                OsString::from("--agent-dir"),
                agent_a.clone().into_os_string(),
            ],
        )
        .unwrap();
        let profile_alias = select(
            &base_env,
            &up,
            &[
                OsString::from("--agent-dir"),
                alias.clone().into_os_string(),
            ],
        )
        .unwrap();
        assert_eq!(profile_a.id, profile_alias.id);
        assert_eq!(profile_alias.agent_dir, profile_a.agent_dir);
        assert_eq!(
            profile_a.state_root,
            global.join("profiles").join(&profile_a.id)
        );

        register(&profile_a).unwrap();
        register(&profile_alias).unwrap();
        let registered = profiles().unwrap();
        assert_eq!(
            registered.len(),
            1,
            "duplicate alias registration deduplicated"
        );
        assert_eq!(registered[0], profile_a);

        let profile_b = select(
            &base_env,
            &up,
            &[
                OsString::from("--agent-dir"),
                agent_b.clone().into_os_string(),
            ],
        )
        .unwrap();
        register(&profile_b).unwrap();
        assert_eq!(profiles().unwrap().len(), 2);

        assert!(
            !remove(&profile_a).unwrap(),
            "removing one of two registrations is not final"
        );
        assert_eq!(profiles().unwrap().len(), 1);
        assert!(remove(&profile_b).unwrap(), "final removal returns true");
        assert!(profiles().unwrap().is_empty());
        assert!(!remove(&profile_b).unwrap(), "removing twice is not final");

        #[cfg(unix)]
        {
            fs::remove_file(&alias).unwrap();
        }
    }

    #[test]
    fn re_resolves_and_fails_on_vanished_root() {
        if isolated("re_resolves_and_fails_on_vanished_root") {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let home = root.join("home");
        let global = root.join("global");
        let install = root.join("install");
        fs::create_dir_all(home.join(".pi/agent")).unwrap();
        managed(&install, "1.10.0");
        std::env::set_var("PI_AOT_HOME", &global);
        let base_env = env(root, &home, &global);
        let up = upstream(&install, "1.10.0");
        let profile = select(&base_env, &up, &[]).unwrap();
        register(&profile).unwrap();

        release(&install, "1.11.0");
        write(&install.join("current-version"), b"1.11.0\n");
        let moved = profiles().unwrap();
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].upstream.version, "1.11.0");
        assert_eq!(
            moved[0].upstream.install_root,
            fs::canonicalize(&install).unwrap()
        );

        let registry = global.join("registry.json");
        let bytes = fs::read(&registry).unwrap();
        let mut records: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        records[0]["id"] = "../../other".into();
        fs::write(&registry, records.to_string()).unwrap();
        assert!(
            profiles().is_err(),
            "registry id must match profile identity"
        );
        fs::write(&registry, bytes).unwrap();
        fs::remove_dir_all(&install).unwrap();
        assert!(
            profiles().is_err(),
            "vanished upstream root fails safely instead of returning stale profile"
        );
    }
}
