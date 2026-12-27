//! Freshness observation for one profile's input graph.
//!
//! `observe` is the launch-path check: compare recorded metadata first and
//! return the previous snapshot untouched when nothing moved. Directory
//! membership and symlink resolution count as metadata, so an added loose
//! extension or a retargeted link never hides behind an unchanged timestamp.
//! A miss rehashes only the inputs whose metadata changed unless `force` is
//! set, in which case every input is read again.
//!
//! `check` is the explicit rediscovery verdict for a snapshot a caller holds.
//! Membership, resolution, Pi layout, compiler and epoch changes require
//! adapter discovery again; content-only changes just need new keys.
//!
//! The install epoch is read straight from the install state directory. This
//! module never takes the install lock, so it is safe under or outside a guard.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};

use crate::model::{
    Compiler, Entry, Error, FileMetadata, Profile, Result, Snapshot, Target, WatchedPath,
};
use crate::profile::install_state_root;

/// Revision of the adapter contract this observer was built against.
pub const ADAPTER_VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "-direct.1");

const COMPILER_FILE: &str = "compiler.json";
const EPOCH_FILE: &str = "epoch";
const SETTINGS_FILE: &str = "settings.json";
const RELEVANT_SETTINGS: [&str; 3] = ["autoload", "extensions", "packages"];
const READ_CHUNK: usize = 64 * 1024;
const HASH_DOMAIN: &[u8] = b"pi-aot-observe-v1";

const PI_LAYOUT_FILES: [&str; 4] = [
    "package.json",
    "dist/bun/cli.js",
    "dist/bundle/cli.js",
    "dist/utils/photon_rs_bg.wasm",
];
const PI_LAYOUT_DIRS: [&str; 4] = [
    "dist/utils",
    "dist/extensions/codemode",
    "dist/core/export-html",
    "export-html",
];

/// What `check` concluded about a recorded snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    /// Adapter discovery must run again before the snapshot is trusted.
    pub rediscover: bool,
    pub changes: Vec<Change>,
}

/// One difference between a recorded snapshot and the current inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Profile,
    Epoch { recorded: u64, current: u64 },
    Compiler,
    Adapter,
    Settings,
    Pi,
    Removed(PathBuf),
    Membership(PathBuf),
    Resolution(PathBuf),
    Metadata(PathBuf),
}

impl Change {
    fn requires_rediscovery(&self) -> bool {
        matches!(
            self,
            Change::Profile
                | Change::Settings
                | Change::Compiler
                | Change::Adapter
                | Change::Pi
                | Change::Removed(_)
                | Change::Membership(_)
                | Change::Resolution(_)
        )
    }
}

fn observe_err(cause: impl std::fmt::Display) -> Error {
    Error::new("observe", cause.to_string())
}

fn io_error(path: &Path, err: io::Error) -> Error {
    observe_err(format!("cannot inspect {}: {err}", path.display()))
}

/// Current install epoch, read without taking the install lock.
pub fn read_epoch(p: &Profile) -> Result<u64> {
    let file = install_state_root(p).join(EPOCH_FILE);
    match fs::read(&file) {
        Ok(bytes) => {
            let text =
                std::str::from_utf8(&bytes).map_err(|_| observe_err("invalid install epoch"))?;
            text.trim()
                .parse::<u64>()
                .map_err(|_| observe_err("invalid install epoch"))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(err) => Err(io_error(&file, err)),
    }
}

/// Compiler selection at `p.state_root/compiler.json`.
pub fn read_compiler(p: &Profile) -> Result<Compiler> {
    let file = p.state_root.join(COMPILER_FILE);
    let bytes = fs::read(&file).map_err(|err| io_error(&file, err))?;
    let compiler: Compiler = serde_json::from_slice(&bytes).map_err(|err| {
        observe_err(format!(
            "invalid compiler selection at {}: {err}",
            file.display()
        ))
    })?;
    if compiler.path.as_os_str().is_empty() || compiler.revision.is_empty() {
        return Err(observe_err(format!(
            "compiler selection at {} is incomplete",
            file.display()
        )));
    }
    Ok(compiler)
}

fn current_target() -> Target {
    Target {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        abi: format!("{}-{}", std::env::consts::FAMILY, std::env::consts::ARCH),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Dir,
    Link,
    Missing,
}

impl Kind {
    fn from_type(file_type: fs::FileType) -> Kind {
        if file_type.is_symlink() {
            Kind::Link
        } else if file_type.is_dir() {
            Kind::Dir
        } else {
            Kind::File
        }
    }
}

/// One watched path measured this run, before content hashing.
struct Probe {
    path: PathBuf,
    kind: Kind,
    metadata: Option<FileMetadata>,
    members: Option<Vec<PathBuf>>,
    changed: bool,
}

fn read_dir_names(path: &Path) -> Result<Vec<PathBuf>> {
    let read = fs::read_dir(path).map_err(|err| io_error(path, err))?;
    let mut names = Vec::new();
    for item in read {
        names.push(item.map_err(|err| io_error(path, err))?.file_name().into());
    }
    names.sort();
    Ok(names)
}

fn probe(path: &Path, old: Option<&WatchedPath>, force: bool) -> Result<Probe> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => Some(meta),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(io_error(path, err)),
    };
    let kind = meta
        .as_ref()
        .map(|m| Kind::from_type(m.file_type()))
        .unwrap_or(Kind::Missing);
    let members = if kind == Kind::Dir {
        Some(read_dir_names(path)?)
    } else {
        None
    };
    let mut metadata = meta.as_ref().map(file_metadata);
    if kind == Kind::Link {
        let target = fs::canonicalize(path).map_err(|e| io_error(path, e))?;
        let target_meta = fs::metadata(&target).map_err(|e| io_error(path, e))?;
        if !target_meta.is_file() && !target_meta.is_dir() {
            return Err(observe_err("unsupported symlink target"));
        }
        let mut resolved = file_metadata(&target_meta);
        resolved.identity = Some(format!("link->{target:?}:{:?}", resolved.identity));
        metadata = Some(resolved);
    }
    // Stable Windows metadata lacks file IDs. Rehash rather than trusting creation time alone.
    let changed = force
        || (cfg!(windows) && kind != Kind::Missing)
        || old.is_none_or(|old| {
            old.metadata.as_ref().map(|m| m.size) != metadata.as_ref().map(|m| m.size)
                || old.metadata.as_ref().and_then(|m| m.modified_ns)
                    != metadata.as_ref().and_then(|m| m.modified_ns)
                || old.metadata.as_ref().and_then(|m| m.identity.clone())
                    != metadata.as_ref().and_then(|m| m.identity.clone())
                || (old.content_hash.is_none() && kind != Kind::Missing)
        });
    Ok(Probe {
        path: path.to_path_buf(),
        kind,
        metadata,
        members,
        changed,
    })
}

fn file_metadata(meta: &fs::Metadata) -> FileMetadata {
    let modified_ns = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().min(u64::MAX as u128) as u64);
    FileMetadata {
        size: meta.len(),
        modified_ns,
        identity: identity(meta),
    }
}

#[cfg(unix)]
fn identity(meta: &fs::Metadata) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    Some(format!("{}:{}", meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn identity(meta: &fs::Metadata) -> Option<String> {
    use std::os::windows::fs::MetadataExt;
    Some(meta.creation_time().to_string())
}

#[cfg(not(any(unix, windows)))]
fn identity(_meta: &fs::Metadata) -> Option<String> {
    None
}

fn hex(digest: impl AsRef<[u8]>) -> String {
    let mut out = String::new();
    for byte in digest.as_ref() {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn hash_parts(parts: impl IntoIterator<Item = String>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(HASH_DOMAIN);
    for part in parts {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    hex(hasher.finalize())
}

fn hash_file(path: &Path) -> Result<String> {
    crate::hashes::digest("observe", path, || read_hash(path))
}

fn read_hash(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).map_err(|err| io_error(path, err))?;
    let mut hasher = Sha256::new();
    hasher.update(HASH_DOMAIN);
    hasher.update(b"file");
    let mut buf = vec![0u8; READ_CHUNK];
    loop {
        let read = file.read(&mut buf).map_err(|err| io_error(path, err))?;
        if read == 0 {
            break;
        }
        hasher.update((read as u64).to_be_bytes());
        hasher.update(&buf[..read]);
    }
    Ok(hex(hasher.finalize()))
}

fn content_hash(p: &Probe) -> Result<Option<String>> {
    Ok(match p.kind {
        Kind::File => Some(hash_file(&p.path)?),
        Kind::Dir => Some(hash_parts(
            p.members
                .iter()
                .flatten()
                .map(|name| format!("member:{}", name.to_string_lossy())),
        )),
        Kind::Link => {
            let target = fs::canonicalize(&p.path).map_err(|e| io_error(&p.path, e))?;
            let digest = if target.is_dir() {
                hash_parts(
                    read_dir_names(&target)?
                        .iter()
                        .map(|name| format!("{name:?}")),
                )
            } else {
                hash_file(&target)?
            };
            Some(hash_parts([format!("{target:?}"), digest]))
        }
        Kind::Missing => None,
    })
}

fn config_digest(agent_dir: &Path) -> Result<String> {
    let file = agent_dir.join(SETTINGS_FILE);
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(hash_parts([])),
        Err(err) => return Err(io_error(&file, err)),
    };
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|err| observe_err(format!("invalid settings at {}: {err}", file.display())))?;
    let empty = serde_json::Map::new();
    let object = value.as_object().unwrap_or(&empty);
    let subset: BTreeMap<&str, &serde_json::Value> = RELEVANT_SETTINGS
        .iter()
        .filter_map(|key| object.get_key_value(*key).map(|(_, v)| (*key, v)))
        .collect();
    Ok(hash_parts(
        subset
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>(),
    ))
}

/// Hash the probes that changed, keeping recorded hashes for the rest.
fn finish(probes: Vec<Probe>, old: Option<&Snapshot>) -> Result<Vec<WatchedPath>> {
    let mut watched = Vec::with_capacity(probes.len());
    for (i, p) in probes.into_iter().enumerate() {
        // `refresh` keeps the recorded order.
        let previous = old
            .and_then(|s| s.watched_paths.get(i))
            .filter(|w| w.path == p.path);
        let content_hash = match previous {
            Some(w) if !p.changed => w.content_hash.clone(),
            _ => content_hash(&p)?,
        };
        watched.push(WatchedPath {
            path: p.path,
            metadata: p.metadata,
            content_hash,
        });
    }
    Ok(watched)
}

fn pi_paths(p: &Profile) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(package) = &p.upstream.package_root {
        paths.extend(PI_LAYOUT_FILES.iter().map(|rel| package.join(rel)));
        paths.extend(PI_LAYOUT_DIRS.iter().map(|rel| package.join(rel)));
    }
    paths.sort();
    paths.dedup();
    paths
}

fn graph_files(entries: &[Entry], watch_paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in entries {
        files.push(entry.source.clone());
        files.extend(entry.dependencies.iter().cloned());
        files.extend(entry.assets.iter().cloned());
        files.extend(entry.bundle.iter().cloned());
        files.extend(entry.chunks.iter().cloned());
    }
    files.extend(watch_paths.iter().cloned());
    files.sort();
    files.dedup();
    files
}

fn pi_digest(watched: &[WatchedPath], p: &Profile) -> String {
    let package = p.upstream.package_root.as_deref();
    hash_parts(
        watched
            .iter()
            .filter(|w| package.is_some_and(|root| w.path.starts_with(root)))
            .map(|w| format!("{}={:?}", w.path.display(), w.content_hash)),
    )
}

/// Construct a snapshot after adapter inspection.
///
/// `watch_paths` are the adapter-discovered inputs. Directories among them and
/// the Pi layout directories are recorded by member list, so an added or
/// removed file changes the snapshot even when no file timestamp does.
pub fn observe_graph(
    p: &Profile,
    entries: &[Entry],
    watch_paths: &[PathBuf],
    compiler: &Compiler,
    epoch: u64,
) -> Result<Snapshot> {
    let pi = pi_paths(p);
    let mut files = graph_files(entries, watch_paths);
    let settings = p.agent_dir.join(SETTINGS_FILE);
    if !files.contains(&settings) {
        files.push(settings);
    }
    let mut probes = Vec::new();
    for path in pi.iter().chain(files.iter()) {
        probes.push(probe(path, None, false)?);
    }
    let watched = finish(probes, None)?;
    Ok(Snapshot {
        profile: p.clone(),
        target: current_target(),
        compiler: compiler.clone(),
        pi_digest: pi_digest(&watched, p),
        adapter_version: ADAPTER_VERSION.to_string(),
        config_digest: config_digest(&p.agent_dir)?,
        entries: entries.to_vec(),
        watched_paths: watched,
        install_epoch: epoch,
    })
}

fn refresh(paths: &[WatchedPath], force: bool) -> Result<Vec<Probe>> {
    paths
        .iter()
        .map(|path| probe(&path.path, Some(path), force))
        .collect()
}

/// Observe the profile's graph, reusing `old` when its metadata still matches.
///
/// A metadata hit returns `old` unchanged, entries included. On a miss the
/// watched graph is refreshed and `check` decides whether discovery must run
/// again; stale entries are never trusted for a changed graph.
pub fn observe(p: &Profile, old: Option<&Snapshot>, force: bool) -> Result<Snapshot> {
    let epoch = read_epoch(p)?;
    let compiler = read_compiler(p)?;
    let Some(old) = old else {
        return observe_graph(p, &[], &[], &compiler, epoch);
    };
    let probes = refresh(&old.watched_paths, force)?;
    let hit = !force
        && probes.iter().all(|p| !p.changed)
        && old.profile == *p
        && old.compiler == compiler
        && old.install_epoch == epoch;
    if hit {
        return Ok(old.clone());
    }
    let watched = finish(probes, Some(old))?;
    Ok(Snapshot {
        profile: p.clone(),
        target: old.target.clone(),
        compiler,
        pi_digest: pi_digest(&watched, p),
        adapter_version: ADAPTER_VERSION.to_string(),
        config_digest: config_digest(&p.agent_dir)?,
        entries: old.entries.clone(),
        watched_paths: watched,
        install_epoch: epoch,
    })
}

/// Whether a recorded snapshot still describes the current inputs.
///
/// Reads the epoch without locking and never runs adapter discovery itself.
pub fn check(p: &Profile, s: &Snapshot) -> Result<Check> {
    let mut changes = Vec::new();
    if s.adapter_version != ADAPTER_VERSION {
        changes.push(Change::Adapter);
    }
    if s.profile != *p {
        changes.push(Change::Profile);
    }
    let epoch = read_epoch(p)?;
    if s.install_epoch != epoch {
        changes.push(Change::Epoch {
            recorded: s.install_epoch,
            current: epoch,
        });
    }
    match read_compiler(p) {
        Ok(compiler) if compiler == s.compiler => {}
        Ok(_) | Err(_) => changes.push(Change::Compiler),
    }
    let probes = refresh(&s.watched_paths, false)?;
    let settings = p.agent_dir.join(SETTINGS_FILE);
    if probes
        .iter()
        .find(|probe| probe.path == settings)
        .is_none_or(|probe| probe.changed)
        && config_digest(&p.agent_dir)? != s.config_digest
    {
        changes.push(Change::Settings);
    }
    let kinds: Vec<Kind> = probes.iter().map(|probe| probe.kind).collect();
    let watched = finish(probes, Some(s))?;
    for ((fresh, old), kind) in watched.iter().zip(&s.watched_paths).zip(kinds) {
        let path = &fresh.path;
        if *path == settings {
            continue;
        }
        if kind == Kind::Missing {
            if old.metadata.is_some() {
                changes.push(Change::Removed(path.clone()));
            }
            continue;
        }
        if fresh.content_hash == old.content_hash {
            continue;
        }
        changes.push(match kind {
            Kind::Dir => Change::Membership(path.clone()),
            Kind::Link => Change::Resolution(path.clone()),
            _ => Change::Metadata(path.clone()),
        });
    }
    if pi_digest(&watched, p) != s.pi_digest {
        changes.push(Change::Pi);
    }
    let rediscover = changes.iter().any(Change::requires_rediscovery);
    Ok(Check {
        rediscover,
        changes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Upstream;
    use std::fs;
    use std::path::{Path, PathBuf};
    use tempfile::tempdir;

    fn write(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn entry(id: &str, source: PathBuf) -> Entry {
        Entry {
            id: id.to_string(),
            origin: "global".to_string(),
            source,
            enabled: true,
            dependencies: Vec::new(),
            assets: Vec::new(),
            bundle: None,
            chunks: Vec::new(),
        }
    }

    fn watched<'a>(snapshot: &'a Snapshot, path: &Path) -> Option<&'a WatchedPath> {
        snapshot.watched_paths.iter().find(|w| w.path == path)
    }

    fn hash_of(snapshot: &Snapshot, path: &Path) -> Option<String> {
        watched(snapshot, path).and_then(|w| w.content_hash.clone())
    }

    fn profile(root: &Path) -> Profile {
        let home = root.join("home");
        let install = home.join(".local/share/pi-managed");
        let release = install.join("releases").join("1.10.0");
        let package = release.join("node_modules/@earendil-works/pi-coding-agent");
        write(&install.join("current-version"), b"1.10.0\n");
        write(&install.join("bin/pi"), b"#!/bin/sh\nexec pi\n");
        write(
            &package.join("package.json"),
            br#"{"name":"@earendil-works/pi-coding-agent","version":"1.10.0"}"#,
        );
        write(
            &package.join("dist/bun/cli.js"),
            b"export const cli = 'bun';\n",
        );
        write(&package.join("dist/utils/photon_rs_bg.wasm"), b"wasm");
        let agent_dir = home.join(".pi/agent");
        write(
            &agent_dir.join("settings.json"),
            br#"{"packages":[],"extensions":[],"theme":"dark"}"#,
        );
        Profile {
            id: "test-profile".to_string(),
            agent_dir,
            upstream: Upstream {
                install_root: install.clone(),
                executable: install.join("bin/pi"),
                package_root: Some(package),
                version: "1.10.0".to_string(),
            },
            state_root: home.join(".local/share/pi-aot/profiles/test-profile"),
        }
    }

    fn compiler(root: &Path) -> Compiler {
        Compiler {
            path: root.join("tools/bun"),
            revision: "1.5.1-canary.1+bf1961009".to_string(),
            digest: "9c9144b338fb9bc887d8bc3efc38eaf4aedd1e0c06ad7d8ce080d70353f6cee6".to_string(),
        }
    }

    fn prepare(p: &Profile, compiler: &Compiler) {
        fs::create_dir_all(&p.state_root).unwrap();
        fs::write(
            p.state_root.join("compiler.json"),
            serde_json::to_vec(compiler).unwrap(),
        )
        .unwrap();
        let shared = install_state_root(p);
        fs::create_dir_all(&shared).unwrap();
        fs::write(shared.join("epoch"), b"7\n").unwrap();
    }

    #[test]
    fn old_adapter_requires_rediscovery() {
        let tmp = tempdir().unwrap();
        let p = profile(tmp.path());
        prepare(&p, &compiler(tmp.path()));
        let mut old = observe(&p, None, false).unwrap();
        old.adapter_version = env!("CARGO_PKG_VERSION").into();
        assert!(check(&p, &old).unwrap().rediscover);
    }

    #[test]
    fn settings_without_adapter_watch() {
        let tmp = tempdir().unwrap();
        let p = profile(tmp.path());
        prepare(&p, &compiler(tmp.path()));
        let baseline = observe(&p, None, false).unwrap();
        let settings = p.agent_dir.join(SETTINGS_FILE);
        write(
            &settings,
            br#"{"packages":[],"extensions":[],"theme":"light"}"#,
        );
        assert!(!check(&p, &baseline).unwrap().rediscover);
        write(&settings, br#"{"extensions":["a.ts"]}"#);
        assert!(check(&p, &baseline).unwrap().rediscover);
        assert_ne!(
            observe(&p, Some(&baseline), false).unwrap().config_digest,
            baseline.config_digest
        );
    }

    #[test]
    fn scan() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let p = profile(root);
        let ext = p.agent_dir.join("extensions");
        write(&ext.join("a.ts"), b"export default 1;\n");
        write(&ext.join("lib.js"), b"export const shared = 1;\n");
        let mut e = entry("global:a", ext.join("a.ts"));
        e.dependencies = vec![ext.join("lib.js")];

        let compiler = compiler(root);
        prepare(&p, &compiler);

        let empty = observe(&p, None, false).unwrap();
        assert_eq!(empty.install_epoch, 7);
        assert_eq!(empty.compiler, compiler);
        assert!(!empty.pi_digest.is_empty());
        assert_eq!(
            empty.watched_paths,
            observe_graph(&p, &[], &[], &compiler, 7)
                .unwrap()
                .watched_paths
        );

        let first =
            observe_graph(&p, &[e.clone()], std::slice::from_ref(&ext), &compiler, 7).unwrap();
        assert_eq!(first.install_epoch, 7);
        assert_eq!(first.compiler, compiler);
        assert!(!first.pi_digest.is_empty());
        assert!(watched(&first, &e.source).is_some());
        assert!(watched(&first, &e.dependencies[0]).is_some());
        assert!(watched(&first, &ext).is_some());

        let hit = observe(&p, Some(&first), false).unwrap();
        assert_eq!(hit, first, "metadata hit must preserve the full graph");
        assert!(check(&p, &first).unwrap().changes.is_empty());

        let source = ext.join("a.ts");
        let modified = fs::metadata(&source).unwrap().modified().unwrap();
        let mut edited = fs::read(&source).unwrap();
        edited[0] = b'E';
        fs::write(&source, &edited).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&source)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        assert_eq!(fs::metadata(&source).unwrap().modified().unwrap(), modified);

        let hidden = observe(&p, Some(&first), false).unwrap();
        if cfg!(windows) {
            assert_ne!(hash_of(&hidden, &source), hash_of(&first, &source));
        } else {
            assert_eq!(hidden, first, "metadata-preserved edit needs force");
        }
        let forced = observe(&p, Some(&first), true).unwrap();
        assert_ne!(
            hash_of(&forced, &source),
            hash_of(&first, &source),
            "force must rehash preserved metadata"
        );

        write(&ext.join("new.ts"), b"export default 2;\n");
        let added = observe(&p, Some(&first), false).unwrap();
        assert_ne!(
            watched(&added, &ext).unwrap().content_hash,
            watched(&first, &ext).unwrap().content_hash,
            "added loose entry did not change directory membership"
        );
        let flagged = check(&p, &first).unwrap();
        assert!(flagged.rediscover);
        assert!(
            flagged.changes.contains(&Change::Membership(ext.clone())),
            "membership change not flagged: {:?}",
            flagged.changes
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let target_one = root.join("target-one.ts");
            let target_two = root.join("target-two.ts");
            write(&target_one, b"export default 'one';\n");
            write(&target_two, b"export default 'two';\n");
            let link = ext.join("link.ts");
            symlink(&target_one, &link).unwrap();
            let linked = entry("global:link", link.clone());
            let recorded = observe_graph(&p, &[e.clone(), linked], &[], &compiler, 7).unwrap();
            assert_eq!(recorded.entries.len(), 2);
            assert_eq!(recorded.install_epoch, 7);

            write(&target_one, b"export default 'edited';");
            let edited = observe(&p, Some(&recorded), false).unwrap();
            assert_ne!(hash_of(&edited, &link), hash_of(&recorded, &link));
            assert!(check(&p, &recorded).unwrap().rediscover);
            fs::remove_file(&link).unwrap();
            symlink(&target_two, &link).unwrap();
            let retargeted = observe(&p, Some(&recorded), false).unwrap();
            assert_ne!(
                hash_of(&retargeted, &link),
                hash_of(&recorded, &link),
                "retargeted symlink not detected"
            );
            let flagged = check(&p, &recorded).unwrap();
            assert!(
                flagged.changes.contains(&Change::Resolution(link.clone())),
                "resolution change not flagged: {:?}",
                flagged.changes
            );
        }
    }
}
