use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, DirBuilder, File};
use std::io::{self, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::model::{Action, Error, Keys, Profile, Result, Verdict};

const SCHEMA: u32 = 1;
const EXCLUSIONS_FILE: &str = "exclusions.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exclusion {
    pub entry_id: String,
    pub key: String,
    pub reason: String,
    pub manual: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredRecord {
    entry_id: String,
    reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    schema: u32,
    automatic: BTreeMap<String, StoredRecord>,
    manual: BTreeMap<String, String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            automatic: BTreeMap::new(),
            manual: BTreeMap::new(),
        }
    }
}

fn policy_err(op: &str, err: impl fmt::Display) -> Error {
    Error::new("policy", format!("{op}: {err}"))
}

fn state_err(cause: impl Into<String>) -> Error {
    Error::new("policy", cause)
}

#[cfg(unix)]
fn set_private_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|err| policy_err("set private directory permissions", err))
}

#[cfg(not(unix))]
fn set_private_dir(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn set_private_file(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|err| policy_err("set private file permissions", err))
}

#[cfg(not(unix))]
fn set_private_file(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> Result<()> {
    let file = File::open(dir).map_err(|err| policy_err("open state directory", err))?;
    file.sync_all()
        .map_err(|err| policy_err("sync state directory", err))
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> Result<()> {
    Ok(())
}

fn ensure_root(p: &Profile) -> Result<std::path::PathBuf> {
    if !p.state_root.is_absolute() {
        return Err(state_err("profile state root must be an absolute path"));
    }
    match fs::symlink_metadata(&p.state_root) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(state_err("profile state root must be a private directory"));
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
                .map_err(|err| policy_err("create profile state root", err))?;
        }
        Err(err) => return Err(policy_err("inspect profile state root", err)),
    }
    set_private_dir(&p.state_root)?;
    fs::canonicalize(&p.state_root).map_err(|err| policy_err("resolve profile state root", err))
}

fn read_state(p: &Profile) -> Result<State> {
    if !p.state_root.is_absolute() {
        return Err(state_err("profile state root must be an absolute path"));
    }
    match fs::symlink_metadata(&p.state_root) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(State::default()),
        Err(err) => return Err(policy_err("inspect profile state root", err)),
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(state_err("profile state root must be a private directory"));
            }
        }
    }
    let path = p.state_root.join(EXCLUSIONS_FILE);
    match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(State::default()),
        Err(err) => return Err(policy_err("inspect exclusions file", err)),
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(state_err("exclusions file must be a regular file"));
            }
        }
    }
    let bytes = fs::read(&path).map_err(|err| policy_err("read exclusions file", err))?;
    let state: State = serde_json::from_slice(&bytes)
        .map_err(|err| state_err(format!("invalid exclusions file: {err}")))?;
    if state.schema != SCHEMA {
        return Err(state_err("unsupported exclusions file schema"));
    }
    Ok(state)
}

fn write_state(p: &Profile, state: &State) -> Result<()> {
    let root = ensure_root(p)?;
    let bytes =
        serde_json::to_vec(state).map_err(|err| state_err(format!("encode exclusions: {err}")))?;
    let mut temp = tempfile::NamedTempFile::new_in(&root)
        .map_err(|err| policy_err("create temporary exclusions file", err))?;
    set_private_file(temp.path())?;
    temp.write_all(&bytes)
        .map_err(|err| policy_err("write exclusions file", err))?;
    temp.as_file()
        .sync_all()
        .map_err(|err| policy_err("sync exclusions file", err))?;
    temp.persist(root.join(EXCLUSIONS_FILE))
        .map_err(|err| policy_err("replace exclusions file", err))?;
    sync_dir(&root)
}

pub fn decide(v: &Verdict, retried: bool) -> Action {
    match v {
        Verdict::Verified => Action::Publish,
        Verdict::Attributed(ids) if !retried => {
            let unique: BTreeSet<&str> = ids.iter().map(String::as_str).collect();
            if unique.len() == 1 {
                let id = unique.into_iter().next().unwrap_or("");
                if !id.is_empty() {
                    return Action::RetryOnce(vec![id.to_string()]);
                }
            }
            Action::Official
        }
        _ => Action::Official,
    }
}

/// Active exclusions for the current graph. Automatic decisions apply only
/// while their recorded exclusion key still matches; manual runtime-only
/// entries apply by entry id.
pub fn read(p: &Profile, k: &Keys) -> Result<Vec<Exclusion>> {
    let state = read_state(p)?;
    let mut active: BTreeMap<String, Exclusion> = BTreeMap::new();
    for (entry_id, key) in &k.exclusions {
        if let Some(record) = state.automatic.get(key) {
            if record.entry_id == *entry_id {
                active.insert(
                    entry_id.clone(),
                    Exclusion {
                        entry_id: entry_id.clone(),
                        key: key.clone(),
                        reason: record.reason.clone(),
                        manual: false,
                    },
                );
            }
        }
    }
    for (entry_id, reason) in &state.manual {
        if let Some(key) = k.exclusions.get(entry_id) {
            active.insert(
                entry_id.clone(),
                Exclusion {
                    entry_id: entry_id.clone(),
                    key: key.clone(),
                    reason: reason.clone(),
                    manual: true,
                },
            );
        }
    }
    Ok(active.into_values().collect())
}

pub fn excluded(p: &Profile, k: &Keys) -> Result<Vec<String>> {
    Ok(read(p, k)?.into_iter().map(|item| item.entry_id).collect())
}

fn valid_reason(reason: &str) -> Result<()> {
    if reason.is_empty() {
        return Err(state_err("exclusion reason must not be empty"));
    }
    Ok(())
}

fn exclusion_key<'a>(k: &'a Keys, entry_id: &str) -> Result<&'a str> {
    if entry_id.is_empty() {
        return Err(state_err("entry id must not be empty"));
    }
    k.exclusions
        .get(entry_id)
        .map(String::as_str)
        .ok_or_else(|| state_err("entry is not present in the current keys"))
}

pub fn record_failure(p: &Profile, k: &Keys, entry_id: &str, reason: &str) -> Result<()> {
    let key = exclusion_key(k, entry_id)?.to_string();
    valid_reason(reason)?;
    let mut state = read_state(p)?;
    state.automatic.insert(
        key,
        StoredRecord {
            entry_id: entry_id.to_string(),
            reason: reason.to_string(),
        },
    );
    write_state(p, &state)
}

/// A live failure is recorded for the next launch but never retried in place.
pub fn mark_live_failure(p: &Profile, k: &Keys, entry_id: &str, reason: &str) -> Result<Action> {
    record_failure(p, k, entry_id, reason)?;
    Ok(Action::Official)
}

pub fn set_manual(p: &Profile, k: &Keys, entry_id: &str, reason: &str) -> Result<()> {
    exclusion_key(k, entry_id)?;
    valid_reason(reason)?;
    let mut state = read_state(p)?;
    state
        .manual
        .insert(entry_id.to_string(), reason.to_string());
    write_state(p, &state)
}

pub fn remove_manual(p: &Profile, entry_id: &str) -> Result<()> {
    if entry_id.is_empty() {
        return Err(state_err("entry id must not be empty"));
    }
    let mut state = read_state(p)?;
    if state.manual.remove(entry_id).is_some() {
        write_state(p, &state)?;
    }
    Ok(())
}

/// Explicit rebuild retries automatic runtime-only decisions; manual
/// exclusions in the profile runtime-only list stay in force.
pub fn clear_automatic(p: &Profile) -> Result<()> {
    let mut state = read_state(p)?;
    if !state.automatic.is_empty() {
        state.automatic.clear();
        write_state(p, &state)?;
    }
    Ok(())
}

pub fn clear(p: &Profile) -> Result<()> {
    if !p.state_root.is_absolute() {
        return Err(state_err("profile state root must be an absolute path"));
    }
    let path = p.state_root.join(EXCLUSIONS_FILE);
    match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(policy_err("inspect exclusions file", err)),
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(state_err("exclusions file must be a regular file"));
            }
            fs::remove_file(&path).map_err(|err| policy_err("remove exclusions file", err))?;
            match p.state_root.canonicalize() {
                Ok(root) => sync_dir(&root),
                Err(_) => Ok(()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Action, Upstream, Verdict};

    #[test]
    fn retry() {
        assert_eq!(decide(&Verdict::Verified, false), Action::Publish);
        assert_eq!(decide(&Verdict::Verified, true), Action::Publish);

        let culprit = Verdict::Attributed(vec!["bad".into()]);
        assert_eq!(
            decide(&culprit, false),
            Action::RetryOnce(vec!["bad".into()])
        );
        assert_eq!(decide(&culprit, true), Action::Official);

        assert_eq!(
            decide(&Verdict::Unverified("no attribution".into()), false),
            Action::Official
        );
        assert_eq!(
            decide(&Verdict::Unverified("no attribution".into()), true),
            Action::Official
        );
        assert_eq!(
            decide(&Verdict::Attributed(vec![]), false),
            Action::Official
        );
        assert_eq!(
            decide(&Verdict::Attributed(vec!["a".into(), "b".into()]), false),
            Action::Official
        );
    }

    fn sample(root: &Path) -> (Profile, Keys) {
        let profile = Profile {
            id: "profile-a".into(),
            agent_dir: root.join("agent"),
            upstream: Upstream {
                install_root: root.join("pi"),
                executable: root.join("pi/bin/pi"),
                package_root: None,
                version: "1.10.0".into(),
            },
            state_root: root.join("state"),
        };
        let keys = Keys {
            bundle_keys: BTreeMap::new(),
            exclusions: BTreeMap::from([
                ("a".to_string(), "key-a".to_string()),
                ("b".to_string(), "key-b".to_string()),
                ("c".to_string(), "key-c".to_string()),
            ]),
            native: "native".into(),
            probe: "probe".into(),
        };
        (profile, keys)
    }

    #[test]
    fn persist_and_reconsider() {
        let tmp = tempfile::tempdir().unwrap();
        let (p, k) = sample(tmp.path());

        record_failure(&p, &k, "b", "bundle failed").unwrap();
        let active = read(&p, &k).unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].entry_id, "b");
        assert_eq!(active[0].key, "key-b");
        assert_eq!(active[0].reason, "bundle failed");
        assert!(!active[0].manual);
        assert_eq!(excluded(&p, &k).unwrap(), vec!["b".to_string()]);

        let mut changed = k.clone();
        changed
            .exclusions
            .insert("b".to_string(), "key-b-changed".to_string());
        assert!(read(&p, &changed).unwrap().is_empty());

        clear_automatic(&p).unwrap();
        assert!(read(&p, &k).unwrap().is_empty());
        assert!(write_state(&p, &State::default()).is_ok());
        clear(&p).unwrap();
        assert!(!p.state_root.join(EXCLUSIONS_FILE).exists());
    }

    #[test]
    fn manual_live_and_rebuild() {
        let tmp = tempfile::tempdir().unwrap();
        let (p, k) = sample(tmp.path());

        set_manual(&p, &k, "a", "reflection").unwrap();
        let mut changed = k.clone();
        changed
            .exclusions
            .insert("a".to_string(), "key-a-changed".to_string());
        let active = read(&p, &changed).unwrap();
        assert_eq!(active.len(), 1);
        assert!(active[0].manual);
        assert_eq!(active[0].reason, "reflection");

        record_failure(&p, &k, "b", "bundle failed").unwrap();
        clear_automatic(&p).unwrap();
        assert_eq!(excluded(&p, &k).unwrap(), vec!["a".to_string()]);

        assert_eq!(
            mark_live_failure(&p, &k, "c", "live crash").unwrap(),
            Action::Official
        );
        assert_eq!(
            excluded(&p, &k).unwrap(),
            vec!["a".to_string(), "c".to_string()]
        );

        remove_manual(&p, "a").unwrap();
        assert_eq!(excluded(&p, &k).unwrap(), vec!["c".to_string()]);
        clear(&p).unwrap();
        assert!(read(&p, &k).unwrap().is_empty());
    }
}
