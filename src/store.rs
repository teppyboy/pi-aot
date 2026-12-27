use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::lock::Guard;
use crate::model::{Candidate, Error, Generation, Profile, Result, Snapshot};

const SCHEMA: u32 = 1;
const GENERATIONS_DIR: &str = "generations";
const MANIFEST_FILE: &str = ".pi-aot-generation.json";
const RECORD_FILE: &str = "active.json";
const TMP_PREFIX: &str = ".pi-aot-tmp-";

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    generation: Generation,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActiveRecord {
    schema: u32,
    current: Option<String>,
    previous: Option<String>,
}

fn store_err(op: &str, err: impl fmt::Display) -> Error {
    Error::new("store", format!("{op}: {err}"))
}

fn hex_digest(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn is_lower_hex_64(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn generation_id(c: &Candidate, sums: &BTreeMap<String, String>) -> Result<String> {
    let bytes = serde_json::to_vec(&(&c.keys, &c.snapshot, &c.validation, sums))
        .map_err(|err| store_err("encode generation identity", err))?;
    Ok(hex_digest(&Sha256::digest(bytes)))
}

#[cfg(unix)]
fn set_private_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|err| store_err("set private directory permissions", err))
}

#[cfg(not(unix))]
fn set_private_dir(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn set_private_file(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        .map_err(|err| store_err("set private file permissions", err))
}

#[cfg(not(unix))]
fn set_private_file(_path: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> Result<()> {
    let file = File::open(dir).map_err(|err| store_err("open state directory", err))?;
    file.sync_all()
        .map_err(|err| store_err("sync state directory", err))
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> Result<()> {
    Ok(())
}

fn create_private_file(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(path)
        .map_err(|err| store_err("create private file", err))?;
    set_private_file(path)?;
    Ok(file)
}

fn inspect_existing_root(p: &Profile) -> Result<Option<PathBuf>> {
    if !p.state_root.is_absolute() {
        return Err(Error::new(
            "store",
            "profile state root must be an absolute path",
        ));
    }
    match fs::symlink_metadata(&p.state_root) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(store_err("inspect profile state root", err)),
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(Error::new(
                    "store",
                    "profile state root must not be a symlink",
                ));
            }
            if !metadata.is_dir() {
                return Err(Error::new(
                    "store",
                    "profile state root must be a directory",
                ));
            }
            let root = fs::canonicalize(&p.state_root)
                .map_err(|err| store_err("resolve profile state root", err))?;
            Ok(Some(root))
        }
    }
}

fn ensure_root(p: &Profile) -> Result<PathBuf> {
    if !p.state_root.is_absolute() {
        return Err(Error::new(
            "store",
            "profile state root must be an absolute path",
        ));
    }
    match fs::symlink_metadata(&p.state_root) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(Error::new(
                    "store",
                    "profile state root must not be a symlink",
                ));
            }
            if !metadata.is_dir() {
                return Err(Error::new(
                    "store",
                    "profile state root must be a directory",
                ));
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
                .map_err(|err| store_err("create profile state root", err))?;
        }
        Err(err) => return Err(store_err("inspect profile state root", err)),
    }
    let metadata = fs::symlink_metadata(&p.state_root)
        .map_err(|err| store_err("inspect profile state root", err))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(Error::new(
            "store",
            "profile state root must be a private directory",
        ));
    }
    set_private_dir(&p.state_root)?;
    let root = fs::canonicalize(&p.state_root)
        .map_err(|err| store_err("resolve profile state root", err))?;
    let generations = root.join(GENERATIONS_DIR);
    match fs::symlink_metadata(&generations) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(Error::new(
                    "store",
                    "generations path must be a private directory",
                ));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let mut builder = DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder
                .create(&generations)
                .map_err(|err| store_err("create generations directory", err))?;
            sync_dir(&root)?;
        }
        Err(err) => return Err(store_err("inspect generations directory", err)),
    }
    set_private_dir(&generations)?;
    Ok(root)
}

fn confined_existing(path: &Path, base: &Path, label: &str) -> Result<PathBuf> {
    if !path.is_absolute() {
        return Err(Error::new(
            "store",
            format!("{label} must be an absolute path"),
        ));
    }
    let canonical = fs::canonicalize(path).map_err(|err| store_err(label, err))?;
    if !canonical.starts_with(base) {
        return Err(Error::new(
            "store",
            format!("{label} must stay inside the profile state root"),
        ));
    }
    Ok(canonical)
}

pub(crate) fn relative_key(path: &Path) -> Result<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                let text = part
                    .to_str()
                    .ok_or_else(|| Error::new("store", "generation file path must be UTF-8"))?;
                if text.is_empty() {
                    return Err(Error::new(
                        "store",
                        "generation file name must not be empty",
                    ));
                }
                parts.push(text.to_string());
            }
            _ => {
                return Err(Error::new(
                    "store",
                    format!("generation file path is not relative: {}", path.display()),
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err(Error::new(
            "store",
            "generation file path must not be empty",
        ));
    }
    Ok(parts.join("/"))
}

fn validate_relative_name(name: &str) -> Result<PathBuf> {
    let normalized = relative_key(Path::new(name))?;
    if normalized != name {
        return Err(Error::new(
            "store",
            format!("generation file path is not normalized: {name}"),
        ));
    }
    Ok(PathBuf::from(name))
}

fn profile_matches_file(profile: &Profile, expected: &Profile, root: &Path) -> Result<()> {
    if profile.id != expected.id
        || profile.agent_dir != expected.agent_dir
        || profile.upstream.install_root != expected.upstream.install_root
    {
        return Err(Error::new(
            "store",
            "stored generation profile does not match the profile",
        ));
    }
    if !profile.state_root.is_absolute() {
        return Err(Error::new(
            "store",
            "stored generation state root must be absolute",
        ));
    }
    let canonical = fs::canonicalize(&profile.state_root)
        .map_err(|err| store_err("resolve stored generation state root", err))?;
    if canonical != root {
        return Err(Error::new(
            "store",
            "stored generation state root is not this profile state root",
        ));
    }
    Ok(())
}

fn hash_file(path: &Path) -> Result<String> {
    crate::hashes::digest("store", path, || read_hash(path))
}

fn read_hash(path: &Path) -> Result<String> {
    let mut file = File::open(path).map_err(|err| store_err("open generation file", err))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|err| store_err("read generation file", err))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex_digest(&hasher.finalize()))
}

fn copy_file(source: &Path, destination: &Path, metadata: &fs::Metadata) -> Result<String> {
    let mut input = File::open(source).map_err(|err| store_err("open candidate file", err))?;
    let mut output = create_private_file(destination)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = input
            .read(&mut buffer)
            .map_err(|err| store_err("read candidate file", err))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        output
            .write_all(&buffer[..read])
            .map_err(|err| store_err("write generation file", err))?;
    }
    output
        .sync_all()
        .map_err(|err| store_err("sync generation file", err))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let owner_exec = metadata.permissions().mode() & 0o100;
        fs::set_permissions(destination, fs::Permissions::from_mode(0o600 | owner_exec))
            .map_err(|err| store_err("set generation file permissions", err))?;
    }
    #[cfg(not(unix))]
    let _ = metadata;
    Ok(hex_digest(&hasher.finalize()))
}

fn create_private_subdir(path: &Path) -> Result<()> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .map_err(|err| store_err("create generation subdirectory", err))?;
    set_private_dir(path)
}

fn copy_tree(
    source: &Path,
    destination: &Path,
    prefix: &Path,
    checksums: &mut BTreeMap<String, String>,
) -> Result<()> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(source).map_err(|err| store_err("read candidate stage", err))? {
        entries.push(entry.map_err(|err| store_err("read candidate stage entry", err))?);
    }
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let file_name = entry.file_name();
        if prefix.as_os_str().is_empty() && file_name == MANIFEST_FILE {
            continue;
        }
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path)
            .map_err(|err| store_err("inspect candidate stage entry", err))?;
        if metadata.file_type().is_symlink() {
            return Err(Error::new(
                "store",
                "candidate stage must not contain symlinks",
            ));
        }
        if metadata.is_dir() {
            let child_prefix = prefix.join(&file_name);
            let child_destination = destination.join(&file_name);
            create_private_subdir(&child_destination)?;
            copy_tree(&path, &child_destination, &child_prefix, checksums)?;
        } else if metadata.is_file() {
            let key = relative_key(&prefix.join(&file_name))?;
            let digest = copy_file(&path, &destination.join(&file_name), &metadata)?;
            checksums.insert(key, digest);
        } else {
            return Err(Error::new(
                "store",
                "candidate stage contains an unsupported special file",
            ));
        }
    }
    sync_dir(destination)
}

fn manifest_path(generation_dir: &Path) -> PathBuf {
    generation_dir.join(MANIFEST_FILE)
}

fn read_manifest_bytes(generation_dir: &Path) -> Result<Option<Vec<u8>>> {
    let path = manifest_path(generation_dir);
    match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(store_err("inspect generation manifest", err)),
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(Error::new(
                    "store",
                    "generation manifest must be a regular file",
                ));
            }
            let bytes =
                fs::read(&path).map_err(|err| store_err("read generation manifest", err))?;
            Ok(Some(bytes))
        }
    }
}

fn read_record(root: &Path) -> Result<Option<ActiveRecord>> {
    let path = root.join(RECORD_FILE);
    match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(store_err("inspect active record", err)),
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(Error::new("store", "active record must be a regular file"));
            }
        }
    }
    let bytes = fs::read(&path).map_err(|err| store_err("read active record", err))?;
    let record: ActiveRecord = serde_json::from_slice(&bytes)
        .map_err(|err| Error::new("store", format!("invalid active record: {err}")))?;
    if record.schema != SCHEMA {
        return Err(Error::new("store", "unsupported active record schema"));
    }
    for id in [&record.current, &record.previous].into_iter().flatten() {
        if !is_lower_hex_64(id) {
            return Err(Error::new(
                "store",
                "invalid generation id in active record",
            ));
        }
    }
    Ok(Some(record))
}

fn atomic_write(root: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(root)
        .map_err(|err| store_err("create temporary state file", err))?;
    set_private_file(temp.path())?;
    temp.write_all(bytes)
        .map_err(|err| store_err("write state file", err))?;
    temp.as_file()
        .sync_all()
        .map_err(|err| store_err("sync state file", err))?;
    temp.persist(root.join(name))
        .map_err(|err| store_err("replace state file", err))?;
    sync_dir(root)
}

fn write_record(root: &Path, record: &ActiveRecord) -> Result<()> {
    let bytes = serde_json::to_vec(record)
        .map_err(|err| Error::new("store", format!("encode active record: {err}")))?;
    atomic_write(root, RECORD_FILE, &bytes)
}

fn validate_generation(
    p: &Profile,
    root: &Path,
    generation_dir: &Path,
    id: &str,
    manifest: Manifest,
) -> Result<Generation> {
    if manifest.schema != SCHEMA {
        return Err(Error::new(
            "store",
            "unsupported generation manifest schema",
        ));
    }
    let generation = manifest.generation;
    require_verified(&generation.candidate)?;
    if generation.id != id {
        return Err(Error::new(
            "store",
            "generation id does not match its directory",
        ));
    }
    let dir_canonical = fs::canonicalize(generation_dir)
        .map_err(|err| store_err("resolve generation directory", err))?;
    if !dir_canonical.starts_with(root) {
        return Err(Error::new(
            "store",
            "generation directory escapes the profile state root",
        ));
    }
    profile_matches_file(&generation.candidate.profile, p, root)?;
    if generation.candidate.snapshot.profile != generation.candidate.profile {
        return Err(Error::new(
            "store",
            "generation snapshot profile does not match candidate profile",
        ));
    }
    if generation.candidate.keys.native.is_empty() {
        return Err(Error::new("store", "generation native key is empty"));
    }
    if generation_id(&generation.candidate, &generation.checksums)? != id {
        return Err(Error::new(
            "store",
            "generation native key does not match its id",
        ));
    }

    let stage_canonical = fs::canonicalize(&generation.candidate.stage)
        .map_err(|err| store_err("resolve generation stage", err))?;
    if stage_canonical != dir_canonical {
        return Err(Error::new(
            "store",
            "generation stage is not its immutable directory",
        ));
    }
    let relative_executable = generation
        .candidate
        .executable
        .strip_prefix(&generation.candidate.stage)
        .map_err(|_| Error::new("store", "generation executable is outside its stage"))?;
    let executable_key = relative_key(relative_executable)?;
    let expected_executable = dir_canonical.join(relative_executable);
    let executable_canonical = fs::canonicalize(&generation.candidate.executable)
        .map_err(|err| store_err("resolve generation executable", err))?;
    if executable_canonical != expected_executable {
        return Err(Error::new(
            "store",
            "generation executable escapes its immutable directory",
        ));
    }
    let executable_metadata = fs::symlink_metadata(&expected_executable)
        .map_err(|err| store_err("inspect generation executable", err))?;
    if executable_metadata.file_type().is_symlink() || !executable_metadata.is_file() {
        return Err(Error::new(
            "store",
            "generation executable must be a regular file",
        ));
    }
    if !generation.checksums.contains_key(&executable_key) {
        return Err(Error::new(
            "store",
            "generation manifest does not checksum its executable",
        ));
    }
    for (name, digest) in &generation.checksums {
        let relative = validate_relative_name(name)?;
        if !is_lower_hex_64(digest) {
            return Err(Error::new(
                "store",
                format!("invalid digest format for generation file {name}"),
            ));
        }
        let path = dir_canonical.join(relative);
        let metadata =
            fs::symlink_metadata(&path).map_err(|err| store_err("inspect generation file", err))?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(Error::new(
                "store",
                format!("generation file {name} must be a regular file"),
            ));
        }
        let canonical =
            fs::canonicalize(&path).map_err(|err| store_err("resolve generation file", err))?;
        if canonical != path {
            return Err(Error::new(
                "store",
                format!("generation file {name} escapes its immutable directory"),
            ));
        }
        let actual = hash_file(&canonical)?;
        if actual != *digest {
            return Err(Error::new(
                "store",
                format!("generation digest mismatch for {name}"),
            ));
        }
    }
    Ok(generation)
}

fn load_by_id(p: &Profile, root: &Path, id: &str, missing_ok: bool) -> Result<Option<Generation>> {
    if !is_lower_hex_64(id) {
        return Err(Error::new("store", "invalid generation id"));
    }
    let generation_dir = root.join(GENERATIONS_DIR).join(id);
    match fs::symlink_metadata(&generation_dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return if missing_ok {
                Ok(None)
            } else {
                Err(Error::new(
                    "store",
                    "referenced generation directory is missing",
                ))
            };
        }
        Err(err) => return Err(store_err("inspect generation directory", err)),
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(Error::new(
                    "store",
                    "generation path must be a regular directory",
                ));
            }
        }
    }
    let bytes = match read_manifest_bytes(&generation_dir)? {
        Some(bytes) => bytes,
        None => {
            return if missing_ok {
                Ok(None)
            } else {
                Err(Error::new("store", "referenced generation is incomplete"))
            };
        }
    };
    let manifest: Manifest = serde_json::from_slice(&bytes)
        .map_err(|err| Error::new("store", format!("invalid generation manifest: {err}")))?;
    let generation = validate_generation(p, root, &generation_dir, id, manifest)?;
    Ok(Some(generation))
}

fn admit_generation_at(p: &Profile, root: &Path, c: &Candidate) -> Result<Generation> {
    if c.profile.id != p.id
        || c.profile.agent_dir != p.agent_dir
        || c.profile.upstream != p.upstream
    {
        return Err(Error::new(
            "store",
            "candidate profile does not match the store profile",
        ));
    }
    let candidate_root = fs::canonicalize(&c.profile.state_root)
        .map_err(|err| store_err("resolve candidate state root", err))?;
    if candidate_root != root {
        return Err(Error::new(
            "store",
            "candidate state root does not match the profile state root",
        ));
    }
    if c.snapshot.profile != c.profile {
        return Err(Error::new(
            "store",
            "candidate snapshot profile does not match the candidate profile",
        ));
    }
    if c.keys.native.is_empty() {
        return Err(Error::new(
            "store",
            "candidate native key must not be empty",
        ));
    }
    let stage = confined_existing(&c.stage, root, "candidate stage")?;
    let executable = confined_existing(&c.executable, root, "candidate executable")?;
    if !executable.starts_with(&stage) {
        return Err(Error::new(
            "store",
            "candidate executable must stay inside its stage",
        ));
    }
    let executable_metadata = fs::symlink_metadata(&executable)
        .map_err(|err| store_err("inspect candidate executable", err))?;
    if executable_metadata.file_type().is_symlink() || !executable_metadata.is_file() {
        return Err(Error::new(
            "store",
            "candidate executable must be a regular file",
        ));
    }
    let relative_executable = executable
        .strip_prefix(&stage)
        .map_err(|_| Error::new("store", "candidate executable is outside its stage"))?
        .to_path_buf();
    let executable_key = relative_key(&relative_executable)?;

    let generations = root.join(GENERATIONS_DIR);
    let temp = tempfile::Builder::new()
        .prefix(TMP_PREFIX)
        .tempdir_in(&generations)
        .map_err(|err| store_err("create staging generation directory", err))?;
    set_private_dir(temp.path())?;
    let temp_path = temp.path().to_path_buf();
    let owner = temp_path.join(".staging-owner");
    fs::write(&owner, b"pi-aot-v1").map_err(|err| store_err("mark staging directory", err))?;
    let mut checksums = BTreeMap::new();
    copy_tree(&stage, &temp_path, Path::new(""), &mut checksums)?;
    if !checksums.contains_key(&executable_key) {
        return Err(Error::new(
            "store",
            "candidate executable was not staged into the generation",
        ));
    }
    let id = generation_id(c, &checksums)?;
    let final_dir = generations.join(&id);
    if final_dir
        .try_exists()
        .map_err(|e| store_err("inspect generation", e))?
    {
        return load_by_id(p, root, &id, false)?
            .ok_or_else(|| Error::new("store", "missing generation"));
    }
    let stored_candidate = Candidate {
        profile: c.profile.clone(),
        stage: final_dir.clone(),
        executable: final_dir.join(&relative_executable),
        snapshot: c.snapshot.clone(),
        keys: c.keys.clone(),
        validation: c.validation.clone(),
    };
    let generation = Generation {
        id: id.clone(),
        candidate: stored_candidate,
        checksums,
    };
    let manifest = Manifest {
        schema: SCHEMA,
        generation: generation.clone(),
    };
    let bytes = serde_json::to_vec(&manifest)
        .map_err(|err| Error::new("store", format!("encode generation manifest: {err}")))?;
    let manifest_file_path = manifest_path(&temp_path);
    let mut manifest_file = create_private_file(&manifest_file_path)?;
    manifest_file
        .write_all(&bytes)
        .map_err(|err| store_err("write generation manifest", err))?;
    manifest_file
        .sync_all()
        .map_err(|err| store_err("sync generation manifest", err))?;
    drop(manifest_file);
    fs::remove_file(owner).map_err(|err| store_err("clear staging marker", err))?;
    sync_dir(&temp_path)?;
    let temp_kept = temp.keep();
    if let Err(err) = fs::rename(&temp_kept, &final_dir) {
        let _ = fs::remove_dir_all(&temp_kept);
        return Err(store_err("publish generation directory", err));
    }
    sync_dir(&generations)?;
    Ok(generation)
}

#[cfg(test)]
fn admit_generation(p: &Profile, c: &Candidate) -> Result<Generation> {
    let root = ensure_root(p)?;
    admit_generation_at(p, &root, c)
}

/// Acquire under the install guard and hold through child exit.
pub fn lease(generation: &Generation) -> Result<File> {
    let file = File::open(manifest_path(&generation.candidate.stage))
        .map_err(|err| store_err("open generation lease", err))?;
    fs2::FileExt::lock_shared(&file).map_err(|err| store_err("lease generation", err))?;
    Ok(file)
}

/// Hold every generation exclusively until profile removal finishes.
pub(crate) fn lock_for_removal(root: &Path) -> Result<Vec<File>> {
    let dir = root.join(GENERATIONS_DIR);
    let inspect = |err| store_err("inspect generations for uninstall", err);
    match fs::symlink_metadata(&dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(inspect(err)),
        Ok(meta) if !meta.is_dir() => {
            return Err(Error::new("store", "invalid generations directory"))
        }
        _ => {}
    }
    let mut locks = Vec::new();
    for entry in fs::read_dir(dir).map_err(inspect)? {
        let entry = entry.map_err(inspect)?;
        if !entry.file_type().map_err(inspect)?.is_dir()
            || !is_lower_hex_64(&entry.file_name().to_string_lossy())
        {
            continue;
        }
        let path = manifest_path(&entry.path());
        if !fs::symlink_metadata(&path).map_err(inspect)?.is_file() {
            return Err(Error::new("store", "invalid generation manifest"));
        }
        let file = File::open(path).map_err(inspect)?;
        fs2::FileExt::try_lock_exclusive(&file).map_err(|err| {
            store_err("cannot uninstall; close active Pi sessions and retry", err)
        })?;
        locks.push(file);
    }
    Ok(locks)
}

fn prune_generations(root: &Path, keep: &BTreeSet<String>) {
    let generations = root.join(GENERATIONS_DIR);
    let entries = match fs::read_dir(&generations) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let name = match entry.file_name().into_string() {
            Ok(name) => name,
            Err(_) => continue,
        };
        if !(is_lower_hex_64(&name) || name.starts_with(TMP_PREFIX)) || keep.contains(&name) {
            continue;
        }
        let path = entry.path();
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            continue;
        }
        // The install guard serializes staging. An interrupted copy may have no manifest yet.
        if name.starts_with(TMP_PREFIX) {
            let owner = path.join(".staging-owner");
            if fs::symlink_metadata(&owner).is_ok_and(|m| m.is_file() && m.len() == 9)
                && fs::read(owner).is_ok_and(|bytes| bytes == b"pi-aot-v1")
            {
                let _ = fs::remove_dir_all(&path);
                continue;
            }
        }
        let Ok(file) = File::open(manifest_path(&path)) else {
            continue;
        };
        if fs2::FileExt::try_lock_exclusive(&file).is_err() {
            continue;
        }
        let Ok(Some(bytes)) = read_manifest_bytes(&path) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_slice::<Manifest>(&bytes) else {
            continue;
        };
        if manifest.schema != SCHEMA
            || (!name.starts_with(TMP_PREFIX) && manifest.generation.id != name)
        {
            continue;
        }
        let _ = fs::remove_dir_all(&path);
    }
    let _ = sync_dir(&generations);
}

pub fn lookup(p: &Profile, key: &str) -> Result<Option<Generation>> {
    if key.is_empty() {
        return Err(Error::new("store", "lookup key must not be empty"));
    }
    let root = match inspect_existing_root(p)? {
        Some(root) => root,
        None => return Ok(None),
    };
    let generations = root.join(GENERATIONS_DIR);
    match fs::symlink_metadata(&generations) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(store_err("inspect generations directory", err)),
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(Error::new(
                    "store",
                    "generations path must be a private directory",
                ));
            }
        }
    }
    let mut ids = Vec::new();
    if let Some(record) = read_record(&root)? {
        ids.extend(record.current);
        ids.extend(record.previous);
    }
    for entry in fs::read_dir(&generations).map_err(|e| store_err("list generations", e))? {
        let entry = entry.map_err(|e| store_err("read generation", e))?;
        let id = entry.file_name().to_string_lossy().into_owned();
        if is_lower_hex_64(&id) && !ids.contains(&id) {
            ids.push(id);
        }
    }
    for id in ids {
        let path = generations.join(&id);
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let Some(bytes) = read_manifest_bytes(&path)? else {
            continue;
        };
        let manifest: Manifest =
            serde_json::from_slice(&bytes).map_err(|err| store_err("read manifest", err))?;
        if manifest.generation.candidate.keys.native == key {
            return validate_generation(p, &root, &path, &id, manifest).map(Some);
        }
    }
    Ok(None)
}

fn require_verified(c: &Candidate) -> Result<()> {
    if !c.validation.trusted_smoke || c.validation.verdict != Some(crate::model::Verdict::Verified)
    {
        return Err(Error::new("store", "candidate validation incomplete"));
    }
    Ok(())
}

pub fn publish(_g: &Guard, c: &Candidate, s: &Snapshot) -> Result<()> {
    require_verified(c)?;
    if c.profile != s.profile {
        return Err(Error::new(
            "store",
            "candidate profile does not match the snapshot profile",
        ));
    }
    if c.snapshot != *s {
        return Err(Error::new("store", "candidate snapshot is stale"));
    }
    if c.snapshot.profile != c.profile {
        return Err(Error::new(
            "store",
            "candidate snapshot profile does not match the candidate profile",
        ));
    }
    let p = &c.profile;
    let root = ensure_root(p)?;
    let old = read_record(&root)?;
    let generation = admit_generation_at(p, &root, c)?;
    let old_current = old.as_ref().and_then(|record| record.current.clone());
    let old_previous = old.as_ref().and_then(|record| record.previous.clone());
    let previous = if old_current.as_deref() == Some(generation.id.as_str()) {
        old_previous.filter(|id| load_by_id(p, &root, id, false).ok().flatten().is_some())
    } else {
        old_current.filter(|id| load_by_id(p, &root, id, false).ok().flatten().is_some())
    };
    let record = ActiveRecord {
        schema: SCHEMA,
        current: Some(generation.id.clone()),
        previous,
    };
    write_record(&root, &record)?;
    crate::shim::refresh_direct(p, &generation)?;
    let mut keep = BTreeSet::new();
    if let Some(id) = &record.current {
        keep.insert(id.clone());
    }
    if let Some(id) = &record.previous {
        keep.insert(id.clone());
    }
    prune_generations(&root, &keep);
    Ok(())
}

pub fn current(p: &Profile) -> Result<Option<Generation>> {
    let root = match inspect_existing_root(p)? {
        Some(root) => root,
        None => return Ok(None),
    };
    let record = match read_record(&root)? {
        Some(record) => record,
        None => return Ok(None),
    };
    match record.current {
        Some(id) => load_by_id(p, &root, &id, false),
        None => Ok(None),
    }
}

pub fn previous(p: &Profile) -> Result<Option<Generation>> {
    let root = match inspect_existing_root(p)? {
        Some(root) => root,
        None => return Ok(None),
    };
    let record = match read_record(&root)? {
        Some(record) => record,
        None => return Ok(None),
    };
    match record.previous {
        Some(id) => load_by_id(p, &root, &id, false),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;

    use crate::lock;
    use crate::model::{
        Compiler, Keys, Profile, Snapshot, Target, Upstream, ValidationRecord, Verdict,
    };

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

    fn test_snapshot(p: &Profile, compiler: &Path, pi_digest: &str) -> Snapshot {
        Snapshot {
            profile: p.clone(),
            target: Target {
                os: "linux".to_string(),
                arch: "x64".to_string(),
                abi: "gnu".to_string(),
            },
            compiler: Compiler {
                path: compiler.to_path_buf(),
                revision: "rev-1".to_string(),
                digest: "digest-1".to_string(),
            },
            pi_digest: pi_digest.to_string(),
            adapter_version: "1".to_string(),
            config_digest: "cfg".to_string(),
            entries: Vec::new(),
            watched_paths: Vec::new(),
            install_epoch: 0,
        }
    }

    fn make_candidate(
        p: &Profile,
        stage: &Path,
        bytes: &[u8],
        snapshot: &Snapshot,
        key: &str,
    ) -> Candidate {
        fs::create_dir_all(stage).unwrap();
        let executable = stage.join("pi");
        fs::write(&executable, bytes).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(stage.join("asset.txt"), format!("asset-{key}")).unwrap();
        Candidate {
            profile: p.clone(),
            stage: stage.to_path_buf(),
            executable,
            snapshot: snapshot.clone(),
            keys: Keys {
                bundle_keys: BTreeMap::new(),
                exclusions: BTreeMap::new(),
                native: key.to_string(),
                probe: format!("probe-{key}"),
            },
            validation: ValidationRecord {
                trusted_smoke: true,
                permit: None,
                verdict: Some(Verdict::Verified),
            },
        }
    }

    #[test]
    fn crash() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let p = test_profile(root);
        let guard = lock::acquire(&root.join("install-state")).unwrap();
        let compiler = root.join("compiler/bun");
        let s = test_snapshot(&p, &compiler, "pi-a");

        let c_a = make_candidate(
            &p,
            &p.state_root.join("stage-a"),
            b"binary-v1",
            &s,
            "native-a",
        );
        publish(&guard, &c_a, &s).unwrap();
        let current_a = current(&p)
            .unwrap()
            .expect("published generation is current");
        assert_eq!(current_a.candidate.keys.native, "native-a");
        assert_eq!(
            fs::read(&current_a.candidate.executable).unwrap(),
            b"binary-v1"
        );
        assert_eq!(
            fs::read(current_a.candidate.stage.join("asset.txt")).unwrap(),
            b"asset-native-a"
        );
        assert!(previous(&p).unwrap().is_none());
        assert_eq!(lookup(&p, "native-a").unwrap().unwrap().id, current_a.id);
        assert!(lookup(&p, "missing-key").unwrap().is_none());

        // Interrupted pointer swap: generation B is complete, its pointer write is
        // only a partial temporary file, so active.json still names A.
        let c_b = make_candidate(
            &p,
            &p.state_root.join("stage-b"),
            b"binary-v2",
            &s,
            "native-b",
        );
        let gen_b = admit_generation(&p, &c_b).unwrap();
        fs::write(
            p.state_root.join("active.json.tmp"),
            b"{\"schema\":1,\"current\":\"truncated",
        )
        .unwrap();
        fs::create_dir_all(p.state_root.join("generations/.pi-aot-tmp-interrupted")).unwrap();
        assert_eq!(current(&p).unwrap().unwrap().id, current_a.id);
        assert_eq!(
            fs::read(&current(&p).unwrap().unwrap().candidate.executable).unwrap(),
            b"binary-v1"
        );
        assert!(previous(&p).unwrap().is_none());
        assert_eq!(lookup(&p, "native-a").unwrap().unwrap().id, current_a.id);
        assert_eq!(lookup(&p, "native-b").unwrap().unwrap().id, gen_b.id);

        let interrupted = p.state_root.join("generations/.pi-aot-tmp-interrupted");
        fs::write(interrupted.join(".staging-owner"), b"pi-aot-v1").unwrap();
        let foreign = p.state_root.join("generations/.pi-aot-tmp-foreign");
        fs::create_dir(&foreign).unwrap();
        publish(&guard, &c_a, &s).unwrap();
        assert!(!interrupted.exists());
        assert!(foreign.exists());

        let mut updated = current_a.candidate.clone();
        updated.keys.probe.push_str("-changed");
        updated.snapshot.config_digest.push_str("-changed");
        publish(&guard, &updated, &updated.snapshot).unwrap();
        let refreshed = current(&p).unwrap().unwrap();
        assert_ne!(refreshed.id, current_a.id);
        assert_eq!(refreshed.candidate.snapshot, updated.snapshot);
        assert_eq!(lookup(&p, "native-a").unwrap().unwrap().id, refreshed.id);
        assert_eq!(previous(&p).unwrap().unwrap().id, current_a.id);
        let current_a = refreshed;
        // A corrupt hit is rejected rather than returned or silently replaced.
        fs::write(&current_a.candidate.executable, b"tampered").unwrap();
        assert!(lookup(&p, "native-a").is_err());
        assert!(current(&p).is_err());
    }

    #[test]
    fn retention_permissions_and_confinement() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let p = test_profile(root);
        let guard = lock::acquire(&root.join("install-state")).unwrap();
        let compilers = p.state_root.join("compilers");
        fs::create_dir_all(&compilers).unwrap();
        let compiler_a = compilers.join("bun-a");
        let compiler_b = compilers.join("bun-b");
        let compiler_c = compilers.join("bun-c");
        for path in [&compiler_a, &compiler_b, &compiler_c] {
            fs::write(path, b"compiler-bytes").unwrap();
        }

        let s_a = test_snapshot(&p, &compiler_a, "pi-a");
        let c_a = make_candidate(
            &p,
            &p.state_root.join("stage-a"),
            b"bin-a",
            &s_a,
            "native-a",
        );
        let mut unverified = c_a.clone();
        unverified.validation.verdict = None;
        assert!(publish(&guard, &unverified, &s_a).is_err());
        let mut stale = s_a.clone();
        stale.pi_digest = "stale".to_string();
        assert!(publish(&guard, &c_a, &stale).is_err());
        assert!(current(&p).unwrap().is_none());

        publish(&guard, &c_a, &s_a).unwrap();
        let gen_a = current(&p).unwrap().unwrap();

        let s_b = test_snapshot(&p, &compiler_b, "pi-b");
        let c_b = make_candidate(
            &p,
            &p.state_root.join("stage-b"),
            b"bin-b",
            &s_b,
            "native-b",
        );
        publish(&guard, &c_b, &s_b).unwrap();
        let gen_b = current(&p).unwrap().unwrap();
        assert_eq!(gen_b.candidate.keys.native, "native-b");
        assert_eq!(previous(&p).unwrap().unwrap().id, gen_a.id);
        assert_eq!(lookup(&p, "native-a").unwrap().unwrap().id, gen_a.id);

        let s_c = test_snapshot(&p, &compiler_c, "pi-c");
        let c_c = make_candidate(
            &p,
            &p.state_root.join("stage-c"),
            b"bin-c",
            &s_c,
            "native-c",
        );
        let held = super::lease(&gen_a).unwrap();
        assert!(super::lock_for_removal(&p.state_root).is_err());
        publish(&guard, &c_c, &s_c).unwrap();
        assert!(gen_a.candidate.stage.exists());
        drop(held);
        assert!(super::lock_for_removal(&p.state_root).is_ok());
        publish(&guard, &c_c, &s_c).unwrap();
        let gen_c = current(&p).unwrap().unwrap();
        assert_eq!(gen_c.candidate.keys.native, "native-c");
        assert_eq!(previous(&p).unwrap().unwrap().id, gen_b.id);
        assert_eq!(gen_c.candidate.snapshot.compiler.path, compiler_c);
        assert_eq!(
            previous(&p)
                .unwrap()
                .unwrap()
                .candidate
                .snapshot
                .compiler
                .path,
            compiler_b
        );
        assert!(lookup(&p, "native-a").unwrap().is_none());
        for path in [&compiler_a, &compiler_b, &compiler_c] {
            assert!(path.exists(), "compiler file must survive pruning");
        }

        let foreign = p.state_root.join("foreign.txt");
        fs::write(&foreign, b"keep").unwrap();
        fs::write(p.state_root.join("generations/foreign.txt"), b"keep").unwrap();
        assert!(foreign.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir_mode = fs::symlink_metadata(&gen_c.candidate.stage)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            let file_mode = fs::symlink_metadata(&gen_c.candidate.executable)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
            assert_eq!(file_mode, 0o700);
        }

        // A manifest whose executable path escapes its immutable generation
        // directory must not be trusted on reuse.
        let manifest_path = gen_c.candidate.stage.join(".pi-aot-generation.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest["generation"]["candidate"]["executable"] = serde_json::json!("/tmp/outside-pi");
        fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert!(current(&p).is_err());
        assert!(lookup(&p, "native-c").is_err());
    }
}
