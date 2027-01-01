//! Resolution of the official Pi installation outside the pi-aot shim.
//!
//! Synthetic managed layout used by tests:
//! `<root>/current-version` holds the active version.
//! `<root>/releases/<version>/node_modules/@earendil-works/pi-coding-agent/package.json`
//! and `<root>/releases/<version>/node_modules/.bin/pi` hold the release.
//! `<root>/bin/pi` is the optional stable official launcher.
//! PATH entries inside `<state_root>/bin` (the shim) are skipped.
//! Wrappers are inspected as text only. No shell text is evaluated.
//! An executable with no readable Pi package layout resolves as opaque
//! passthrough with `package_root: None` and version `unknown`.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::model::{Env, Error, Result, Upstream};

const PI_PACKAGE: &str = "@earendil-works/pi-coding-agent";
const MAX_SYMLINKS: usize = 40;
const MAX_WRAPPER_DEPTH: usize = 16;
#[cfg(windows)]
const LAUNCHERS: &[&str] = &["pi.exe", "pi.cmd", "pi.bat", "pi"];
#[cfg(not(windows))]
const LAUNCHERS: &[&str] = &["pi", "pi.exe", "pi.cmd", "pi.bat"];

pub fn resolve(env: &Env, explicit: Option<&Path>) -> Result<Upstream> {
    let upstream = resolve_inner(env, explicit)?;
    if is_shim_path(&upstream.executable, env) {
        return Err(Error::new(
            "resolve",
            "recursive shim alias; recovery: select official Pi",
        ));
    }
    Ok(upstream)
}

fn resolve_inner(env: &Env, explicit: Option<&Path>) -> Result<Upstream> {
    if let Some(path) = explicit {
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else {
            env.cwd.join(path)
        };
        if is_shim_path(&abs, env) {
            return Err(Error::new(
                "resolve",
                format!(
                    "refusing Pi resolution inside the pi-aot shim at {}; recovery: pass the official Pi executable or managed install root",
                    abs.display()
                ),
            ));
        }
        let meta = fs::metadata(&abs).map_err(|err| {
            if err.kind() == io::ErrorKind::NotFound {
                Error::new(
                    "resolve",
                    format!(
                        "explicit Pi path {} does not exist; recovery: pass the official Pi executable or managed install root",
                        abs.display()
                    ),
                )
            } else {
                io_error(&abs, err)
            }
        })?;
        if meta.is_dir() {
            return resolve_explicit_dir(&abs, env);
        }
        return resolve_candidate(&abs, env);
    }

    let mut found: Option<Upstream> = None;
    for dir in std::env::split_paths(&env.path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let dir_path = if dir.is_absolute() {
            dir
        } else {
            env.cwd.join(dir)
        };
        if is_shim_path(&dir_path, env) {
            continue;
        }
        for name in LAUNCHERS {
            let candidate = dir_path.join(name);
            match fs::symlink_metadata(&candidate) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(io_error(&candidate, err)),
                Ok(_) => {}
            }
            let meta = fs::metadata(&candidate).map_err(|err| io_error(&candidate, err))?;
            if !meta.is_file() {
                continue;
            }
            let up = resolve_candidate(&candidate, env)?;
            match &found {
                None => found = Some(up),
                Some(prev) if prev.install_root == up.install_root => {}
                Some(prev) => {
                    return Err(Error::new(
                        "resolve",
                        format!(
                            "ambiguous Pi ownership on PATH: {} and {}; recovery: keep one official Pi installation or pass --upstream explicitly",
                            prev.install_root.display(),
                            up.install_root.display()
                        ),
                    ));
                }
            }
            break;
        }
    }

    found.ok_or_else(|| {
        Error::new(
            "resolve",
            "no official Pi found on PATH outside the pi-aot shim; recovery: install Pi with its official installer, put its bin directory on PATH, or pass --upstream <path> during setup",
        )
    })
}

fn resolve_explicit_dir(dir: &Path, env: &Env) -> Result<Upstream> {
    let canonical = fs::canonicalize(dir).map_err(|err| io_error(dir, err))?;
    if canonical.join("current-version").is_file() && canonical.join("releases").is_dir() {
        let owner = resolve_managed_owner(&canonical)?;
        if let Some(cmd) = managed_cmd(&canonical) {
            return Ok(upstream_from_owner(owner, cmd));
        }
        let stable_wrapper = existing_file_wrapper(&canonical.join("bin").join("pi"))?;
        let root_wrapper = existing_file_wrapper(&canonical.join("pi"))?;
        let executable = stable_wrapper
            .or(root_wrapper)
            .or_else(|| owner.release_bin.clone())
            .ok_or_else(|| {
                Error::new(
                    "resolve",
                    format!(
                        "managed Pi root {} has no executable; recovery: reinstall Pi or run `pi update`",
                        canonical.display()
                    ),
                )
            })?;
        return Ok(upstream_from_owner(owner, executable));
    }
    if canonical.join("package.json").is_file() {
        if let Some(info) = read_pi_package(&canonical)? {
            let executable = package_executable(&info)?;
            return Ok(upstream_from_owner(owner_from_package(info), executable));
        }
    }
    for name in LAUNCHERS {
        let candidate = canonical.join(name);
        if candidate.is_file() {
            return resolve_candidate(&candidate, env);
        }
    }
    Err(Error::new(
        "resolve",
        format!(
            "explicit Pi path {} is not a managed install, Pi package, or executable; recovery: pass the official Pi executable or managed install root",
            canonical.display()
        ),
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PackageInfo {
    root: PathBuf,
    version: String,
    bin: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Owner {
    install_root: PathBuf,
    package_root: PathBuf,
    version: String,
    release_bin: Option<PathBuf>,
}

fn owner_from_package(info: PackageInfo) -> Owner {
    Owner {
        install_root: info.root.clone(),
        package_root: info.root,
        version: info.version,
        release_bin: None,
    }
}

fn upstream_from_owner(owner: Owner, executable: PathBuf) -> Upstream {
    Upstream {
        install_root: owner.install_root,
        executable,
        package_root: Some(owner.package_root),
        version: owner.version,
    }
}

fn resolve_candidate(path: &Path, env: &Env) -> Result<Upstream> {
    let canonical = follow(path)?;
    if is_shim_path(&canonical, env) {
        return Err(Error::new(
            "resolve",
            "recursive shim alias; recovery: select official Pi",
        ));
    }
    let meta = fs::metadata(&canonical).map_err(|err| io_error(&canonical, err))?;
    if !meta.is_file() {
        return Err(Error::new(
            "resolve",
            format!(
                "Pi candidate {} is not an executable file; recovery: pass the official Pi executable or managed install root",
                canonical.display()
            ),
        ));
    }

    if let Some((root, cmd)) = launcher_install(&canonical) {
        let owner = resolve_managed_owner(&root)?;
        return Ok(upstream_from_owner(owner, cmd));
    }
    if let Some(stable) = managed_root_from_path(&canonical) {
        let owner = resolve_managed_owner(&stable)?;
        let executable = if canonical.starts_with(owner.install_root.join("releases")) {
            owner
                .release_bin
                .clone()
                .unwrap_or_else(|| canonical.clone())
        } else {
            path.to_path_buf()
        };
        return Ok(upstream_from_owner(owner, executable));
    }

    if let Some(owner) = package_owner_from_ancestors(&canonical)? {
        return Ok(upstream_from_owner(owner, path.to_path_buf()));
    }

    if is_script(&canonical)? || (cfg!(windows) && canonical.ends_with("pi.cmd")) {
        let mut visited = BTreeSet::new();
        let owners = inspect_wrapper(&canonical, &mut visited, 0)?;
        if let Some(owner) = unique_owner(owners, &canonical)? {
            return Ok(upstream_from_owner(owner, path.to_path_buf()));
        }
    }

    Ok(Upstream {
        install_root: canonical
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| canonical.clone()),
        executable: path.to_path_buf(),
        package_root: None,
        version: "unknown".to_string(),
    })
}

fn launcher_install(path: &Path) -> Option<(PathBuf, PathBuf)> {
    let bin = path.parent()?;
    if !bin.ends_with("bin") || !matches!(path.file_name()?.to_str()?, "pi" | "pi.cmd" | "pi.ps1") {
        return None;
    }
    let root = bin.parent()?.join("install");
    let launcher = managed_cmd(&root).or_else(|| {
        // On Unix the public pi symlink can point to bin/pi beside install/.
        if !cfg!(any(unix, test)) || !path.ends_with("pi") {
            return None;
        }
        recorded_launcher(&root, path)
    })?;
    Some((root, launcher))
}

// The Windows installer puts its launchers beside install/, not inside it.
fn managed_cmd(root: &Path) -> Option<PathBuf> {
    if !cfg!(any(windows, test)) || !root.ends_with("install") {
        return None;
    }
    let bin = root.parent()?.join("bin");
    let cmd = bin.join("pi.cmd");
    if !cmd.is_file() || !bin.join("pi-launcher.js").is_file() {
        return None;
    }
    recorded_launcher(root, &cmd)
}

fn recorded_launcher(root: &Path, launcher: &Path) -> Option<PathBuf> {
    let bytes = fs::read(root.join("managed-install.json")).ok()?;
    let marker: serde_json::Value =
        serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes)).ok()?;
    if marker["kind"] != "pi-managed-install"
        || marker["schemaVersion"] != 1
        || marker["layout"] != "releases-v1"
    {
        return None;
    }
    let entry = &marker["entrypoint"];
    let recorded = Path::new(entry["path"].as_str()?);
    if entry["type"] != "script"
        || !recorded.is_absolute()
        || fs::canonicalize(recorded).ok()? != fs::canonicalize(launcher).ok()?
    {
        return None;
    }
    Some(recorded.to_path_buf())
}

fn resolve_managed_owner(stable: &Path) -> Result<Owner> {
    let stable = fs::canonicalize(stable).map_err(|err| io_error(stable, err))?;
    let version_file = stable.join("current-version");
    let version = validate_version(
        &fs::read_to_string(&version_file).map_err(|err| io_error(&version_file, err))?,
    )?;
    let release_dir = stable.join("releases").join(&version);
    if !release_dir.is_dir() {
        return Err(Error::new(
            "resolve",
            format!(
                "managed Pi release {} for version {} is missing; recovery: reinstall Pi or run `pi update`",
                release_dir.display(),
                version
            ),
        ));
    }
    let package_dir = release_dir.join("node_modules").join(PI_PACKAGE);
    let info = read_pi_package(&package_dir)?.ok_or_else(|| {
        Error::new(
            "resolve",
            format!(
                "managed Pi package metadata is missing under {}; recovery: reinstall Pi or run `pi update`",
                package_dir.display()
            ),
        )
    })?;
    if info.version != version {
        return Err(Error::new(
            "resolve",
            format!(
                "managed Pi package version {} does not match current-version {} under {}; recovery: reinstall Pi or run `pi update`",
                info.version,
                version,
                stable.display()
            ),
        ));
    }
    let bin = release_bin(&release_dir, &info)?;
    Ok(Owner {
        install_root: stable,
        package_root: info.root,
        version,
        release_bin: Some(bin),
    })
}

fn release_bin(release: &Path, info: &PackageInfo) -> Result<PathBuf> {
    let bin = release.join("node_modules").join(".bin");
    for name in LAUNCHERS {
        if let Some(found) = existing_file_wrapper(&bin.join(name))? {
            return Ok(found);
        }
    }
    if let Some(rel) = &info.bin {
        let candidate = info.root.join(rel);
        if let Some(found) = existing_file_wrapper(&candidate)? {
            return Ok(found);
        }
    }
    Err(Error::new(
        "resolve",
        format!(
            "managed Pi executable is missing under {}; recovery: reinstall Pi or run `pi update`",
            release.display()
        ),
    ))
}

fn package_executable(info: &PackageInfo) -> Result<PathBuf> {
    if let Some(rel) = &info.bin {
        let candidate = info.root.join(rel);
        if let Some(found) = existing_file_wrapper(&candidate)? {
            return Ok(found);
        }
    }
    for rel in ["dist/bun/cli.js", "dist/cli.js"] {
        let candidate = info.root.join(rel);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(Error::new(
        "resolve",
        format!(
            "Pi package at {} has no runnable executable; recovery: reinstall Pi",
            info.root.display()
        ),
    ))
}

fn validate_version(raw: &str) -> Result<String> {
    let version = raw.trim();
    let valid = !version.is_empty()
        && version != "."
        && version != ".."
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-'));
    if !valid {
        return Err(Error::new(
            "resolve",
            format!("invalid managed Pi version {version:?}; recovery: reinstall Pi"),
        ));
    }
    Ok(version.to_string())
}

fn read_pi_package(dir: &Path) -> Result<Option<PackageInfo>> {
    let manifest = dir.join("package.json");
    let bytes = match fs::read(&manifest) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(io_error(&manifest, err)),
    };
    parse_package_manifest(dir, &manifest, &bytes, true)
}

fn parse_package_manifest(
    dir: &Path,
    manifest: &Path,
    bytes: &[u8],
    malformed_is_error: bool,
) -> Result<Option<PackageInfo>> {
    let value: serde_json::Value = match serde_json::from_slice(bytes) {
        Ok(value) => value,
        Err(_err) if !malformed_is_error => return Ok(None),
        Err(err) => {
            return Err(Error::new(
                "resolve",
                format!(
                    "invalid Pi package metadata at {}: {err}; recovery: reinstall Pi",
                    manifest.display()
                ),
            ))
        }
    };
    if value.get("name").and_then(|v| v.as_str()) != Some(PI_PACKAGE) {
        return Ok(None);
    }
    let version = value
        .get("version")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if version.is_empty() {
        return Err(Error::new(
            "resolve",
            format!(
                "Pi package metadata at {} has no version; recovery: reinstall Pi",
                manifest.display()
            ),
        ));
    }
    let bin = match value.get("bin") {
        Some(serde_json::Value::String(value)) => Some(value.clone()),
        Some(serde_json::Value::Object(map)) => {
            map.get("pi").and_then(|v| v.as_str()).map(str::to_string)
        }
        _ => None,
    };
    let root = fs::canonicalize(dir).map_err(|err| io_error(dir, err))?;
    Ok(Some(PackageInfo {
        root,
        version: version.to_string(),
        bin,
    }))
}

fn is_pi_package_dir(dir: &Path) -> bool {
    let mut comps = dir.components().rev();
    let name = comps.next().and_then(|c| c.as_os_str().to_str());
    let scope = comps.next().and_then(|c| c.as_os_str().to_str());
    name == Some("pi-coding-agent") && scope == Some("@earendil-works")
}

fn package_owner_from_ancestors(path: &Path) -> Result<Option<Owner>> {
    for dir in path.ancestors().skip(1) {
        let manifest = dir.join("package.json");
        if !manifest.is_file() {
            continue;
        }
        let bytes = fs::read(&manifest).map_err(|err| io_error(&manifest, err))?;
        let strict = is_pi_package_dir(dir);
        if let Some(info) = parse_package_manifest(dir, &manifest, &bytes, strict)? {
            return Ok(Some(owner_from_package(info)));
        }
    }
    Ok(None)
}

fn managed_root_from_path(path: &Path) -> Option<PathBuf> {
    for ancestor in path.ancestors() {
        if ancestor.join("current-version").is_file() && ancestor.join("releases").is_dir() {
            return Some(ancestor.to_path_buf());
        }
        if ancestor.file_name()? == "node_modules" {
            let releases = ancestor.parent()?.parent()?;
            if releases.file_name()? == "releases" {
                return Some(releases.parent()?.to_path_buf());
            }
        }
    }
    None
}

fn inspect_wrapper(
    wrapper: &Path,
    visited: &mut BTreeSet<PathBuf>,
    depth: usize,
) -> Result<Vec<Owner>> {
    if depth > MAX_WRAPPER_DEPTH {
        return Err(Error::new(
            "resolve",
            format!(
                "Pi wrapper recursion is too deep at {}; recovery: pass --upstream explicitly",
                wrapper.display()
            ),
        ));
    }
    if !visited.insert(wrapper.to_path_buf()) {
        return Err(Error::new(
            "resolve",
            format!(
                "recursive Pi wrapper at {}; recovery: remove the recursive wrapper or pass --upstream explicitly",
                wrapper.display()
            ),
        ));
    }

    let mut owners = Vec::new();
    for ancestor in wrapper.ancestors().skip(1) {
        if ancestor.join("current-version").is_file() && ancestor.join("releases").is_dir() {
            owners.push(resolve_managed_owner(ancestor)?);
            break;
        }
    }
    if let Some(dir) = wrapper.parent() {
        let candidates = [
            dir.join("node_modules").join(PI_PACKAGE),
            dir.join("..").join("node_modules").join(PI_PACKAGE),
            dir.join("..")
                .join("lib")
                .join("node_modules")
                .join(PI_PACKAGE),
        ];
        for candidate in candidates {
            if candidate.join("package.json").is_file() {
                if let Some(info) = read_pi_package(&candidate)? {
                    owners.push(owner_from_package(info));
                }
            }
        }
    }

    let text = read_script_text(wrapper)?;
    for token in wrapper_tokens(&text) {
        let Some(candidate) = literal_wrapper_path(&token, wrapper) else {
            continue;
        };
        if fs::symlink_metadata(&candidate).is_err() {
            continue;
        }
        let Ok(canonical) = follow(&candidate) else {
            continue;
        };
        if canonical.is_dir() {
            if canonical.join("current-version").is_file() && canonical.join("releases").is_dir() {
                owners.push(resolve_managed_owner(&canonical)?);
            } else if canonical.join("package.json").is_file() {
                if let Some(info) = read_pi_package(&canonical)? {
                    owners.push(owner_from_package(info));
                }
            }
            continue;
        }
        if !canonical.is_file() {
            continue;
        }
        if canonical.file_name().and_then(|n| n.to_str()) == Some("package.json") {
            if let Some(parent) = canonical.parent() {
                if let Some(info) = read_pi_package(parent)? {
                    owners.push(owner_from_package(info));
                }
            }
            continue;
        }
        if let Some(stable) = managed_root_from_path(&canonical) {
            owners.push(resolve_managed_owner(&stable)?);
            continue;
        }
        if let Some(owner) = package_owner_from_ancestors(&canonical)? {
            owners.push(owner);
            continue;
        }
        if is_script(&canonical)? {
            owners.extend(inspect_wrapper(&canonical, visited, depth + 1)?);
        }
    }
    Ok(owners)
}

fn unique_owner(mut owners: Vec<Owner>, context: &Path) -> Result<Option<Owner>> {
    let mut seen = BTreeSet::new();
    owners.retain(|owner| seen.insert((owner.install_root.clone(), owner.package_root.clone())));
    match owners.len() {
        0 => Ok(None),
        1 => Ok(owners.pop()),
        _ => {
            let mut roots: Vec<String> = owners
                .iter()
                .map(|owner| owner.install_root.display().to_string())
                .collect();
            roots.sort();
            Err(Error::new(
                "resolve",
                format!(
                    "ambiguous Pi ownership while inspecting {}: {}; recovery: pass --upstream explicitly",
                    context.display(),
                    roots.join(", ")
                ),
            ))
        }
    }
}

fn is_script(path: &Path) -> Result<bool> {
    use std::io::Read;
    let mut file = fs::File::open(path).map_err(|err| io_error(path, err))?;
    let mut head = [0u8; 2];
    let read = file.read(&mut head).map_err(|err| io_error(path, err))?;
    Ok(read == 2 && &head == b"#!")
}

fn read_script_text(path: &Path) -> Result<String> {
    use std::io::Read;
    let file = fs::File::open(path).map_err(|err| io_error(path, err))?;
    let mut buf = Vec::new();
    file.take(64 * 1024)
        .read_to_end(&mut buf)
        .map_err(|err| io_error(path, err))?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn wrapper_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if index == 0 && line.starts_with("#!") {
            continue;
        }
        let mut current = String::new();
        let mut single = false;
        let mut double = false;
        for ch in line.chars() {
            match ch {
                '\'' if !double => single = !single,
                '"' if !single => double = !double,
                '#' if !single && !double && current.is_empty() => break,
                c if !single
                    && !double
                    && (c.is_whitespace()
                        || matches!(c, ';' | '|' | '&' | '(' | ')' | '<' | '>')) =>
                {
                    if !current.is_empty() {
                        tokens.push(std::mem::take(&mut current));
                    }
                }
                c => current.push(c),
            }
        }
        if !current.is_empty() {
            tokens.push(current);
        }
    }
    tokens
}

fn literal_wrapper_path(token: &str, wrapper: &Path) -> Option<PathBuf> {
    let mut raw = token.trim_matches(|c| c == ',' || c == ':');
    if let Some((lhs, rhs)) = raw.split_once('=') {
        let assignment =
            !lhs.is_empty() && lhs.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if assignment && !rhs.is_empty() {
            raw = rhs;
        }
    }
    if raw.is_empty() || raw.starts_with('-') {
        return None;
    }
    if raw.chars().any(|c| {
        matches!(
            c,
            '$' | '`' | '*' | '?' | '[' | ']' | '{' | '}' | '!' | '~' | '\\'
        )
    }) {
        return None;
    }
    let pathlike = raw.contains('/')
        || raw.starts_with('.')
        || raw.ends_with(".js")
        || raw.ends_with(".mjs")
        || raw.ends_with(".cjs")
        || raw.ends_with("current-version")
        || raw.ends_with("package.json");
    if !pathlike {
        return None;
    }
    let path = Path::new(raw);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        wrapper
            .parent()
            .unwrap_or_else(|| Path::new("/"))
            .join(path)
    };
    Some(lexical_normalize(&joined))
}

fn existing_file_wrapper(path: &Path) -> Result<Option<PathBuf>> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            let target = follow(path)?;
            if target.is_file() {
                Ok(Some(path.to_path_buf()))
            } else {
                Ok(None)
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(io_error(path, err)),
    }
}

fn follow(path: &Path) -> Result<PathBuf> {
    let mut current = lexical_normalize(path);
    let mut seen = BTreeSet::new();
    for _ in 0..MAX_SYMLINKS {
        if !seen.insert(current.clone()) {
            return Err(Error::new(
                "resolve",
                format!(
                    "symlink loop at {}; recovery: fix or remove the link",
                    current.display()
                ),
            ));
        }
        let meta = fs::symlink_metadata(&current).map_err(|err| io_error(&current, err))?;
        if !meta.file_type().is_symlink() {
            return fs::canonicalize(&current).map_err(|err| io_error(&current, err));
        }
        let target = fs::read_link(&current).map_err(|err| io_error(&current, err))?;
        let next = if target.is_absolute() {
            target
        } else {
            current
                .parent()
                .unwrap_or_else(|| Path::new("/"))
                .join(target)
        };
        current = lexical_normalize(&next);
    }
    Err(Error::new(
        "resolve",
        format!(
            "too many symlink levels resolving {}; recovery: fix or remove the link",
            path.display()
        ),
    ))
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut rooted = false;
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => {
                out.push(comp.as_os_str());
                rooted = true;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !rooted {
                    out.push("..");
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

fn canonical_or_normalized(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| lexical_normalize(path))
}

fn is_shim_path(path: &Path, env: &Env) -> bool {
    let shim = canonical_or_normalized(&env.state_root.join("bin"));
    let candidate = canonical_or_normalized(path);
    // Canonicalizing a direct shim (or an alias to it) lands in a generation.
    lexical_normalize(path).starts_with(lexical_normalize(&env.state_root.join("bin")))
        || candidate.starts_with(&shim)
        || candidate.starts_with(canonical_or_normalized(&env.state_root.join("profiles")))
}

fn io_error(path: &Path, err: io::Error) -> Error {
    #[cfg(unix)]
    let looped = err.raw_os_error() == Some(libc::ELOOP);
    #[cfg(not(unix))]
    let looped = false;
    let looped = looped
        || err
            .to_string()
            .to_ascii_lowercase()
            .contains("too many levels of symbolic links");
    if looped {
        return Error::new(
            "resolve",
            format!(
                "symlink loop while resolving {}; recovery: fix or remove the link",
                path.display()
            ),
        );
    }
    if err.kind() == io::ErrorKind::NotFound {
        return Error::new(
            "resolve",
            format!(
                "Pi path {} is missing or a broken symlink; recovery: reinstall Pi or restore the official pi command",
                path.display()
            ),
        );
    }
    Error::new(
        "resolve",
        format!("cannot inspect {}: {err}", path.display()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Env;
    use std::fs;
    use std::path::{Path, PathBuf};
    use tempfile::tempdir;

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

    fn env(home: &Path, state_root: &Path, entries: &[&Path]) -> Env {
        let path = std::env::join_paths(entries.iter().map(|p| p.to_path_buf())).unwrap();
        Env {
            argv0: "pi".into(),
            cwd: home.to_path_buf(),
            path,
            home: Some(home.to_path_buf()),
            agent_override: None,
            state_root: state_root.to_path_buf(),
        }
    }

    #[test]
    fn unix_managed_launcher_selects_setup_profile() {
        let tmp = tempdir().unwrap();
        let home = tmp.path();
        let agent = home.join(".pi/agent");
        let root = agent.join("install");
        let launcher = agent.join("bin/pi");
        managed(&root, "1.12.0");
        fs::remove_file(root.join("bin/pi")).unwrap();
        write(&launcher, b"#!/bin/sh\nexec node launcher.js\n");
        #[cfg(unix)]
        let bin = {
            let bin = home.join(".local/bin");
            fs::create_dir_all(&bin).unwrap();
            std::os::unix::fs::symlink(&launcher, bin.join("pi")).unwrap();
            bin
        };
        #[cfg(not(unix))]
        let bin = agent.join("bin");
        let env = env(home, &home.join("state"), &[&bin]);
        let marker = root.join("managed-install.json");
        let record = |path: &Path| {
            write(
                &marker,
                serde_json::json!({"kind":"pi-managed-install","schemaVersion":1,
                "layout":"releases-v1","entrypoint":{"type":"script","path":path}})
                .to_string()
                .as_bytes(),
            );
        };
        let other = home.join("other/pi");
        write(&other, b"#!/bin/sh\n");
        record(&other);
        assert!(resolve(&env, None).unwrap().package_root.is_none());
        record(&bin.join("pi"));
        let setup = resolve(&env, Some(&root)).unwrap();
        let status = resolve(&env, None).unwrap();
        assert_eq!(status.install_root, setup.install_root);
        assert_eq!(status.package_root, setup.package_root);
        assert_eq!(status.version, "1.12.0");
        assert_eq!(
            crate::profile::select(&env, &status, &[]).unwrap().id,
            crate::profile::select(&env, &setup, &[]).unwrap().id
        );
    }

    #[test]
    fn windows_managed_launcher() {
        let tmp = tempdir().unwrap();
        let home = tmp.path();
        let agent = home.join("Pi agent");
        let bin = agent.join("bin");
        let root = agent.join("install");
        let package = managed(&root, "1.10.0");
        fs::remove_file(root.join("bin/pi")).unwrap();
        let cmd = bin.join("pi.cmd");
        write(&cmd, br#"@node "%~dp0pi-launcher.js" %*"#);
        write(&bin.join("pi-launcher.js"), b"// test fixture");
        write(
            &bin.join("pi"),
            b"#!/bin/sh\nexec node \"$basedir/pi-launcher.js\"\n",
        );
        let env = env(home, &home.join("state"), &[&bin]);
        assert!(resolve(&env, Some(&cmd)).unwrap().package_root.is_none());
        write(
            &root.join("managed-install.json"),
            serde_json::json!({"kind":"pi-managed-install","schemaVersion":1,"layout":"releases-v1",
              "entrypoint":{"type":"script","path":cmd}}).to_string().as_bytes(),
        );
        for path in [None, Some(cmd.as_path()), Some(root.as_path())] {
            let up = resolve(&env, path).unwrap();
            assert_eq!(up.package_root, Some(fs::canonicalize(&package).unwrap()));
            assert_eq!(up.install_root, fs::canonicalize(&root).unwrap());
            if cfg!(windows) {
                assert_eq!(
                    fs::canonicalize(up.executable).unwrap(),
                    fs::canonicalize(&cmd).unwrap()
                );
            }
        }
        write(&root.join("managed-install.json"), br#"{"kind":"pi-managed-install","schemaVersion":1,"layout":"releases-v1","entrypoint":{"type":"script","path":"relative.cmd"}}"#);
        assert!(resolve(&env, Some(&cmd)).unwrap().package_root.is_none());
    }

    #[test]
    fn cycle() {
        let tmp = tempdir().unwrap();
        let home = tmp.path().join("home");
        let state = home.join(".local/share/pi-aot");
        let shim = state.join("bin");
        write(&shim.join("pi"), b"#!/bin/sh\n# pi-aot shim\n");

        let install = home.join(".pi/agent/install");
        let pkg_110 = managed(&install, "1.10.0");
        let e = env(&home, &state, &[&shim, &install.join("bin")]);

        let up = resolve(&e, None).unwrap();
        assert_eq!(up.version, "1.10.0");
        assert_eq!(up.install_root, fs::canonicalize(&install).unwrap());
        assert_eq!(up.package_root, Some(fs::canonicalize(&pkg_110).unwrap()));
        assert_eq!(
            up.executable,
            fs::canonicalize(install.join("bin/pi")).unwrap()
        );
        assert_ne!(up.executable, fs::canonicalize(shim.join("pi")).unwrap());

        let pkg_111 = release(&install, "1.11.0");
        write(&install.join("current-version"), b"1.11.0\n");
        let next = resolve(&e, None).unwrap();
        assert_eq!(next.version, "1.11.0");
        assert_eq!(next.install_root, up.install_root);
        assert_eq!(next.package_root, Some(fs::canonicalize(&pkg_111).unwrap()));

        #[cfg(unix)]
        {
            let loop_dir = tmp.path().join("loop-bin");
            fs::create_dir_all(&loop_dir).unwrap();
            std::os::unix::fs::symlink("pi", loop_dir.join("pi")).unwrap();
            let loop_env = env(&home, &state, &[&shim, &loop_dir]);
            let err = resolve(&loop_env, None).unwrap_err();
            assert!(
                err.cause.to_ascii_lowercase().contains("loop"),
                "unexpected error: {err}"
            );
        }

        let other = home.join("other-install");
        managed(&other, "1.10.0");
        let ambiguous_env = env(
            &home,
            &state,
            &[&shim, &install.join("bin"), &other.join("bin")],
        );
        let err = resolve(&ambiguous_env, None).unwrap_err();
        assert!(
            err.cause.to_ascii_lowercase().contains("ambiguous"),
            "unexpected error: {err}"
        );

        let opaque_dir = tmp.path().join("opaque-bin");
        write(&opaque_dir.join("pi"), b"\x7fELF opaque standalone");
        let opaque_env = env(&home, &state, &[&shim, &opaque_dir]);
        let opaque = resolve(&opaque_env, None).unwrap();
        assert_eq!(opaque.package_root, None);
        assert_eq!(opaque.version, "unknown");
        assert_eq!(
            opaque.executable,
            fs::canonicalize(opaque_dir.join("pi")).unwrap()
        );
        assert_eq!(opaque.install_root, fs::canonicalize(&opaque_dir).unwrap());

        let missing_env = env(&home, &state, &[&shim]);
        let err = resolve(&missing_env, None).unwrap_err();
        assert!(err.cause.contains("recovery"), "unexpected error: {err}");
    }

    #[test]
    fn release_path_tracks_current_version() {
        let tmp = tempdir().unwrap();
        let home = tmp.path().join("home");
        let state = home.join(".local/share/pi-aot");
        let shim = state.join("bin");
        write(&shim.join("pi"), b"#!/bin/sh\n# shim\n");
        let install = home.join(".pi/agent/install");
        managed(&install, "1.10.0");
        let path_110 = install.join("releases/1.10.0/node_modules/.bin");
        let e = env(&home, &state, &[&shim, &path_110]);

        let first = resolve(&e, None).unwrap();
        assert_eq!(first.version, "1.10.0");
        assert_eq!(first.executable, path_110.join("pi"));

        release(&install, "1.11.0");
        write(&install.join("current-version"), b"1.11.0\n");
        let second = resolve(&e, None).unwrap();
        assert_eq!(second.version, "1.11.0");
        assert_eq!(second.install_root, first.install_root);
        assert_eq!(
            second.executable,
            install.join("releases/1.11.0/node_modules/.bin/pi")
        );
    }

    #[cfg(unix)]
    #[test]
    fn aliases_and_missing_marker() {
        use std::os::unix::fs::symlink;
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let state = root.join("state");
        let shim = state.join("bin/pi");
        let generation = state.join("profiles/p/generations/g/pi");
        write(&generation, b"shim");
        fs::create_dir_all(shim.parent().unwrap()).unwrap();
        symlink(&generation, &shim).unwrap();
        let bin = root.join("alias-bin");
        fs::create_dir(&bin).unwrap();
        let alias = bin.join("pi");
        symlink(&shim, &alias).unwrap();
        let e = env(root, &state, &[&bin]);
        assert!(resolve(&e, None).is_err());
        fs::remove_file(&alias).unwrap();
        let install = root.join("managed");
        managed(&install, "1.10.0");
        symlink(install.join("bin/pi"), &alias).unwrap();
        assert_eq!(resolve(&e, None).unwrap().executable, alias);
        fs::remove_file(install.join("current-version")).unwrap();
        let release = install.join("releases/1.10.0/node_modules/.bin");
        assert!(resolve(&env(root, &state, &[&release]), None).is_err());
    }

    #[test]
    fn wrapper_is_text_only() {
        let tmp = tempdir().unwrap();
        let home = tmp.path().join("home");
        let state = home.join(".local/share/pi-aot");
        let shim = state.join("bin");
        write(&shim.join("pi"), b"#!/bin/sh\n# shim\n");

        let prefix = tmp.path().join("npm-prefix");
        let pkg = prefix.join("lib/node_modules/@earendil-works/pi-coding-agent");
        write(
            &pkg.join("package.json"),
            b"{\"name\":\"@earendil-works/pi-coding-agent\",\"version\":\"2.3.4\"}",
        );
        write(&pkg.join("dist/cli.js"), b"#!/usr/bin/env node\n");
        let marker = tmp.path().join("evaluated");
        let wrapper = format!(
            "#!/bin/sh\nbasedir=$(dirname \"$0\")\ntouch {}\nexec node \"$basedir/../lib/node_modules/@earendil-works/pi-coding-agent/dist/cli.js\" \"$@\"\n",
            marker.display()
        );
        let bin = prefix.join("bin/pi");
        write(&bin, wrapper.as_bytes());

        let e = env(&home, &state, &[&shim, &prefix.join("bin")]);
        let up = resolve(&e, None).unwrap();
        assert_eq!(up.version, "2.3.4");
        assert_eq!(up.package_root, Some(fs::canonicalize(&pkg).unwrap()));
        assert_eq!(up.executable, fs::canonicalize(&bin).unwrap());
        assert!(!marker.exists(), "wrapper text was evaluated");
    }

    #[test]
    fn wrapper_recursion_is_rejected() {
        let tmp = tempdir().unwrap();
        let home = tmp.path().join("home");
        let state = home.join(".local/share/pi-aot");
        let shim = state.join("bin");
        write(&shim.join("pi"), b"#!/bin/sh\n# shim\n");
        let bin_dir = tmp.path().join("recursive-bin");
        write(&bin_dir.join("pi"), b"#!/bin/sh\nexec ./pi \"$@\"\n");
        let e = env(&home, &state, &[&shim, &bin_dir]);
        let err = resolve(&e, None).unwrap_err();
        assert!(
            err.cause.to_ascii_lowercase().contains("recursive"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn explicit_selection_and_recovery() {
        let tmp = tempdir().unwrap();
        let home = tmp.path().join("home");
        let state = home.join(".local/share/pi-aot");
        let shim = state.join("bin");
        write(&shim.join("pi"), b"#!/bin/sh\n# shim\n");
        let install = home.join(".pi/agent/install");
        let pkg = managed(&install, "1.10.0");
        let e = env(&home, &state, &[&shim]);

        let up = resolve(&e, Some(&install.join("bin/pi"))).unwrap();
        assert_eq!(up.install_root, fs::canonicalize(&install).unwrap());
        assert_eq!(up.package_root, Some(fs::canonicalize(&pkg).unwrap()));
        assert_eq!(up.version, "1.10.0");

        let by_root = resolve(&e, Some(&install)).unwrap();
        assert_eq!(by_root.install_root, up.install_root);
        assert_eq!(by_root.version, up.version);

        let missing = tmp.path().join("missing-pi");
        let err = resolve(&e, Some(&missing)).unwrap_err();
        assert!(err.cause.contains("recovery"), "unexpected error: {err}");

        let shim_err = resolve(&e, Some(&shim.join("pi"))).unwrap_err();
        assert!(
            shim_err.cause.contains("recovery"),
            "unexpected error: {shim_err}"
        );
    }
}
