use std::cell::Cell;
use std::fmt::Display;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use fs2::FileExt;

use crate::model::{Decision, Error, Mode, Profile, Result};

pub type SyncFn = fn(&Guard, &Profile, Mode) -> Result<Decision>;

const INSTALL_LOCK: &str = "install.lock";
const REGISTRY_LOCK: &str = "registry.lock";
const DIRTY_MARKER: &str = "dirty";
const EPOCH_FILE: &str = "epoch";

pub struct Guard {
    root: PathBuf,
    _lock: File,
    marked: Cell<bool>,
}

pub struct RegistryGuard {
    _lock: File,
}

fn lock_err(op: &str, err: impl Display) -> Error {
    Error::new("lock", format!("{op}: {err}"))
}

fn ensure_root(root: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .recursive(true)
        .create(root)
        .map_err(|err| lock_err("create install state dir", err))?;
    if !fs::symlink_metadata(root)
        .map_err(|err| lock_err("inspect state dir", err))?
        .is_dir()
    {
        return Err(Error::new("lock", "expected a private state directory"));
    }
    Ok(())
}

fn open_lock(root: &Path, name: &str) -> Result<File> {
    ensure_root(root)?;
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join(name))
        .map_err(|err| lock_err("open lock file", err))
}

fn write_durable(root: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(root)
        .map_err(|err| lock_err("create temporary state file", err))?;
    file.write_all(bytes)
        .map_err(|err| lock_err("write state file", err))?;
    file.as_file()
        .sync_all()
        .map_err(|err| lock_err("sync state file", err))?;
    file.persist(root.join(name))
        .map_err(|err| lock_err("replace state file", err))?;
    sync_dir(root)
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> Result<()> {
    let file = File::open(dir).map_err(|err| lock_err("open state dir", err))?;
    file.sync_all()
        .map_err(|err| lock_err("sync state dir", err))
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> Result<()> {
    Ok(())
}

pub fn acquire(root: &Path) -> Result<Guard> {
    let file = open_lock(root, INSTALL_LOCK)?;
    file.lock_exclusive()
        .map_err(|err| lock_err("lock install", err))?;
    Ok(Guard {
        root: root.to_path_buf(),
        _lock: file,
        marked: Cell::new(false),
    })
}

/// Short-lived registry snapshot lock. Drop before calling [`acquire`] and never hold across a child process.
pub fn acquire_registry(root: &Path) -> Result<RegistryGuard> {
    let file = open_lock(root, REGISTRY_LOCK)?;
    file.lock_exclusive()
        .map_err(|err| lock_err("lock registry", err))?;
    Ok(RegistryGuard { _lock: file })
}

impl Guard {
    /// Durably marks pending install changes and advances the shared install epoch before writes.
    pub fn mark(&self) -> Result<()> {
        if self.marked.get() {
            return Ok(());
        }
        write_durable(&self.root, DIRTY_MARKER, b"dirty\n")?;
        let next = self
            .epoch()?
            .checked_add(1)
            .ok_or_else(|| Error::new("lock", "install epoch overflow"))?;
        write_durable(&self.root, EPOCH_FILE, next.to_string().as_bytes())?;
        self.marked.set(true);
        Ok(())
    }

    /// Flushes install state before durably clearing the dirty marker after reconciliation.
    pub fn clear(&self) -> Result<()> {
        sync_dir(&self.root)?;
        match fs::remove_file(self.root.join(DIRTY_MARKER)) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(lock_err("clear dirty marker", err)),
        }
        sync_dir(&self.root)?;
        self.marked.set(false);
        Ok(())
    }

    pub fn dirty(&self) -> Result<bool> {
        match fs::metadata(self.root.join(DIRTY_MARKER)) {
            Ok(_) => Ok(true),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(lock_err("read dirty marker", err)),
        }
    }

    pub fn epoch(&self) -> Result<u64> {
        match fs::read(self.root.join(EPOCH_FILE)) {
            Ok(bytes) => {
                let text = std::str::from_utf8(&bytes)
                    .map_err(|_| Error::new("lock", "invalid install epoch"))?;
                text.trim()
                    .parse::<u64>()
                    .map_err(|_| Error::new("lock", "invalid install epoch"))
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(0),
            Err(err) => Err(lock_err("read install epoch", err)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    const CHILD_ROOT: &str = "PI_AOT_LOCK_CHILD_ROOT";
    const CHILD_READY: &str = "PI_AOT_LOCK_CHILD_READY";

    #[cfg(unix)]
    #[test]
    fn mark_replaces_marker_without_truncating_link_target() {
        let dir = tempfile::tempdir().unwrap();
        let external = dir.path().join("unrelated");
        fs::write(&external, "original").unwrap();
        std::os::unix::fs::symlink(&external, dir.path().join("dirty")).unwrap();
        acquire(dir.path()).unwrap().mark().unwrap();
        assert_eq!(fs::read_to_string(external).unwrap(), "original");
    }

    #[test]
    fn killed_writer() {
        if let Some(root) = std::env::var_os(CHILD_ROOT) {
            let root = PathBuf::from(root);
            let guard = acquire(&root).expect("child acquires install lock");
            guard.mark().expect("child marks dirty");
            let ready = PathBuf::from(std::env::var_os(CHILD_READY).expect("ready path"));
            fs::write(ready, b"ready").expect("child signals ready");
            loop {
                thread::sleep(Duration::from_secs(1));
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("install-state");
        let ready = dir.path().join("ready");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("lock::tests::killed_writer")
            .arg("--nocapture")
            .env(CHILD_ROOT, &root)
            .env(CHILD_READY, &ready)
            .spawn()
            .expect("spawn writer process");

        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            if let Some(status) = child.try_wait().unwrap() {
                panic!("writer exited before ready: {status}");
            }
            assert!(Instant::now() < deadline, "writer did not become ready");
            thread::sleep(Duration::from_millis(10));
        }

        let (started_tx, started_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let root_for_waiter = root.clone();
        let waiter = thread::spawn(move || {
            started_tx.send(()).unwrap();
            let result = acquire(&root_for_waiter);
            result_tx.send(result).unwrap();
        });
        started_rx.recv().unwrap();
        assert!(
            matches!(
                result_rx.recv_timeout(Duration::from_millis(200)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ),
            "second profile acquired install lock while writer still held it"
        );
        assert!(child.try_wait().unwrap().is_none(), "writer still alive");

        child.kill().expect("kill writer");
        child.wait().expect("reap writer");
        waiter.join().expect("waiter joins");
        let guard = result_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("waiter completes after writer dies")
            .expect("waiter acquires lock");
        assert!(
            guard.dirty().expect("read dirty marker"),
            "dirty marker survives killed writer"
        );
        assert_eq!(
            guard.epoch().expect("read epoch"),
            1,
            "epoch advanced and persisted"
        );

        drop(guard);
        let reopened = acquire(&root).expect("reacquire after crash");
        assert!(reopened.dirty().expect("dirty after reopen"));
        reopened.clear().expect("clear dirty");
        assert!(!reopened.dirty().expect("dirty cleared"));
        assert_eq!(reopened.epoch().expect("epoch retained"), 1);
        drop(reopened);
        let clean = acquire(&root).expect("reacquire clean");
        assert!(!clean.dirty().expect("dirty stays cleared"));
        clean.mark().expect("mark next mutation");
        assert_eq!(clean.epoch().expect("next epoch"), 2);
        assert!(clean.dirty().expect("dirty again"));
    }
}
