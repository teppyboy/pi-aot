//! Optional user `pi` shim deployed under `<PI_AOT_HOME>/bin`.
//!
//! Print PATH instructions instead of mutating user shell profiles.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::model::{Error, Result};

pub const MARKER: &str = "pi-aot shim";
fn shim_body() -> Result<String> {
    let exe = std::env::current_exe().map_err(|e| Error::new("shim", e.to_string()))?;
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

pub fn set_shim(root: &Path, enabled: bool) -> Result<()> {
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
    let file = shim_file(&bin);
    if enabled {
        deploy_shim(&bin, &file)?;
        eprintln!(
            "Add {} to the front of your user PATH to enable the shim.",
            bin.display()
        );
        Ok(())
    } else {
        remove_shim(&file)
    }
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
