//! Optional user `pi` shim deployed under `<PI_AOT_HOME>/bin`.
//!
//! Print PATH instructions instead of mutating user shell profiles.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::model::{Error, Generation, Profile, Result};

const DIRECT: bool = cfg!(all(target_os = "linux", target_arch = "x86_64"));
const OWNER: &str = ".pi-aot-link.json";

#[derive(serde::Serialize, serde::Deserialize)]
struct LinkOwner {
    manager: PathBuf,
    target: PathBuf,
    previous: Option<PathBuf>,
}

fn manager() -> Result<PathBuf> {
    std::env::current_exe().map_err(|e| Error::new("shim", e.to_string()))
}

fn write_json(path: &Path, value: &impl serde::Serialize) -> Result<()> {
    let mut staged =
        tempfile::NamedTempFile::new_in(path.parent().unwrap()).map_err(|e| io_error(path, e))?;
    serde_json::to_writer(&mut staged, value).map_err(|e| Error::new("shim", e.to_string()))?;
    staged.as_file().sync_all().map_err(|e| io_error(path, e))?;
    staged.persist(path).map_err(|e| io_error(path, e.error))?;
    Ok(())
}

fn link_owner(marker: &Path) -> Option<LinkOwner> {
    if !fs::symlink_metadata(marker).ok()?.is_file() {
        return None;
    }
    let owner: LinkOwner = serde_json::from_slice(&fs::read(marker).ok()?).ok()?;
    (owner.manager == manager().ok()?).then_some(owner)
}

fn owned_link(file: &Path) -> Option<PathBuf> {
    if !DIRECT {
        return None;
    }
    let target = fs::read_link(file).ok()?;
    let owner = link_owner(&file.with_file_name(OWNER))?;
    (owner.target == target || owner.previous.as_ref() == Some(&target)).then_some(target)
}

fn eligible(adapter: &str, executable: &Path) -> bool {
    use std::io::Read;
    let mut header = [0; 20];
    DIRECT
        && adapter == crate::observe::ADAPTER_VERSION
        && fs::File::open(executable)
            .and_then(|mut f| f.read_exact(&mut header))
            .is_ok()
        && header.starts_with(b"\x7fELF\x02\x01")
        && header[18..] == [62, 0]
}

pub fn refresh_direct(p: &Profile, generation: &Generation) -> Result<()> {
    let exe = manager()?;
    let manager_path = exe
        .to_str()
        .ok_or_else(|| Error::new("shim", "non-UTF8 launcher path"))?;
    write_json(
        &p.state_root.join("direct.json"),
        &serde_json::json!({"schema": 1, "current": generation.id, "manager": manager_path}),
    )?;
    if let Some(profiles) = p.state_root.parent().filter(|d| d.ends_with("profiles")) {
        if let Some(root) = profiles.parent().filter(|_| DIRECT) {
            retarget(
                root,
                eligible(
                    &generation.candidate.snapshot.adapter_version,
                    &generation.candidate.executable,
                )
                .then_some(&generation.candidate.executable),
            )?;
        }
    }
    Ok(())
}

pub(crate) fn select_direct(root: &Path, profiles: &[Profile]) -> Result<()> {
    if !DIRECT {
        return Ok(());
    }
    for p in profiles {
        if !crate::registry::enrolled(root, p)? {
            continue;
        }
        let Ok(Some(g)) = crate::store::current(p) else {
            continue;
        };
        let exe = &g.candidate.executable;
        if !eligible(&g.candidate.snapshot.adapter_version, exe) {
            continue;
        }
        // Do expensive generation verification outside the registry lock.
        let _guard = crate::lock::acquire_registry(root)?;
        if !crate::registry::enrolled(root, p)? {
            continue;
        }
        let sidecar = fs::read(p.state_root.join("direct.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
        let manager = manager()?;
        if sidecar.is_some_and(|s| {
            s["schema"] == 1
                && s["current"] == g.id
                && s["manager"].as_str().map(Path::new) == Some(&manager)
        }) {
            return replace_owned(root, Some(exe));
        }
    }
    retarget(root, None)
}

pub(crate) fn detach(root: &Path, p: &Profile) -> Result<()> {
    let file = shim_file(&checked_bin(root)?);
    if owned_link(&file).is_some_and(|target| target.starts_with(&p.state_root)) {
        replace_owned(root, None)?;
    }
    Ok(())
}

fn retarget(root: &Path, target: Option<&Path>) -> Result<()> {
    let _guard = crate::lock::acquire_registry(root)?;
    replace_owned(root, target)
}

fn replace_owned(root: &Path, target: Option<&Path>) -> Result<()> {
    let bin = checked_bin(root)?;
    let file = shim_file(&bin);
    let previous = owned_link(&file);
    if previous.is_none()
        && !(file.is_file()
            && !file.is_symlink()
            && is_owned(&fs::read(&file).map_err(|e| io_error(&file, e))?))
    {
        return Ok(());
    }
    if previous.as_deref() == target {
        return Ok(());
    }
    let marker = bin.join(OWNER);
    let temp = tempfile::tempdir_in(&bin).map_err(|e| io_error(&bin, e))?;
    let staged = shim_file(temp.path());
    if let Some(target) = target {
        if previous.is_none()
            && fs::symlink_metadata(&marker).is_ok()
            && link_owner(&marker).is_none()
        {
            return Err(Error::new("shim", "foreign link ownership record"));
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, &staged).map_err(|e| io_error(&file, e))?;
        // Either link remains identifiable if interrupted between the two renames.
        write_json(
            &marker,
            &LinkOwner {
                manager: manager()?,
                target: target.to_owned(),
                previous,
            },
        )?;
    } else {
        deploy_shim(temp.path(), &staged)?;
    }
    fs::rename(staged, &file).map_err(|e| io_error(&file, e))?;
    if target.is_none() {
        fs::remove_file(&marker).map_err(|e| io_error(&marker, e))?;
    }
    Ok(())
}

pub const MARKER: &str = "pi-aot shim";
fn shim_body() -> Result<String> {
    let exe = manager()?;
    let path = exe
        .to_str()
        .ok_or_else(|| Error::new("shim", "non-UTF8 launcher path"))?;
    if cfg!(windows) {
        if path.contains(['%', '!', '\r', '\n', '"']) {
            return Err(Error::new("shim", "unsafe launcher path for cmd"));
        }
        Ok(format!(
            "@echo off\r\nrem {MARKER}\r\n\"{path}\" run -- %*\r\n"
        ))
    } else {
        let quoted = path.replace('\'', "'\\''");
        Ok(format!(
            "#!/bin/sh\n# {MARKER}\nexec '{quoted}' run -- \"$@\"\n"
        ))
    }
}

fn checked_bin(root: &Path) -> Result<PathBuf> {
    let bin = root.join("bin");
    for dir in [root, &bin] {
        match fs::symlink_metadata(dir) {
            Ok(meta) if !meta.is_dir() => {
                return Err(Error::new("shim", "foreign or symlinked shim directory"))
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(io_error(dir, e)),
            _ => {}
        }
    }
    Ok(bin)
}

pub fn set_shim(root: &Path, enabled: bool) -> Result<()> {
    let bin = checked_bin(root)?;
    let _guard = crate::lock::acquire_registry(root)?;
    let file = shim_file(&bin);
    if enabled {
        if owned_link(&file).is_none() {
            deploy_shim(&bin, &file)?;
        }
        eprintln!(
            "Shim installed. Add {} to the front of your user PATH to enable the shim.",
            crate::cli::escape(&bin.display().to_string())
        );
        Ok(())
    } else {
        remove_locked(root)?;
        match fs::symlink_metadata(&file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                println!("Pi AOT shim is absent. Remove its directory from PATH if needed.")
            }
            Err(e) => return Err(io_error(&file, e)),
            Ok(_) => println!("Left an unowned command in place."),
        }
        Ok(())
    }
}

// Caller holds the registry lock, including during last-profile removal.
pub(crate) fn remove_locked(root: &Path) -> Result<()> {
    let bin = checked_bin(root)?;
    let file = shim_file(&bin);
    if owned_link(&file).is_some() {
        fs::remove_file(&file).map_err(|e| io_error(&file, e))?;
    } else {
        remove_shim(&file)?;
    }
    let marker = bin.join(OWNER);
    if fs::symlink_metadata(&file).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        && link_owner(&marker).is_some()
    {
        fs::remove_file(&marker).map_err(|e| io_error(&marker, e))?;
    }
    Ok(())
}

/// Windows user PATH value transform. Pure and fixture-testable off Windows.
/// Removes or prepends only the exact owned shim directory, preserving every
/// other entry byte-for-byte and returning `current` unchanged when no edit is
/// needed.
pub fn edit_windows_path(current: &str, shim_dir: &Path, enabled: bool) -> Result<String> {
    let owned = shim_dir.to_string_lossy();
    let same = |part: &str| {
        let norm = |s: &str| {
            s.trim()
                .trim_matches('"')
                .trim_end_matches('\\')
                .to_string()
        };
        let entry = norm(part);
        !entry.is_empty() && entry.eq_ignore_ascii_case(&norm(&owned))
    };
    if enabled {
        if current.split(';').any(same) {
            return Ok(current.to_string());
        }
        if current.is_empty() {
            return Ok(owned.to_string());
        }
        return Ok(format!("{};{}", owned, current));
    }
    if !current.split(';').any(same) {
        return Ok(current.to_string());
    }
    let kept: Vec<&str> = current.split(';').filter(|part| !same(part)).collect();
    Ok(kept.join(";"))
}

fn shim_file(dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        dir.join("pi.cmd")
    }
    #[cfg(not(windows))]
    {
        dir.join("pi")
    }
}

fn deploy_shim(bin: &Path, file: &Path) -> Result<()> {
    if let Ok(meta) = fs::symlink_metadata(file) {
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(Error::new(
                "shim",
                format!(
                    "foreign entry at {}; refusing to replace it",
                    file.display()
                ),
            ));
        }
        let existing = fs::read(file).map_err(|err| io_error(file, err))?;
        if !is_owned(&existing) {
            return Err(Error::new(
                "shim",
                format!(
                    "foreign command at {}; refusing to replace it",
                    file.display()
                ),
            ));
        }
        return Ok(());
    }
    fs::create_dir_all(bin).map_err(|err| io_error(bin, err))?;
    let body = shim_body()?;
    let mut staged = tempfile::NamedTempFile::new_in(bin).map_err(|err| io_error(file, err))?;
    std::io::Write::write_all(&mut staged, body.as_bytes()).map_err(|err| io_error(file, err))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        staged
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o700))
            .map_err(|err| io_error(file, err))?;
    }
    staged
        .persist_noclobber(file)
        .map_err(|err| io_error(file, err.error))?;
    Ok(())
}

fn remove_shim(file: &Path) -> Result<()> {
    match fs::symlink_metadata(file) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_error(file, err)),
        Ok(meta) if meta.is_file() && is_owned(&fs::read(file).map_err(|e| io_error(file, e))?) => {
            fs::remove_file(file).map_err(|e| io_error(file, e))
        }
        Ok(_) => Ok(()),
    }
}

fn is_owned(bytes: &[u8]) -> bool {
    shim_body().is_ok_and(|body| bytes == body.as_bytes())
}

fn io_error(path: &Path, err: io::Error) -> Error {
    Error::new("shim", format!("{}: {}", path.display(), err))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    fn temp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn read(p: &PathBuf) -> Vec<u8> {
        fs::read(p).unwrap()
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn direct_eligibility() {
        let dir = temp();
        let exe = dir.path().join("pi");
        let version = crate::observe::ADAPTER_VERSION;
        fs::write(&exe, b"#!/bin/sh\nexit 0\n").unwrap();
        assert!(!eligible(version, &exe));
        fs::write(&exe, b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0\x03\0\x3e\0").unwrap();
        assert!(!eligible("old", &exe));
        assert!(eligible(version, &exe));
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn direct_link_lifecycle() {
        use std::os::unix::fs::symlink;
        let t = temp();
        let root = t.path();
        let pi = root.join("bin/pi");
        let a = root.join("a");
        let b = root.join("b");
        retarget(root, Some(&a)).unwrap();
        assert!(!pi.is_symlink());
        set_shim(root, true).unwrap();
        retarget(root, Some(&a)).unwrap();
        assert_eq!(fs::read_link(&pi).unwrap(), a);
        set_shim(root, true).unwrap();
        retarget(root, Some(&b)).unwrap();
        assert_eq!(fs::read_link(&pi).unwrap(), b);
        retarget(root, None).unwrap();
        assert!(fs::read_to_string(&pi).unwrap().contains(MARKER));
        retarget(root, Some(&b)).unwrap();
        set_shim(root, false).unwrap();
        assert!(!pi.is_symlink());
        symlink(&a, &pi).unwrap();
        retarget(root, Some(&b)).unwrap();
        assert!(set_shim(root, true).is_err());
        set_shim(root, false).unwrap();
        assert_eq!(fs::read_link(&pi).unwrap(), a);
    }

    #[test]
    fn foreign_pi() {
        let t = temp();
        let root = t.path().join("state");
        let bin = root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let foreign = shim_file(&bin);
        fs::write(&foreign, b"#!/bin/sh\necho foreign\n").unwrap();
        let profile = t.path().join("profile");
        let original = b"# existing\nexport PATH=\"/foreign/bin:$PATH\"\n";
        fs::write(&profile, original).unwrap();

        let err = set_shim(&root, true).unwrap_err();
        assert!(err.cause.contains("foreign"), "unexpected error: {err}");
        assert_eq!(read(&foreign), b"#!/bin/sh\necho foreign\n");
        assert_eq!(read(&profile), original);

        set_shim(&root, false).unwrap();
        set_shim(&root, false).unwrap();
        assert_eq!(read(&foreign), b"#!/bin/sh\necho foreign\n");
        assert_eq!(read(&profile), original);
    }

    #[cfg(unix)]
    #[test]
    fn foreign_bin_link() {
        let t = temp();
        let foreign = t.path().join("foreign");
        fs::create_dir(&foreign).unwrap();
        std::os::unix::fs::symlink(&foreign, t.path().join("bin")).unwrap();
        assert!(set_shim(t.path(), true).is_err());
        assert!(!foreign.join("pi").exists());
    }

    #[test]
    fn unix_profile_edits() {
        let t = temp();
        let root = t.path().join("state");
        let profile = t.path().join("profile");
        let original = b"# keep me\nexport FOO=1\n";
        fs::write(&profile, original).unwrap();

        set_shim(&root, true).unwrap();
        let shim = shim_file(&root.join("bin"));
        let body = fs::read_to_string(&shim).unwrap();
        assert!(body.contains(MARKER));
        assert!(
            body.contains(std::env::current_exe().unwrap().to_str().unwrap()),
            "shim must bypass npm and PATH"
        );
        let enabled = read(&profile);
        assert_eq!(enabled, original);

        set_shim(&root, true).unwrap();
        assert_eq!(read(&profile), enabled);

        set_shim(&root, false).unwrap();
        assert!(!shim.exists());
        assert_eq!(read(&profile), original);

        set_shim(&root, false).unwrap();
        assert_eq!(read(&profile), original);
    }

    #[test]
    fn windows_user_path_fixture() {
        let shim = PathBuf::from(r"C:\Fixture\.pi-aot\bin");
        let original = r"C:\Fixture\bin;C:\Other";
        let enabled = edit_windows_path(original, &shim, true).unwrap();
        assert_ne!(enabled, original);
        assert!(enabled.starts_with(r"C:\Fixture\.pi-aot\bin;"));
        assert!(enabled.ends_with(r";C:\Fixture\bin;C:\Other"));
        assert_eq!(edit_windows_path(&enabled, &shim, true).unwrap(), enabled);
        assert_eq!(edit_windows_path(&enabled, &shim, false).unwrap(), original);
        assert_eq!(edit_windows_path(original, &shim, false).unwrap(), original);
    }
}
