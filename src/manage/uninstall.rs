//! Remove only recognized profile outputs while enrollment and leases protect retries.
use super::{io_err, manage_err};
use crate::cli::view::{Report, Section, Tone};
use crate::{
    lock::acquire,
    model::{Outcome, Profile, Result},
    profile::install_state_root,
    registry, scheduler, shim, store,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

fn owned_profile_state(p: &Profile, global: &Path) -> Result<Option<PathBuf>> {
    let profiles = global.join("profiles");
    match fs::symlink_metadata(&profiles) {
        Ok(meta) if !meta.is_dir() => return Err(manage_err("invalid profiles directory")),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(io_err(&profiles, e)),
        _ => {}
    }
    let expected = profiles.join(&p.id);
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

fn entries(dir: &Path) -> Result<Vec<fs::DirEntry>> {
    fs::read_dir(dir)
        .and_then(Iterator::collect)
        .map_err(|e| io_err(dir, e))
}

fn remove_file(path: &Path) -> Result<()> {
    fs::remove_file(path).map_err(|e| io_err(path, e))
}

fn remove_dir(path: &Path) -> Result<()> {
    fs::remove_dir(path).map_err(|e| io_err(path, e))
}

// Only traverse real directories. Never use a path from a manifest for deletion.
fn remove_outputs(
    root: &Path,
    dir: &Path,
    marker: &Path,
    owned: &impl Fn(&Path) -> bool,
) -> Result<()> {
    for entry in entries(dir)? {
        let path = entry.path();
        if path == marker {
            continue;
        }
        let kind = entry.file_type().map_err(|e| io_err(&path, e))?;
        if kind.is_dir() {
            remove_outputs(root, &path, marker, owned)?;
            remove_dir(&path)?;
        } else if kind.is_file() && owned(path.strip_prefix(root).unwrap()) {
            remove_file(&path)?;
        } else {
            return Err(manage_err(
                "unrecognized profile content; move it aside and retry",
            ));
        }
    }
    Ok(())
}

fn is_cache_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

type Manifests = std::collections::BTreeMap<PathBuf, crate::model::Generation>;

/// Files a bundle manifest claims. Schema 1 (up to 0.1.5) described one extension per cache.
fn bundle_outputs(data: &serde_json::Value) -> Option<Vec<&Path>> {
    let mut outputs = Vec::new();
    match data["schema"].as_u64()? {
        1 => {
            for item in std::iter::once(&data["bundle"]).chain(data["chunks"].as_array()?) {
                outputs.push(Path::new(item["path"].as_str()?));
            }
        }
        2 => {
            for entry in data["entries"].as_array()? {
                for item in std::iter::once(&entry["bundle"]).chain(entry["chunks"].as_array()?) {
                    outputs.push(Path::new(item.as_str()?));
                }
            }
        }
        _ => return None,
    }
    Some(outputs)
}

fn remove_cache(dir: &Path, manifests: &Manifests) -> Result<()> {
    let generations = dir.ends_with("generations");
    for entry in entries(dir)? {
        let path = entry.path();
        let name = entry.file_name();
        let id = name.to_string_lossy();
        if !entry.file_type().map_err(|e| io_err(&path, e))?.is_dir() || !is_cache_id(&id) {
            return Err(manage_err(
                "unrecognized cache entry; move it aside and retry",
            ));
        }
        if entries(&path)?.is_empty() {
            remove_dir(&path)?;
            continue;
        }
        let marker = path.join(if generations {
            ".pi-aot-generation.json"
        } else {
            ".manifest.json"
        });
        if !fs::symlink_metadata(&marker).is_ok_and(|m| m.is_file()) {
            return Err(manage_err("missing cache ownership manifest"));
        }
        let invalid = || manage_err("invalid cache ownership manifest");
        if generations {
            let sums = &manifests.get(&path).ok_or_else(invalid)?.checksums;
            remove_outputs(&path, &path, &marker, &|rel| {
                store::relative_key(rel).is_ok_and(|key| sums.contains_key(&key))
            })?;
        } else {
            let data: serde_json::Value =
                serde_json::from_slice(&fs::read(&marker).map_err(|e| io_err(&marker, e))?)
                    .map_err(|_| invalid())?;
            let outputs = bundle_outputs(&data).ok_or_else(invalid)?;
            remove_outputs(&path, &path, &marker, &|rel| {
                outputs.contains(&path.join(rel).as_path())
            })?;
        }
        // Keep the lease/ownership file until all payload files are gone.
        remove_file(&marker)?;
        remove_dir(&path)?;
    }
    remove_dir(dir)
}

// The adapter copies dist from Pi, generates a fixed worker set and publishes out.
fn staged_file(rel: &Path, p: &Profile, manifests: &Manifests) -> bool {
    let upstream = |name: &Path| {
        p.upstream
            .package_root
            .as_ref()
            .is_some_and(|root| root.join(name).is_file())
    };
    if rel.starts_with("dist") {
        return rel == Path::new("dist/bun/cli.js")
            || rel == Path::new("dist/bun/PI_AOT_DIRECT_BOOTSTRAP_V1.js")
            || upstream(rel);
    }
    if let Ok(out) = rel.strip_prefix("out") {
        let Ok(key) = store::relative_key(out) else {
            return false;
        };
        return manifests.values().any(|g| g.checksums.contains_key(&key))
            || matches!(
                key.as_str(),
                "pi" | "pi.exe" | "package.json" | "quickjs.wasm" | "photon_rs_bg.wasm"
            )
            || (matches!(key.as_str(), "README.md" | "CHANGELOG.md")
                || out.starts_with("docs")
                || out.starts_with("examples"))
                && upstream(out)
            || (out.starts_with("assets")
                || (out.parent() == Some(Path::new("theme")) && key.ends_with(".json")))
                && upstream(&Path::new("dist/modes/interactive").join(out))
            || out.starts_with("export-html") && upstream(&Path::new("dist/core").join(out));
    }
    matches!(
        store::relative_key(rel).as_deref(),
        Ok("src/utils/image-resize-worker.ts"
            | "src/extensions/codemode/worker.ts"
            | "src/utils/image-resize-core.js"
            | "src/utils/exif-orientation.js"
            | "src/utils/photon.js")
    )
}

fn remove_state(state: &Path, p: &Profile, manifests: &Manifests) -> Result<()> {
    for entry in entries(state)? {
        let path = entry.path();
        let kind = entry.file_type().map_err(|e| io_err(&path, e))?;
        match entry.file_name().to_str() {
            Some(
                "active.json"
                | "compiler.json"
                | "consent.json"
                | "direct.json"
                | "exclusions.json"
                | crate::hashes::FILE
                | "pending.json"
                | "pending-compiler.json"
                | "rollback-hold.json",
            ) if kind.is_file() => remove_file(&path)?,
            Some("generations" | "bundles") if kind.is_dir() => remove_cache(&path, manifests)?,
            Some("stage" | "stage-retry") if kind.is_dir() => {
                if !entries(&path)?.is_empty() {
                    let marker = path.join(".pi-aot-stage");
                    if !fs::symlink_metadata(&marker).is_ok_and(|m| m.is_file())
                        || !fs::read(&marker).is_ok_and(|b| b == b"pi-aot-v1")
                    {
                        return Err(manage_err("unrecognized stage; move it aside and retry"));
                    }
                    for child in entries(&path)? {
                        let file = child.path();
                        let ty = child.file_type().map_err(|e| io_err(&file, e))?;
                        match child.file_name().to_str() {
                            Some(".pi-aot-stage") => (),
                            Some("package.json") if ty.is_file() => remove_file(&file)?,
                            // The adapter links staged dependencies to the upstream installation.
                            Some("node_modules") if ty.is_symlink() => {
                                #[cfg(windows)]
                                remove_dir(&file)?;
                                #[cfg(not(windows))]
                                remove_file(&file)?;
                            }
                            Some("dist" | "src" | "out") if ty.is_dir() => {
                                remove_outputs(&path, &file, &marker, &|rel| {
                                    staged_file(rel, p, manifests)
                                })?;
                                remove_dir(&file)?;
                            }
                            _ => {
                                return Err(manage_err(
                                    "unrecognized stage content; move it aside and retry",
                                ))
                            }
                        }
                    }
                    remove_file(&marker)?;
                }
                remove_dir(&path)?;
            }
            _ => {
                return Err(manage_err(
                    "unrecognized profile content; move it aside and retry",
                ))
            }
        }
    }
    remove_dir(state)
}

pub(super) fn remove(p: &Profile) -> Result<Outcome> {
    let _guard = acquire(&install_state_root(p))?;
    let global = registry::state_root()?;
    if !registry::enrolled(&global, p)? {
        return Err(manage_err("refusing to remove an unregistered profile"));
    }
    let state = owned_profile_state(p, &global)?;
    // Windows locks prevent reading the manifest via another handle. Inspect it
    // under the install guard before acquiring every exclusive lease.
    let mut manifests = Manifests::new();
    if let Some(root) = &state {
        let generations = root.join("generations");
        if fs::symlink_metadata(&generations).is_ok_and(|m| m.is_dir()) {
            for entry in entries(&generations)? {
                let path = entry.path();
                if entry.file_type().map_err(|e| io_err(&path, e))?.is_dir()
                    && is_cache_id(&entry.file_name().to_string_lossy())
                {
                    if entries(&path)?.is_empty() {
                        // Interrupted after unlinking the lease, before rmdir.
                        remove_dir(&path)?;
                        continue;
                    }
                    let marker = path.join(".pi-aot-generation.json");
                    let invalid = || manage_err("invalid generation ownership manifest");
                    if !fs::symlink_metadata(&marker).is_ok_and(|m| m.is_file()) {
                        return Err(invalid());
                    }
                    #[derive(serde::Deserialize)]
                    struct Manifest {
                        schema: u32,
                        generation: crate::model::Generation,
                    }
                    let record: Manifest =
                        serde_json::from_slice(&fs::read(&marker).map_err(|e| io_err(&marker, e))?)
                            .map_err(|_| invalid())?;
                    if record.schema != 1
                        || entry.file_name() != record.generation.id.as_str()
                        || record.generation.candidate.profile.id != p.id
                    {
                        return Err(invalid());
                    }
                    manifests.insert(path, record.generation);
                }
            }
        }
    }
    let _leases = state.as_deref().map(store::lock_for_removal).transpose()?;
    let remaining = registry::remaining_profiles(&global, p)?;
    if !remaining.is_empty() {
        shim::select_direct(&global, &remaining)?;
    }
    let mut shim_done = None;
    registry::remove_with(p, |last| {
        if last {
            scheduler::configure(&global, false)?;
            shim_done = Some(shim::remove_locked(&global, &shim::UserPath::current())?);
        }
        if let Some(state) = &state {
            remove_state(state, p, &manifests)?;
        }
        Ok(())
    })?;
    let mut report = Report::new("Pi AOT uninstall", "Your Pi installation is unchanged.");
    report.hint = "Remove the pi-aot program with its installer.".into();
    report.sections.push(
        Section::new(Tone::Good, "Profile removed").field("Profile", p.agent_dir.to_string_lossy()),
    );
    report
        .sections
        .extend(shim_done.iter().flat_map(crate::cli::shim::removed));
    report.print();
    Ok(Outcome::Exit(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bundle_caches_of_both_schemas() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("bundles");
        let cache = |digit: &str, schema: u32| {
            let cache = dir.join(digit.repeat(64));
            fs::create_dir_all(&cache).unwrap();
            let (bundle, chunk) = (cache.join("one.js"), cache.join("chunk.js"));
            fs::write(&bundle, "").unwrap();
            fs::write(&chunk, "").unwrap();
            let manifest = if schema == 1 {
                json!({"schema": 1, "bundle": {"path": bundle}, "chunks": [{"path": chunk}]})
            } else {
                json!({"schema": schema, "entries": [{"bundle": bundle, "chunks": [chunk]}]})
            };
            fs::write(cache.join(".manifest.json"), manifest.to_string()).unwrap();
            cache
        };
        cache("1", 1);
        let foreign = cache("2", 2).join("notes.txt");
        fs::write(&foreign, "mine").unwrap();
        assert!(remove_cache(&dir, &Manifests::new()).is_err());
        assert_eq!(fs::read(&foreign).unwrap(), b"mine");

        fs::remove_file(&foreign).unwrap();
        remove_cache(&dir, &Manifests::new()).unwrap();
        assert!(!dir.exists());

        cache("3", 3);
        assert!(remove_cache(&dir, &Manifests::new()).is_err());
        assert!(dir.join("3".repeat(64)).join("one.js").exists());
    }
}
