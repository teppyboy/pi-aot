//! The Windows shim: a copy of this program named `pi.exe`, beside a record of the manager to start.
//!
//! Every shell finds an executable, and no batch parser touches the arguments on the way. The copy
//! only hands over, so it stays valid when the manager is upgraded in place.
use super::{io_error, write_json};
use crate::model::{Error, Result};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) const NAME: &str = "pi.exe";
/// The shim up to 0.1.7.
const BATCH: &str = "pi.cmd";
const RECORD: &str = ".pi-aot-shim.json";
/// A running program can be renamed but not deleted.
const RETIRED: &str = ".pi-aot-old-";

#[derive(serde::Serialize, serde::Deserialize)]
struct Record {
    schema: u32,
    manager: PathBuf,
    /// Digest of the copy, so that no other `pi.exe` is ever taken for ours.
    sha256: String,
}

fn record(bin: &Path) -> Option<Record> {
    let file = bin.join(RECORD);
    if !fs::symlink_metadata(&file).ok()?.is_file() {
        return None;
    }
    let record: Record = serde_json::from_slice(&fs::read(file).ok()?).ok()?;
    (record.schema == 1 && record.manager.is_absolute()).then_some(record)
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn is_missing(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(io_error(path, e)),
    }
}

fn owned(bin: &Path, manager: &Path) -> bool {
    let file = bin.join(NAME);
    fs::symlink_metadata(&file).is_ok_and(|m| m.is_file())
        && record(bin).is_some_and(|r| {
            r.manager == manager && fs::read(&file).is_ok_and(|bytes| digest(&bytes) == r.sha256)
        })
}

/// Put a copy of `manager` at `bin`, and drop the batch shim it replaces.
pub(super) fn deploy(bin: &Path, manager: &Path, batch: &[u8]) -> Result<()> {
    sweep(bin);
    let file = bin.join(NAME);
    if !is_missing(&file)? {
        if !owned(bin, manager) {
            return Err(Error::new(
                "shim",
                format!(
                    "foreign command at {}; refusing to replace it",
                    file.display()
                ),
            ));
        }
        return remove_batch(bin, batch);
    }
    fs::create_dir_all(bin).map_err(|e| io_error(bin, e))?;
    let bytes = fs::read(manager).map_err(|e| io_error(manager, e))?;
    let mut staged = tempfile::NamedTempFile::new_in(bin).map_err(|e| io_error(&file, e))?;
    io::Write::write_all(&mut staged, &bytes).map_err(|e| io_error(&file, e))?;
    staged
        .as_file()
        .sync_all()
        .map_err(|e| io_error(&file, e))?;
    // Recorded first: a record without its program claims nothing.
    let record = Record {
        schema: 1,
        manager: manager.into(),
        sha256: digest(&bytes),
    };
    write_json(&bin.join(RECORD), &record)?;
    staged
        .persist_noclobber(&file)
        .map_err(|e| io_error(&file, e.error))?;
    remove_batch(bin, batch)
}

/// Remove what `deploy` made, also while a session still runs through it.
pub(super) fn remove(bin: &Path, manager: &Path, batch: &[u8]) -> Result<()> {
    sweep(bin);
    remove_batch(bin, batch)?;
    if !owned(bin, manager) {
        return Ok(());
    }
    let file = bin.join(NAME);
    if fs::remove_file(&file).is_err() {
        let id = std::process::id();
        let retired = bin.join(format!("{RETIRED}{id}.exe"));
        fs::rename(&file, retired).map_err(|e| io_error(&file, e))?;
    }
    let record = bin.join(RECORD);
    fs::remove_file(&record).map_err(|e| io_error(&record, e))
}

/// Whether one of our shims stands at `bin`.
pub(super) fn installed(bin: &Path, manager: &Path, batch: &[u8]) -> bool {
    owned(bin, manager) || is_batch(bin, batch)
}

fn is_batch(bin: &Path, batch: &[u8]) -> bool {
    let file = bin.join(BATCH);
    fs::symlink_metadata(&file).is_ok_and(|m| m.is_file())
        && fs::read(&file).is_ok_and(|bytes| bytes == batch)
}

fn remove_batch(bin: &Path, batch: &[u8]) -> Result<()> {
    if !is_batch(bin, batch) {
        return Ok(());
    }
    let file = bin.join(BATCH);
    fs::remove_file(&file).map_err(|e| io_error(&file, e))
}

/// Delete retired programs whose sessions have ended.
fn sweep(bin: &Path) {
    for entry in fs::read_dir(bin).into_iter().flatten().flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(RETIRED)
            && entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The manager command for `program`, or None unless it is a copy named `pi`.
pub(super) fn handover(
    program: &Path,
    args: &[OsString],
) -> Option<std::result::Result<Command, String>> {
    if !program.file_stem()?.eq_ignore_ascii_case("pi") {
        return None;
    }
    Some(match program.parent().and_then(record) {
        Some(record) if record.manager.is_file() => {
            let mut command = Command::new(record.manager);
            command.args(["run", "--"]).args(args);
            // Shells such as Git Bash set HOME, which would select another state directory.
            if let Some(root) = program.parent().and_then(Path::parent) {
                command.env("PI_AOT_HOME", root);
            }
            Ok(command)
        }
        Some(record) => Err(format!(
            "{} is missing; reinstall Pi AOT, or delete {} to use official Pi",
            record.manager.display(),
            program.display()
        )),
        None => Err(format!(
            "{} has no valid shim record; run pi-aot shim uninstall, then pi-aot shim install",
            program.display()
        )),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &[u8] = b"@echo off\r\nrem pi-aot shim\r\n";

    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let (bin, manager) = (dir.path().join("state/bin"), dir.path().join("pi-aot.exe"));
        fs::write(&manager, "program").unwrap();
        (dir, bin, manager)
    }

    #[test]
    fn replaces_the_batch_shim_and_comes_off_cleanly() {
        let (_dir, bin, manager) = fixture();
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join(BATCH), OLD).unwrap();
        assert!(installed(&bin, &manager, OLD));
        deploy(&bin, &manager, OLD).unwrap();
        assert!(!bin.join(BATCH).exists());
        assert_eq!(fs::read(bin.join(NAME)).unwrap(), b"program");

        // The copy outlives an upgrade of the manager.
        fs::write(&manager, "newer program").unwrap();
        deploy(&bin, &manager, OLD).unwrap();
        assert!(installed(&bin, &manager, OLD));

        fs::write(bin.join(format!("{RETIRED}1.exe")), "ended").unwrap();
        remove(&bin, &manager, OLD).unwrap();
        assert_eq!(fs::read_dir(&bin).unwrap().count(), 0);
        remove(&bin, &manager, OLD).unwrap();
    }

    #[test]
    fn other_commands_are_left_alone() {
        let (_dir, bin, manager) = fixture();
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join(BATCH), "@echo mine").unwrap();
        deploy(&bin, &manager, OLD).unwrap();
        // Replaced since: the record no longer describes it.
        fs::write(bin.join(NAME), "mine").unwrap();
        assert!(!installed(&bin, &manager, OLD));
        assert!(deploy(&bin, &manager, OLD)
            .unwrap_err()
            .cause
            .contains("foreign"));
        remove(&bin, &manager, OLD).unwrap();
        assert_eq!(fs::read(bin.join(NAME)).unwrap(), b"mine");
        assert_eq!(fs::read(bin.join(BATCH)).unwrap(), b"@echo mine");
    }

    #[test]
    fn hands_every_argument_to_the_manager() {
        let (dir, bin, manager) = fixture();
        assert!(handover(&manager, &[]).is_none());
        assert!(handover(&dir.path().join(NAME), &[]).unwrap().is_err());
        deploy(&bin, &manager, OLD).unwrap();
        let args: Vec<OsString> = ["-p", "a \"b\" %PATH% ^&|", "", "é"].map(Into::into).into();
        let command = handover(&bin.join("PI.EXE"), &args).unwrap().unwrap();
        assert_eq!(command.get_program(), manager.as_os_str());
        let passed: Vec<_> = command.get_args().collect();
        assert_eq!(passed[..2], ["run", "--"]);
        assert_eq!(passed[2..], args);
        let root = (
            std::ffi::OsStr::new("PI_AOT_HOME"),
            bin.parent().map(Path::as_os_str),
        );
        assert!(command.get_envs().any(|env| env == root));
        fs::remove_file(&manager).unwrap();
        let error = handover(&bin.join(NAME), &args).unwrap().unwrap_err();
        assert!(error.contains("is missing"), "{error}");
    }
}
