//! Explicit probe consent bound to a profile and current probe digest.
//!
//! Approval is permission to run a probe only; it is never validation success.
//! Callers must recompute `Keys` from a fresh observation and pass the current
//! keys to [`recheck`] immediately before probing or activation, so a swapped
//! extension symlink invalidates the stored permit before any code runs.

use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::path::Path;

#[cfg(any(unix, windows))]
use std::io::{BufReader, IsTerminal};

use serde::{Deserialize, Serialize};

use crate::model::{Decision, Error, Keys, Mode, Permit, PermitScope, Profile, Result};

const CONSENT_SCHEMA: u32 = 1;
const CONSENT_FILE: &str = "consent.json";

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConsentRecord {
    schema: u32,
    permit: Permit,
}

struct Terminal {
    input: Box<dyn BufRead>,
    output: Box<dyn Write>,
}

fn expected_permit(p: &Profile, k: &Keys) -> Permit {
    let mut scope: Vec<String> = k.bundle_keys.keys().cloned().collect();
    scope.sort();
    Permit {
        profile: p.id.clone(),
        graph_digest: k.probe.clone(),
        probe_key: k.probe.clone(),
        scope: PermitScope::Approved(scope),
    }
}

/// Returns a stored matching approval, or prompts only for interactive setup/rebuild.
pub fn authorize(p: &Profile, k: &Keys, mode: Mode) -> Result<Decision> {
    authorize_with(p, k, mode, |entries| {
        let Some(mut terminal) = open_terminal() else {
            return false;
        };
        prompt_for_probe(entries, &mut *terminal.input, &mut *terminal.output)
    })
}

/// Revalidates a permit against fresh keys and the persisted consent decision.
pub fn recheck(p: &Profile, k: &Keys, permit: &Permit) -> Result<Permit> {
    let expected = expected_permit(p, k);
    if permit != &expected {
        return Err(Error::new(
            "consent",
            "authorization no longer matches current profile, probe digest, or scope",
        ));
    }
    match load_consent(p)? {
        Some(stored) if stored == *permit => Ok(stored),
        _ => Err(Error::new(
            "consent",
            "authorization is missing or does not match the stored consent record",
        )),
    }
}

fn authorize_with(
    p: &Profile,
    k: &Keys,
    mode: Mode,
    prompt: impl FnOnce(&[String]) -> bool,
) -> Result<Decision> {
    let expected = expected_permit(p, k);
    if let Some(stored) = load_consent(p)? {
        if stored == expected {
            return Ok(Decision::Approved(stored));
        }
    }
    if !matches!(mode, Mode::Setup | Mode::Rebuild) {
        return Ok(Decision::Pending);
    }
    let entries: Vec<String> = k.bundle_keys.keys().cloned().collect();
    if !prompt(&entries) {
        return Ok(Decision::Pending);
    }
    save_consent(p, &expected)?;
    Ok(Decision::Approved(expected))
}

fn prompt_for_probe(entries: &[String], input: &mut dyn BufRead, output: &mut dyn Write) -> bool {
    let mut text = String::from("pi-aot needs permission to probe these enabled global entries:\n");
    if entries.is_empty() {
        text.push_str("  (none)\n");
    } else {
        for id in entries {
            text.push_str("  - ");
            text.extend(id.chars().flat_map(char::escape_debug));
            text.push('\n');
        }
    }
    text.push_str(
        "Probing launches Pi with a disposable profile, which is not a sandbox. It may read or write files on the filesystem, access the network, or cause other side effects.\n",
    );
    text.push_str("Approval covers this probe only and does not confirm validation success.\n");
    text.push_str("Approve this probe? [y/N] ");
    if output.write_all(text.as_bytes()).is_err() || output.flush().is_err() {
        return false;
    }
    let mut line = String::new();
    if input.read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

#[cfg(unix)]
fn open_terminal() -> Option<Terminal> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .ok()?;
    if !file.is_terminal() {
        return None;
    }
    let input = file.try_clone().ok()?;
    Some(Terminal {
        input: Box::new(BufReader::new(input)),
        output: Box::new(file),
    })
}

#[cfg(windows)]
fn open_terminal() -> Option<Terminal> {
    let input = OpenOptions::new().read(true).open("CONIN$").ok()?;
    // IsTerminal calls GetConsoleMode, which requires GENERIC_READ even on CONOUT$.
    let output = OpenOptions::new()
        .read(true)
        .write(true)
        .open("CONOUT$")
        .ok()?;
    if !input.is_terminal() || !output.is_terminal() {
        return None;
    }
    Some(Terminal {
        input: Box::new(BufReader::new(input)),
        output: Box::new(output),
    })
}

#[cfg(not(any(unix, windows)))]
fn open_terminal() -> Option<Terminal> {
    None
}

fn load_consent(p: &Profile) -> Result<Option<Permit>> {
    let path = p.state_root.join(CONSENT_FILE);
    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() => {
            return Err(Error::new(
                "consent",
                "consent record is not a regular file",
            ));
        }
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(Error::new(
                "consent",
                format!("cannot inspect consent record: {err}"),
            ));
        }
    }
    let bytes = fs::read(&path)
        .map_err(|err| Error::new("consent", format!("cannot read consent record: {err}")))?;
    let record: ConsentRecord = serde_json::from_slice(&bytes)
        .map_err(|err| Error::new("consent", format!("invalid consent record: {err}")))?;
    if record.schema != CONSENT_SCHEMA {
        return Err(Error::new(
            "consent",
            format!("unsupported consent record schema {}", record.schema),
        ));
    }
    validate_permit(&record.permit)?;
    Ok(Some(record.permit))
}

fn validate_permit(permit: &Permit) -> Result<()> {
    if permit.profile.is_empty()
        || permit.probe_key.is_empty()
        || permit.graph_digest.is_empty()
        || permit.probe_key != permit.graph_digest
    {
        return Err(Error::new(
            "consent",
            "consent record has an invalid profile or probe binding",
        ));
    }
    if let PermitScope::Approved(ids) = &permit.scope {
        if ids.iter().any(|id| id.is_empty()) {
            return Err(Error::new(
                "consent",
                "consent record contains an empty entry id",
            ));
        }
    }
    Ok(())
}

fn save_consent(p: &Profile, permit: &Permit) -> Result<()> {
    ensure_state_dir(&p.state_root)?;
    let record = ConsentRecord {
        schema: CONSENT_SCHEMA,
        permit: permit.clone(),
    };
    let bytes = serde_json::to_vec(&record)
        .map_err(|err| Error::new("consent", format!("cannot encode consent record: {err}")))?;
    let mut file = tempfile::NamedTempFile::new_in(&p.state_root)
        .map_err(|err| Error::new("consent", format!("cannot create consent record: {err}")))?;
    file.write_all(&bytes)
        .map_err(|err| Error::new("consent", format!("cannot write consent record: {err}")))?;
    file.as_file()
        .sync_all()
        .map_err(|err| Error::new("consent", format!("cannot sync consent record: {err}")))?;
    file.persist(p.state_root.join(CONSENT_FILE))
        .map_err(|err| Error::new("consent", format!("cannot replace consent record: {err}")))?;
    sync_dir(&p.state_root)
}

fn ensure_state_dir(root: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .recursive(true)
        .create(root)
        .map_err(|err| Error::new("consent", format!("cannot create consent state dir: {err}")))?;
    if !fs::symlink_metadata(root)
        .map_err(|err| {
            Error::new(
                "consent",
                format!("cannot inspect consent state dir: {err}"),
            )
        })?
        .is_dir()
    {
        return Err(Error::new(
            "consent",
            "consent state root must be a private directory",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> Result<()> {
    let file = fs::File::open(dir)
        .map_err(|err| Error::new("consent", format!("cannot open consent state dir: {err}")))?;
    file.sync_all()
        .map_err(|err| Error::new("consent", format!("cannot sync consent state dir: {err}")))
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::keys;
    use crate::model::{
        Compiler, Entry, FileMetadata, PermitScope, Snapshot, Target, Upstream, WatchedPath,
    };
    use sha2::{Digest, Sha256};
    use std::cell::Cell;
    use std::fs;
    use std::io::Cursor;
    use std::path::{Path, PathBuf};

    #[cfg(unix)]
    fn make_link(link: &Path, target: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    #[cfg(windows)]
    fn make_link(link: &Path, target: &Path) {
        if std::os::windows::fs::symlink_file(target, link).is_err() {
            fs::copy(target, link).map(|_| ()).unwrap();
        }
    }

    #[cfg(not(any(unix, windows)))]
    fn make_link(link: &Path, target: &Path) {
        fs::copy(target, link).map(|_| ()).unwrap();
    }

    fn make_profile(root: &Path) -> Profile {
        let agent = root.join("agent");
        fs::create_dir_all(&agent).unwrap();
        let install = root.join("pi");
        Profile {
            id: "profile-consent".into(),
            agent_dir: agent,
            upstream: Upstream {
                install_root: install.clone(),
                executable: install.join("bin/pi"),
                package_root: Some(install.join("package")),
                version: "1.10.0".into(),
            },
            state_root: root.join("state"),
        }
    }

    fn hash_bytes(prefix: &str, bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(prefix.as_bytes());
        hasher.update(bytes);
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn file_hash(path: &Path) -> String {
        hash_bytes("", &fs::read(path).unwrap())
    }

    fn link_hash(link: &Path) -> String {
        let target = fs::canonicalize(link).unwrap();
        let bytes = fs::read(&target).unwrap();
        hash_bytes(&format!("{target:?}"), &bytes)
    }

    fn keys_for(p: &Profile, link: &Path, runtime: &Path) -> Keys {
        let entries = vec![
            Entry {
                id: "runtime".into(),
                origin: "global".into(),
                source: runtime.to_path_buf(),
                enabled: true,
                dependencies: Vec::new(),
                assets: Vec::new(),
                bundle: None,
                chunks: Vec::new(),
            },
            Entry {
                id: "embedded".into(),
                origin: "global".into(),
                source: link.to_path_buf(),
                enabled: true,
                dependencies: Vec::new(),
                assets: Vec::new(),
                bundle: Some(link.with_extension("bundle.js")),
                chunks: Vec::new(),
            },
        ];
        let watched_paths = vec![
            WatchedPath {
                path: runtime.to_path_buf(),
                metadata: Some(FileMetadata {
                    size: fs::metadata(runtime).unwrap().len(),
                    modified_ns: None,
                    identity: None,
                }),
                content_hash: Some(file_hash(runtime)),
            },
            WatchedPath {
                path: link.to_path_buf(),
                metadata: Some(FileMetadata {
                    size: fs::metadata(link).unwrap().len(),
                    modified_ns: None,
                    identity: None,
                }),
                content_hash: Some(link_hash(link)),
            },
        ];
        let snapshot = Snapshot {
            profile: p.clone(),
            target: Target {
                os: "linux".into(),
                arch: "x64".into(),
                abi: "gnu".into(),
            },
            compiler: Compiler {
                path: "/synthetic/bun".into(),
                revision: "canary-1".into(),
                digest: "a".repeat(64),
            },
            pi_digest: "b".repeat(64),
            adapter_version: "adapter-v1".into(),
            config_digest: "config-1".into(),
            entries,
            watched_paths,
            install_epoch: 1,
        };
        keys(&snapshot, &snapshot.entries)
    }

    fn fixture(root: &Path) -> (Profile, PathBuf, PathBuf, Keys) {
        let p = make_profile(root);
        let target = root.join("entry-target.ts");
        fs::write(&target, b"export default 'one';\n").unwrap();
        let link = root.join("entry.ts");
        make_link(&link, &target);
        let runtime = root.join("runtime.ts");
        fs::write(&runtime, b"export default 'runtime';\n").unwrap();
        let k = keys_for(&p, &link, &runtime);
        (p, link, runtime, k)
    }

    #[test]
    fn swap() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (p, link, runtime, before) = fixture(root);
        assert_eq!(before.probe.len(), 64);

        let mut output = Vec::new();
        let mut input = Cursor::new(b"yes\n".to_vec());
        let decision = authorize_with(&p, &before, Mode::Setup, |entries| {
            prompt_for_probe(entries, &mut input, &mut output)
        })
        .unwrap();
        let permit = match decision {
            Decision::Approved(permit) => permit,
            other => panic!("expected approval, got {other:?}"),
        };
        assert_eq!(permit.profile, p.id);
        assert_eq!(permit.probe_key, before.probe);
        assert_eq!(permit.graph_digest, before.probe);
        assert_eq!(
            permit.scope,
            PermitScope::Approved(vec!["embedded".into(), "runtime".into()]),
            "runtime entries stay in the approved scope"
        );
        assert!(String::from_utf8(output).unwrap().contains("embedded"));

        let target_two = root.join("entry-target-two.ts");
        fs::write(&target_two, b"export default 'two';\n").unwrap();
        fs::remove_file(&link).unwrap();
        make_link(&link, &target_two);
        let after = keys_for(&p, &link, &runtime);
        assert_ne!(
            after.probe, before.probe,
            "retargeted symlink must change the probe digest"
        );

        let probes = Cell::new(0u32);
        let rechecked = recheck(&p, &after, &permit);
        if rechecked.is_ok() {
            probes.set(probes.get() + 1);
        }
        assert!(
            rechecked.is_err(),
            "changed symlink after approval must invalidate authorization before probe"
        );
        assert_eq!(probes.get(), 0, "invalidated approval runs zero probes");

        let launch = authorize_with(&p, &after, Mode::Launch, |_| {
            panic!("launch must never prompt")
        })
        .unwrap();
        assert_eq!(launch, Decision::Pending);
        assert_eq!(probes.get(), 0);
    }

    #[test]
    fn prompt_escapes_control_characters() {
        let mut output = Vec::new();
        assert!(!prompt_for_probe(
            &["bad\n\x1b[2J".into()],
            &mut &b"n\n"[..],
            &mut output
        ));
        assert!(!output.contains(&0x1b));
    }

    #[test]
    fn refusal() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (p, _link, _runtime, k) = fixture(root);

        let mut output = Vec::new();
        let mut input = Cursor::new(b"\n".to_vec());
        let probes = Cell::new(0u32);
        let decision = authorize_with(&p, &k, Mode::Setup, |entries| {
            prompt_for_probe(entries, &mut input, &mut output)
        })
        .unwrap();
        if matches!(decision, Decision::Approved(_)) {
            probes.set(probes.get() + 1);
        }
        assert_eq!(decision, Decision::Pending);
        assert_eq!(probes.get(), 0, "refusal runs zero probes");

        let prompt = String::from_utf8(output).unwrap();
        assert!(prompt.contains("embedded"));
        assert!(prompt.contains("runtime"));
        let lower = prompt.to_ascii_lowercase();
        assert!(lower.contains("filesystem"));
        assert!(lower.contains("network"));
        assert!(prompt.contains("[y/N]"), "default answer must be no");
        assert!(
            !p.state_root.join(CONSENT_FILE).exists(),
            "refusal must not store an approval"
        );

        let mut output = Vec::new();
        let mut input = Cursor::new(b"no\n".to_vec());
        let decision = authorize_with(&p, &k, Mode::Setup, |entries| {
            prompt_for_probe(entries, &mut input, &mut output)
        })
        .unwrap();
        assert_eq!(decision, Decision::Pending);
        assert!(!p.state_root.join(CONSENT_FILE).exists());
    }

    #[test]
    fn noninteractive_modes_never_prompt() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (p, _link, _runtime, k) = fixture(root);
        for mode in [Mode::Launch, Mode::Mutation, Mode::Daily, Mode::UpdateBun] {
            let decision =
                authorize_with(&p, &k, mode, |_| panic!("{mode:?} must not prompt")).unwrap();
            assert_eq!(
                decision,
                Decision::Pending,
                "{mode:?} leaves candidate pending"
            );
        }
        assert!(!p.state_root.join(CONSENT_FILE).exists());
    }

    #[test]
    fn interactive_modes_prompt() {
        for mode in [Mode::Setup, Mode::Rebuild] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let (p, _link, _runtime, k) = fixture(root);
            let asked = Cell::new(false);
            let decision = authorize_with(&p, &k, mode, |entries| {
                asked.set(true);
                assert_eq!(entries, vec!["embedded".to_string(), "runtime".to_string()]);
                true
            })
            .unwrap();
            assert!(
                asked.get(),
                "{mode:?} must prompt on a controlling terminal"
            );
            let permit = match decision {
                Decision::Approved(permit) => permit,
                other => panic!("expected approval, got {other:?}"),
            };
            assert_eq!(permit.probe_key, k.probe);
            assert_eq!(permit.graph_digest, k.probe);
        }
    }

    #[test]
    fn binding() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (p, _link, _runtime, k) = fixture(root);
        let permit = match authorize_with(&p, &k, Mode::Setup, |_| true).unwrap() {
            Decision::Approved(permit) => permit,
            other => panic!("expected approval, got {other:?}"),
        };

        let reused =
            authorize_with(&p, &k, Mode::Launch, |_| panic!("must reuse consent")).unwrap();
        assert_eq!(reused, Decision::Approved(permit.clone()));
        assert_eq!(recheck(&p, &k, &permit).unwrap(), permit);

        let mut changed_scope = k.clone();
        changed_scope
            .bundle_keys
            .insert("extra".into(), "key".into());
        assert!(
            recheck(&p, &changed_scope, &permit).is_err(),
            "scope change invalidates consent"
        );
        assert_eq!(
            authorize_with(&p, &changed_scope, Mode::Launch, |_| panic!(
                "launch must not prompt"
            ))
            .unwrap(),
            Decision::Pending
        );

        let mut changed_probe = k.clone();
        changed_probe.probe = "c".repeat(64);
        assert!(
            recheck(&p, &changed_probe, &permit).is_err(),
            "probe digest change invalidates consent"
        );
        assert_eq!(
            authorize_with(&p, &changed_probe, Mode::Daily, |_| panic!(
                "daily must not prompt"
            ))
            .unwrap(),
            Decision::Pending
        );

        let mut forged = permit.clone();
        forged.probe_key = changed_probe.probe.clone();
        assert!(recheck(&p, &changed_probe, &forged).is_err());

        let asked = Cell::new(false);
        let rebuilt = authorize_with(&p, &changed_probe, Mode::Rebuild, |_| {
            asked.set(true);
            false
        })
        .unwrap();
        assert!(asked.get(), "changed digest prompts again during rebuild");
        assert_eq!(rebuilt, Decision::Pending);
        assert_eq!(recheck(&p, &k, &permit).unwrap(), permit);
    }
}
