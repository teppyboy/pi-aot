//! Remembers file digests between launches, so that an unchanged file is not read again.
//!
//! A digest is reused only while the file keeps its ID, size, write time and change time. The system
//! sets the change time on every write, rename or attribute change, and restoring the write time does
//! not hide one. Only launches trust remembered digests; every other command reads all files again
//! and records what it found, so damage that leaves no trace in the metadata lasts until then.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::model::Result;

pub(crate) const FILE: &str = "hashes.json";
/// Clocks tick coarsely: a file changed this recently could change again under the same time.
const SETTLED: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    id: String,
    size: u64,
    /// Nanoseconds since 1970.
    written: i128,
    changed: i128,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Known {
    stamp: Stamp,
    digest: String,
}

type Table = BTreeMap<String, Known>;

struct Active {
    file: PathBuf,
    known: Table,
    used: Table,
    trust: bool,
    dirty: bool,
}

thread_local! { static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) }; }

/// Keeps digests under one profile until dropped. Hold the install lock.
pub(crate) struct Scope;

impl Scope {
    pub fn open(state_root: &Path, trust: bool) -> Self {
        let file = state_root.join(FILE);
        // Unreadable or foreign content only costs a full read.
        let known = fs::symlink_metadata(&file)
            .ok()
            .filter(|m| m.is_file())
            .and_then(|_| serde_json::from_slice(&fs::read(&file).ok()?).ok())
            .unwrap_or_default();
        ACTIVE.set(Some(Active {
            file,
            known,
            used: Table::new(),
            trust,
            dirty: false,
        }));
        Scope
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        let Some(active) = ACTIVE.take().filter(|a| a.dirty) else {
            return;
        };
        // Best effort: without the file, the next launch reads everything again.
        let _ = (|| -> std::io::Result<()> {
            let dir = active.file.parent().unwrap_or(Path::new("."));
            let staged = tempfile::NamedTempFile::new_in(dir)?;
            serde_json::to_writer(std::io::BufWriter::new(staged.as_file()), &active.used)?;
            staged.persist(&active.file)?;
            Ok(())
        })();
    }
}

/// The digest of `path`, from `read` unless a launch already knows it. `kind` names the hash format.
pub(crate) fn digest(
    kind: &str,
    path: &Path,
    read: impl FnOnce() -> Result<String>,
) -> Result<String> {
    let Some(name) = path
        .to_str()
        .filter(|_| ACTIVE.with_borrow(Option::is_some))
    else {
        return read();
    };
    let key = format!("{kind}:{name}");
    let before = stamp(path);
    let hit = ACTIVE.with_borrow_mut(|active| {
        let active = active.as_mut()?;
        let known = active
            .known
            .get(&key)
            .filter(|k| active.trust && before.as_ref() == Some(&k.stamp))?;
        active.used.insert(key.clone(), known.clone());
        Some(known.digest.clone())
    });
    if let Some(digest) = hit {
        return Ok(digest);
    }
    let digest = read()?;
    let settled = before.filter(|s| settled(s) && stamp(path).as_ref() == Some(s));
    ACTIVE.with_borrow_mut(|active| {
        if let Some(active) = active {
            active.dirty = true;
            match settled {
                Some(stamp) => {
                    let digest = digest.clone();
                    active.used.insert(key, Known { stamp, digest })
                }
                None => active.used.remove(&key),
            };
        }
    });
    Ok(digest)
}

fn settled(stamp: &Stamp) -> bool {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as i128);
    stamp.changed.max(stamp.written) + (SETTLED.as_nanos() as i128) < now
}

#[cfg(unix)]
fn stamp(path: &Path) -> Option<Stamp> {
    use std::os::unix::fs::MetadataExt;
    let m = File::open(path).ok()?.metadata().ok()?;
    let nanos = |secs: i64, nanos: i64| i128::from(secs) * 1_000_000_000 + i128::from(nanos);
    Some(Stamp {
        id: format!("{}:{}", m.dev(), m.ino()),
        size: m.size(),
        written: nanos(m.mtime(), m.mtime_nsec()),
        changed: nanos(m.ctime(), m.ctime_nsec()),
    })
}

/// None where the file system keeps no file ID or change time, such as FAT.
#[cfg(windows)]
fn stamp(path: &Path) -> Option<Stamp> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FileBasicInfo, FileIdInfo, FileStandardInfo, GetFileInformationByHandleEx, FILE_BASIC_INFO,
        FILE_ID_INFO, FILE_INFO_BY_HANDLE_CLASS, FILE_READ_ATTRIBUTES, FILE_STANDARD_INFO,
    };
    fn query<T>(file: &File, class: FILE_INFO_BY_HANDLE_CLASS) -> Option<T> {
        let mut info = std::mem::MaybeUninit::<T>::uninit();
        let size = size_of::<T>() as u32;
        // SAFETY: each class below fills exactly the structure it is paired with.
        unsafe {
            (GetFileInformationByHandleEx(
                file.as_raw_handle(),
                class,
                info.as_mut_ptr().cast(),
                size,
            ) != 0)
                .then(|| info.assume_init())
        }
    }
    let file = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .open(path)
        .ok()?;
    let basic: FILE_BASIC_INFO = query(&file, FileBasicInfo)?;
    let id: FILE_ID_INFO = query(&file, FileIdInfo)?;
    let standard: FILE_STANDARD_INFO = query(&file, FileStandardInfo)?;
    // 100 ns units since 1601.
    let nanos = |ticks: i64| (i128::from(ticks) - 116_444_736_000_000_000) * 100;
    (basic.ChangeTime != 0).then(|| Stamp {
        id: format!(
            "{:x}:{:x}",
            id.VolumeSerialNumber,
            u128::from_le_bytes(id.FileId.Identifier)
        ),
        size: standard.EndOfFile as u64,
        written: nanos(basic.LastWriteTime),
        changed: nanos(basic.ChangeTime),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::thread::sleep;

    /// The digest, and whether the file was read for it.
    fn ask(root: &Path, trust: bool, path: &Path) -> (String, bool) {
        let _scope = Scope::open(root, trust);
        let read = Cell::new(false);
        let digest = digest("test", path, || {
            read.set(true);
            Ok(fs::read_to_string(path).unwrap())
        });
        (digest.unwrap(), read.get())
    }

    #[test]
    fn digests_are_reused_only_while_the_file_is_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let file = root.join("input");
        let other = root.join("other");
        fs::write(&file, "one").unwrap();
        fs::write(&other, "six").unwrap();
        let written = fs::metadata(&file).unwrap().modified().unwrap();
        let settle = || sleep(SETTLED + Duration::from_millis(100));

        // Too fresh to remember: another write could carry the same time.
        assert_eq!(ask(root, true, &file), ("one".into(), true));
        assert_eq!(ask(root, true, &file), ("one".into(), true));
        settle();
        assert_eq!(ask(root, true, &file), ("one".into(), true));
        assert_eq!(ask(root, true, &file), ("one".into(), false));
        // Commands other than a launch read again.
        assert_eq!(ask(root, false, &file), ("one".into(), true));

        // Same size, with the write time put back.
        fs::write(&file, "two").unwrap();
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(written)
            .unwrap();
        assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), written);
        assert_eq!(ask(root, true, &file), ("two".into(), true));
        settle();
        ask(root, true, &file);
        assert_eq!(ask(root, true, &file), ("two".into(), false));

        // Replaced by an older file.
        fs::rename(&other, &file).unwrap();
        assert_eq!(ask(root, true, &file), ("six".into(), true));
        settle();
        ask(root, true, &file);

        // A damaged table is no table, and outside a scope nothing is remembered.
        fs::write(root.join(FILE), "{").unwrap();
        assert_eq!(ask(root, true, &file), ("six".into(), true));
        let read = Cell::new(false);
        digest("test", &file, || {
            read.set(true);
            Ok(String::new())
        })
        .unwrap();
        assert!(read.get());
    }

    #[test]
    fn a_full_read_replaces_what_launches_trust() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let file = root.join("input");
        fs::write(&file, "good").unwrap();
        sleep(SETTLED + Duration::from_millis(100));
        ask(root, true, &file);
        // Damage that no metadata shows: the table still matches the file.
        let table = fs::read_to_string(root.join(FILE)).unwrap();
        fs::write(root.join(FILE), table.replace("good", "gone")).unwrap();
        assert_eq!(ask(root, true, &file), ("gone".into(), false));
        assert_eq!(ask(root, false, &file), ("good".into(), true));
        assert_eq!(ask(root, true, &file), ("good".into(), false));
    }
}
