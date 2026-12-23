use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::lock::Guard;
use crate::model::{
    Compiler, Decision, Entry, Error, Generation, Profile, Result, Snapshot, Verdict,
};
use crate::store;

const SCHEMA: u32 = 1;
const RECORD_FILE: &str = "active.json";
const COMPILER_FILE: &str = "compiler.json";
const HOLD_FILE: &str = "rollback-hold.json";

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActiveRecord {
    schema: u32,
    current: Option<String>,
    previous: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HeldGeneration {
    id: String,
    native: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HeldCompiler {
    revision: String,
    digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HoldRecord {
    schema: u32,
    #[serde(default)]
    interrupted: bool,
    generations: Vec<HeldGeneration>,
    compilers: Vec<HeldCompiler>,
}

impl HoldRecord {
    fn empty() -> Self {
        Self {
            schema: SCHEMA,
            interrupted: false,
            generations: Vec::new(),
            compilers: Vec::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.generations.is_empty() && self.compilers.is_empty()
    }
}

fn rollback_err(op: &str, err: impl std::fmt::Display) -> Error {
    Error::new("rollback", format!("{op}: {err}"))
}

pub(crate) fn is_lower_hex_64(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[cfg(unix)]
fn set_private_file(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|err| rollback_err("set private file permissions", err))
}

#[cfg(not(unix))]
fn set_private_file(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> Result<()> {
    let file = File::open(dir).map_err(|err| rollback_err("open state directory", err))?;
    file.sync_all()
        .map_err(|err| rollback_err("sync state directory", err))
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> Result<()> {
    Ok(())
}

fn inspect_root(p: &Profile) -> Result<Option<PathBuf>> {
    if !p.state_root.is_absolute() {
        return Err(Error::new(
            "rollback",
            "profile state root must be an absolute path",
        ));
    }
    match fs::symlink_metadata(&p.state_root) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(rollback_err("inspect profile state root", err)),
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(Error::new(
                    "rollback",
                    "profile state root must be a private directory",
                ));
            }
            let root = fs::canonicalize(&p.state_root)
                .map_err(|err| rollback_err("resolve profile state root", err))?;
            Ok(Some(root))
        }
    }
}

fn atomic_write(root: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(root)
        .map_err(|err| rollback_err("create temporary state file", err))?;
    set_private_file(temp.path())?;
    temp.write_all(bytes)
        .map_err(|err| rollback_err("write state file", err))?;
    temp.as_file()
        .sync_all()
        .map_err(|err| rollback_err("sync state file", err))?;
    temp.persist(root.join(name))
        .map_err(|err| rollback_err("replace state file", err))?;
    sync_dir(root)
}

fn write_record(root: &Path, record: &ActiveRecord) -> Result<()> {
    let bytes = serde_json::to_vec(record)
        .map_err(|err| Error::new("rollback", format!("encode active record: {err}")))?;
    atomic_write(root, RECORD_FILE, &bytes)
}

fn read_hold(p: &Profile) -> Result<HoldRecord> {
    let Some(root) = inspect_root(p)? else {
        return Ok(HoldRecord::empty());
    };
    let path = root.join(HOLD_FILE);
    match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(HoldRecord::empty()),
        Err(err) => return Err(rollback_err("inspect rollback hold", err)),
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(Error::new(
                    "rollback",
                    "rollback hold must be a regular file",
                ));
            }
        }
    }
    let bytes = fs::read(&path).map_err(|err| rollback_err("read rollback hold", err))?;
    let hold: HoldRecord = serde_json::from_slice(&bytes)
        .map_err(|err| Error::new("rollback", format!("invalid rollback hold: {err}")))?;
    if hold.schema != SCHEMA {
        return Err(Error::new("rollback", "unsupported rollback hold schema"));
    }
    Ok(hold)
}

fn write_hold(root: &Path, hold: &HoldRecord) -> Result<()> {
    let bytes = serde_json::to_vec(hold)
        .map_err(|err| Error::new("rollback", format!("encode rollback hold: {err}")))?;
    atomic_write(root, HOLD_FILE, &bytes)
}

fn add_held_generation(hold: &mut HoldRecord, id: &str, native: &str) {
    if !hold
        .generations
        .iter()
        .any(|generation| generation.id == id || generation.native == native)
    {
        hold.generations.push(HeldGeneration {
            id: id.to_string(),
            native: native.to_string(),
        });
    }
}

fn add_held_compiler(hold: &mut HoldRecord, compiler: &Compiler) {
    if !hold
        .compilers
        .iter()
        .any(|held| held.revision == compiler.revision && held.digest == compiler.digest)
    {
        hold.compilers.push(HeldCompiler {
            revision: compiler.revision.clone(),
            digest: compiler.digest.clone(),
        });
    }
}

fn generation_held(hold: &HoldRecord, generation: &Generation) -> bool {
    hold.generations
        .iter()
        .any(|held| held.id == generation.id || held.native == generation.candidate.keys.native)
}

fn compiler_held(hold: &HoldRecord, compiler: &Compiler) -> bool {
    hold.compilers
        .iter()
        .any(|held| held.revision == compiler.revision && held.digest == compiler.digest)
}

fn hash_file(path: &Path) -> Result<String> {
    let mut file = File::open(path).map_err(|err| rollback_err("open compiler", err))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|err| rollback_err("read compiler", err))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

pub(crate) fn validate_compiler(compiler: &Compiler) -> Result<()> {
    if compiler.path.as_os_str().is_empty()
        || compiler.revision.is_empty()
        || !is_lower_hex_64(&compiler.digest)
    {
        return Err(Error::new(
            "rollback",
            "previous generation compiler identity is incomplete",
        ));
    }
    let metadata = fs::symlink_metadata(&compiler.path)
        .map_err(|err| rollback_err("inspect previous compiler", err))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(Error::new(
            "rollback",
            "previous compiler must be a regular file",
        ));
    }
    if hash_file(&compiler.path)? != compiler.digest {
        return Err(Error::new("rollback", "previous compiler digest mismatch"));
    }
    Ok(())
}

fn same_graph_entries(left: &[Entry], right: &[Entry]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right).all(|(a, b)| {
            a.id == b.id
                && a.origin == b.origin
                && a.source == b.source
                && a.enabled == b.enabled
                && a.dependencies == b.dependencies
                && a.assets == b.assets
        })
}

fn validate_previous(
    previous: &Generation,
    p: &Profile,
    s: &Snapshot,
    hold: &HoldRecord,
) -> Result<()> {
    if generation_held(hold, previous) {
        return Err(Error::new(
            "rollback",
            "previous generation is held against reactivation",
        ));
    }
    let candidate = &previous.candidate;
    if candidate.profile != *p || candidate.snapshot.profile != *p {
        return Err(Error::new(
            "rollback",
            "previous generation profile does not match the profile",
        ));
    }
    if !candidate.validation.trusted_smoke
        || candidate.validation.verdict != Some(Verdict::Verified)
    {
        return Err(Error::new(
            "rollback",
            "previous generation validation is incomplete",
        ));
    }
    let snapshot = &candidate.snapshot;
    if snapshot.profile.upstream != p.upstream
        || snapshot.pi_digest != s.pi_digest
        || snapshot.target != s.target
        || snapshot.adapter_version != s.adapter_version
    {
        return Err(Error::new(
            "rollback",
            "previous generation does not match current upstream inputs",
        ));
    }
    if !same_graph_entries(&snapshot.entries, &s.entries)
        || snapshot.config_digest != s.config_digest
        || snapshot.watched_paths != s.watched_paths
        || snapshot.install_epoch != s.install_epoch
    {
        return Err(Error::new(
            "rollback",
            "previous generation does not match current extension graph",
        ));
    }
    if snapshot.entries.iter().any(|e| e.enabled) {
        let permit = candidate
            .validation
            .permit
            .as_ref()
            .ok_or_else(|| Error::new("rollback", "missing prior approval"))?;
        crate::consent::recheck(p, &candidate.keys, permit)?;
    }
    validate_compiler(&snapshot.compiler)?;
    if compiler_held(hold, &snapshot.compiler) {
        return Err(Error::new(
            "rollback",
            "previous generation compiler is held against auto-selection",
        ));
    }
    Ok(())
}

fn select_compiler(root: &Path, compiler: &Compiler) -> Result<()> {
    let bytes = serde_json::to_vec(compiler)
        .map_err(|err| Error::new("rollback", format!("encode compiler selection: {err}")))?;
    atomic_write(root, COMPILER_FILE, &bytes)
}

/// Roll back to the retained previous generation when it still matches current inputs.
pub fn rollback(g: &Guard, p: &Profile, s: &Snapshot) -> Result<Decision> {
    let _guard = g;
    if s.profile != *p {
        return Err(Error::new(
            "rollback",
            "snapshot profile does not match the profile",
        ));
    }
    let root = inspect_root(p)?;
    let current = store::current(p)?;
    let previous = store::previous(p)?;
    let mut hold = read_hold(p)?;

    if hold.interrupted {
        return Ok(Decision::Official);
    }
    if current.is_none() && previous.is_none() {
        if let Some(root) = &root {
            if fs::symlink_metadata(root.join(RECORD_FILE)).is_ok() {
                write_record(
                    root,
                    &ActiveRecord {
                        schema: SCHEMA,
                        current: None,
                        previous: None,
                    },
                )?;
            }
        }
        return Ok(Decision::Official);
    }

    let had_previous = previous.is_some();
    let valid_previous =
        previous.filter(|candidate| validate_previous(candidate, p, s, &hold).is_ok());

    match valid_previous {
        Some(previous) => {
            let selected = previous.candidate.snapshot.compiler.clone();
            if let Some(current) = &current {
                add_held_generation(&mut hold, &current.id, &current.candidate.keys.native);
                if current.candidate.snapshot.compiler != selected {
                    add_held_compiler(&mut hold, &current.candidate.snapshot.compiler);
                }
            }
            let root =
                root.ok_or_else(|| Error::new("rollback", "profile state root is missing"))?;
            // Any interruption before commit blocks every automatic selection until rebuild.
            hold.interrupted = true;
            write_hold(&root, &hold)?;
            write_record(
                &root,
                &ActiveRecord {
                    schema: SCHEMA,
                    current: None,
                    previous: None,
                },
            )?;
            select_compiler(&root, &selected)?;
            write_record(
                &root,
                &ActiveRecord {
                    schema: SCHEMA,
                    current: Some(previous.id.clone()),
                    previous: current.map(|current| current.id),
                },
            )?;
            hold.interrupted = false;
            write_hold(&root, &hold)?;
            crate::shim::refresh_direct(p, &previous)?;
            crate::reconcile::clear_pending(p)?;
            Ok(Decision::Active(Box::new(previous)))
        }
        None => {
            if let Some(current) = &current {
                add_held_generation(&mut hold, &current.id, &current.candidate.keys.native);
                add_held_compiler(&mut hold, &current.candidate.snapshot.compiler);
            }
            if let Some(root) = &root {
                if !hold.is_empty() {
                    write_hold(root, &hold)?;
                }
                write_record(
                    root,
                    &ActiveRecord {
                        schema: SCHEMA,
                        current: None,
                        previous: None,
                    },
                )?;
            }
            // A rejected retained build is not a successful compiler rollback.
            if !had_previous {
                crate::reconcile::clear_pending(p)?;
            }
            Ok(Decision::Official)
        }
    }
}

/// Whether a native key or generation id is held against immediate reactivation.
pub fn held(p: &Profile, key: &str) -> Result<bool> {
    if key.is_empty() {
        return Err(Error::new("rollback", "hold lookup key must not be empty"));
    }
    let hold = read_hold(p)?;
    Ok(hold.interrupted
        || hold
            .generations
            .iter()
            .any(|generation| generation.native == key || generation.id == key))
}

/// Whether a compiler revision is held against automatic selection.
pub fn held_compiler(p: &Profile, compiler: &Compiler) -> Result<bool> {
    let hold = read_hold(p)?;
    Ok(hold.interrupted || compiler_held(&hold, compiler))
}

/// Clear rollback holds after an explicit successful rebuild.
pub fn clear_hold(p: &Profile) -> Result<()> {
    let Some(root) = inspect_root(p)? else {
        return Ok(());
    };
    let path = root.join(HOLD_FILE);
    match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(rollback_err("inspect rollback hold", err)),
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(Error::new(
                    "rollback",
                    "rollback hold must be a regular file",
                ));
            }
        }
    }
    fs::remove_file(&path).map_err(|err| rollback_err("remove rollback hold", err))?;
    sync_dir(&root)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;

    use sha2::{Digest, Sha256};

    use super::{clear_hold, held, rollback};
    use crate::lock;
    use crate::model::{
        Candidate, Compiler, Decision, Entry, Keys, Profile, Snapshot, Target, Upstream,
        ValidationRecord, Verdict, WatchedPath,
    };
    use crate::observe;
    use crate::store;

    fn sha256_hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn write(path: &Path, bytes: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, bytes).unwrap();
    }

    fn test_profile(root: &Path) -> Profile {
        Profile {
            id: "demo".to_string(),
            agent_dir: root.join("agent"),
            upstream: Upstream {
                install_root: root.join("install"),
                executable: root.join("install/bin/pi"),
                package_root: Some(root.join("install/lib")),
                version: "1.10.0".to_string(),
            },
            state_root: root.join("state"),
        }
    }

    fn compiler(root: &Path, name: &str, bytes: &[u8]) -> Compiler {
        let path = root.join("tools").join(name);
        write(&path, bytes);
        Compiler {
            path,
            revision: format!("rev-{name}"),
            digest: sha256_hex(bytes),
        }
    }

    fn entry(id: &str, root: &Path) -> Entry {
        Entry {
            id: id.to_string(),
            origin: "global".to_string(),
            source: root.join("agent/extensions").join(id).join("index.ts"),
            enabled: true,
            dependencies: Vec::new(),
            assets: Vec::new(),
            bundle: None,
            chunks: Vec::new(),
        }
    }

    fn watched(entries: &[Entry]) -> Vec<WatchedPath> {
        entries
            .iter()
            .map(|entry| WatchedPath {
                path: entry.source.clone(),
                metadata: None,
                content_hash: Some(format!("hash-{}", entry.id)),
            })
            .collect()
    }

    fn snapshot(p: &Profile, compiler: &Compiler, entries: Vec<Entry>, pi: &str) -> Snapshot {
        Snapshot {
            profile: p.clone(),
            target: Target {
                os: "linux".to_string(),
                arch: "x64".to_string(),
                abi: "gnu".to_string(),
            },
            compiler: compiler.clone(),
            pi_digest: pi.to_string(),
            adapter_version: "1".to_string(),
            config_digest: "cfg".to_string(),
            watched_paths: watched(&entries),
            entries,
            install_epoch: 0,
        }
    }

    fn candidate(p: &Profile, stage: &Path, s: &Snapshot, key: &str) -> Candidate {
        fs::create_dir_all(stage).unwrap();
        let executable = stage.join("pi");
        write(&executable, format!("binary-{key}").as_bytes());
        let ids: Vec<_> = s.entries.iter().map(|entry| entry.id.clone()).collect();
        let permit = crate::model::Permit {
            profile: p.id.clone(),
            probe_key: format!("probe-{key}"),
            graph_digest: format!("probe-{key}"),
            scope: crate::model::PermitScope::Approved(ids.clone()),
        };
        let consent = p.state_root.join("consent.json");
        if !consent.exists() {
            write(
                &consent,
                &serde_json::to_vec(&serde_json::json!({"schema":1,"permit":permit})).unwrap(),
            );
        }
        Candidate {
            profile: p.clone(),
            stage: stage.to_path_buf(),
            executable,
            snapshot: s.clone(),
            keys: Keys {
                bundle_keys: ids.into_iter().map(|id| (id, key.to_string())).collect(),
                exclusions: BTreeMap::new(),
                native: key.to_string(),
                probe: format!("probe-{key}"),
            },
            validation: ValidationRecord {
                trusted_smoke: true,
                permit: Some(permit),
                verdict: Some(Verdict::Verified),
            },
        }
    }

    fn select_compiler(p: &Profile, compiler: &Compiler) {
        write(
            &p.state_root.join("compiler.json"),
            &serde_json::to_vec(compiler).unwrap(),
        );
    }

    #[test]
    fn stale_previous() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let p = test_profile(root);
        let guard = lock::acquire(&root.join("install-state")).unwrap();
        let c1 = compiler(root, "bun-one", b"compiler-one");
        let c2 = compiler(root, "bun-two", b"compiler-two");
        let a = entry("a", root);
        let b = entry("b", root);

        let s1 = snapshot(&p, &c1, vec![a.clone(), b], "pi-a");
        let c_a = candidate(&p, &p.state_root.join("stage-a"), &s1, "native-a");
        store::publish(&guard, &c_a, &s1).unwrap();
        let g1 = store::current(&p).unwrap().unwrap();

        let s2 = snapshot(&p, &c2, vec![a], "pi-a");
        let c_b = candidate(&p, &p.state_root.join("stage-b"), &s2, "native-b");
        store::publish(&guard, &c_b, &s2).unwrap();
        let g2 = store::current(&p).unwrap().unwrap();
        assert_eq!(store::previous(&p).unwrap().unwrap().id, g1.id);
        select_compiler(&p, &c2);

        let decision = rollback(&guard, &p, &s2).unwrap();
        assert_eq!(
            decision,
            Decision::Official,
            "removed extension blocks previous generation"
        );
        assert!(store::current(&p).unwrap().is_none());
        assert_eq!(
            observe::read_compiler(&p).unwrap(),
            c2,
            "held previous compiler is not auto-selected when rollback is blocked"
        );
        assert!(
            held(&p, &g2.candidate.keys.native).unwrap(),
            "rejected current revision stays held"
        );
    }

    #[test]
    fn refuse_stale_or_corrupt_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let p = test_profile(root);
        let guard = lock::acquire(&root.join("install-state")).unwrap();
        let c = compiler(root, "bun", b"compiler");
        let s = snapshot(&p, &c, vec![entry("a", root)], "pi");
        let ca = candidate(&p, &p.state_root.join("stage"), &s, "native-a");
        store::publish(&guard, &ca, &s).unwrap();
        let g = store::current(&p).unwrap().unwrap();
        let valid = |now: &Snapshot| {
            super::validate_previous(&g, &p, now, &super::HoldRecord::empty()).is_ok()
        };
        assert!(valid(&s));
        let mut changed = s.clone();
        changed.config_digest.push('x');
        assert!(!valid(&changed));
        changed = s.clone();
        changed.watched_paths.push(WatchedPath {
            path: root.join("extra"),
            metadata: None,
            content_hash: None,
        });
        assert!(!valid(&changed));
        fs::remove_file(p.state_root.join("consent.json")).unwrap();
        assert!(!valid(&s));
        let active = p.state_root.join("active.json");
        write(&active, b"bad");
        assert!(rollback(&guard, &p, &s).is_err());
        assert_eq!(fs::read(active).unwrap(), b"bad");
    }

    #[test]
    fn interrupted_selection_forces_official_until_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let p = test_profile(root);
        let guard = lock::acquire(&root.join("install-state")).unwrap();
        let a = compiler(root, "one", b"one");
        let b = compiler(root, "two", b"two");
        let old = snapshot(&p, &a, vec![], "pi");
        let now = snapshot(&p, &b, vec![], "pi");
        for (name, s) in [("stage-a", &old), ("stage-b", &now)] {
            let c = candidate(&p, &p.state_root.join(name), s, name);
            store::publish(&guard, &c, s).unwrap();
        }
        fs::create_dir(p.state_root.join("compiler.json")).unwrap();
        let pending = p.state_root.join("pending-compiler.json");
        fs::write(&pending, b"pending").unwrap();
        assert!(rollback(&guard, &p, &now).is_err());
        assert!(pending.exists());
        drop(guard);
        let _guard = lock::acquire(&root.join("install-state")).unwrap();
        assert!(store::current(&p).unwrap().is_none());
        assert!(held(&p, "stage-b").unwrap());
        assert!(held(&p, "new-key").unwrap());
        assert!(super::held_compiler(&p, &a).unwrap());
        clear_hold(&p).unwrap();
        assert!(!held(&p, "new-key").unwrap());
    }

    #[test]
    fn rollback_swaps_and_republishes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let p = test_profile(root);
        let guard = lock::acquire(&root.join("install-state")).unwrap();
        let c1 = compiler(root, "bun-one", b"compiler-one");
        let c2 = compiler(root, "bun-two", b"compiler-two");
        let c3 = compiler(root, "bun-three", b"compiler-three");
        let a = entry("a", root);

        let s1 = snapshot(&p, &c1, vec![a.clone()], "pi-a");
        let ca = candidate(&p, &p.state_root.join("stage-a"), &s1, "native-a");
        store::publish(&guard, &ca, &s1).unwrap();
        let g1 = store::current(&p).unwrap().unwrap();

        let s2 = snapshot(&p, &c2, vec![a.clone()], "pi-a");
        let cb = candidate(&p, &p.state_root.join("stage-b"), &s2, "native-b");
        store::publish(&guard, &cb, &s2).unwrap();
        let g2 = store::current(&p).unwrap().unwrap();
        select_compiler(&p, &c2);

        let pending = p.state_root.join("pending-compiler.json");
        fs::write(&pending, b"pending").unwrap();
        let decision = rollback(&guard, &p, &s2).unwrap();
        assert!(!pending.exists());
        assert_eq!(decision, Decision::Active(Box::new(g1.clone())));
        assert_eq!(store::current(&p).unwrap().unwrap().id, g1.id);
        assert_eq!(store::previous(&p).unwrap().unwrap().id, g2.id);
        assert_eq!(
            observe::read_compiler(&p).unwrap(),
            c1,
            "rollback selects the previous generation's own compiler"
        );
        assert_ne!(
            observe::read_compiler(&p).unwrap(),
            c2,
            "held rejected compiler is not selected"
        );
        assert!(held(&p, &g2.candidate.keys.native).unwrap());

        drop(guard);
        let guard = lock::acquire(&root.join("install-state")).unwrap();
        assert!(
            held(&p, &g2.candidate.keys.native).unwrap(),
            "hold survives restart"
        );
        assert_eq!(
            store::current(&p).unwrap().unwrap().id,
            g1.id,
            "pointer swap survives restart"
        );

        clear_hold(&p).unwrap();
        let s3 = snapshot(&p, &c3, vec![a], "pi-a");
        let cc = candidate(&p, &p.state_root.join("stage-c"), &s3, "native-c");
        store::publish(&guard, &cc, &s3).unwrap();
        let g3 = store::current(&p).unwrap().unwrap();
        assert_eq!(g3.candidate.keys.native, "native-c");
        assert_eq!(
            store::previous(&p).unwrap().unwrap().id,
            g1.id,
            "explicit rebuild keeps rolled-back generation as previous"
        );
        assert!(!held(&p, &g2.candidate.keys.native).unwrap());
    }

    #[test]
    fn missing_previous_compiler_is_official() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let p = test_profile(root);
        let guard = lock::acquire(&root.join("install-state")).unwrap();
        let c1 = compiler(root, "bun-one", b"compiler-one");
        let c2 = compiler(root, "bun-two", b"compiler-two");
        let a = entry("a", root);

        let s1 = snapshot(&p, &c1, vec![a.clone()], "pi-a");
        let ca = candidate(&p, &p.state_root.join("stage-a"), &s1, "native-a");
        store::publish(&guard, &ca, &s1).unwrap();

        let s2 = snapshot(&p, &c2, vec![a], "pi-a");
        let cb = candidate(&p, &p.state_root.join("stage-b"), &s2, "native-b");
        store::publish(&guard, &cb, &s2).unwrap();
        select_compiler(&p, &c2);
        fs::remove_file(&c1.path).unwrap();
        let pending = p.state_root.join("pending-compiler.json");
        fs::write(&pending, b"pending").unwrap();
        let decision = rollback(&guard, &p, &s2).unwrap();
        assert!(pending.exists());
        assert_eq!(decision, Decision::Official);
        assert!(store::current(&p).unwrap().is_none());
        assert_eq!(
            observe::read_compiler(&p).unwrap(),
            c2,
            "another retained compiler is not auto-selected"
        );
    }
}
