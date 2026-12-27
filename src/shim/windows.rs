//! The user `Path` registry value, following install/get.ps1.
//!
//! Decisions are platform independent and tested everywhere; only `registry` calls Windows.
use super::{Added, PathAdded, PathRemoved};
use crate::cli::names::display_path;
use std::path::{Path, PathBuf};
use std::{fs, io};

const RECORD: &str = "shim-path.json";
const PLACE: &str = "your user PATH";
const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;
/// Longest environment variable, with its terminator, in UTF-16 units.
const LIMIT: usize = 32767;
const TRIES: usize = 3;

/// A registry value as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Raw {
    kind: u32,
    data: Vec<u8>,
}

trait System {
    fn read(&self) -> io::Result<Option<Raw>>;
    /// `None` deletes the value.
    fn write(&self, value: Option<&Raw>) -> io::Result<()>;
    fn machine(&self) -> io::Result<Option<Raw>>;
    fn announce(&self);
    fn var(&self, name: &str) -> Option<String>;
    fn has_file(&self, path: &str) -> bool;
}

/// Written before the value changes, so an interrupted install can be undone.
#[derive(serde::Serialize, serde::Deserialize)]
struct Record {
    schema: u32,
    entry: String,
    /// The value did not exist before.
    created: bool,
}

struct Value {
    kind: u32,
    text: String,
}

impl Value {
    /// Strict decoding, so that encoding again gives back every entry unchanged.
    fn decode(raw: Option<&Raw>) -> Result<Self, String> {
        let Some(Raw { kind, data }) = raw else {
            return Ok(Value {
                kind: REG_EXPAND_SZ,
                text: String::new(),
            });
        };
        if !matches!(*kind, REG_SZ | REG_EXPAND_SZ) {
            return Err("Your user Path has an unexpected registry type.".into());
        }
        let units: Vec<u16> = data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| u16::from_le_bytes(*b))
            .collect();
        String::from_utf16(&units)
            .ok()
            .filter(|_| data.len() % 2 == 0)
            .map(|text| text.trim_end_matches('\0').to_owned())
            .filter(|text| !text.contains('\0'))
            .map(|text| Value { kind: *kind, text })
            .ok_or_else(|| "Your user Path is not valid text.".into())
    }

    fn encode(&self) -> Raw {
        Raw {
            kind: self.kind,
            data: self
                .text
                .encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect(),
        }
    }

    fn count(&self, entry: &str) -> usize {
        self.text.split(';').filter(|e| *e == entry).count()
    }
}

/// `%NAME%` as Windows expands it: unknown names stay as they are.
fn expand(text: &str, var: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        rest = &rest[start + 1..];
        match rest
            .find('%')
            .and_then(|end| Some((end, var(&rest[..end])?)))
        {
            Some((end, value)) => {
                out.push_str(&value);
                rest = &rest[end + 1..];
            }
            None => out.push('%'),
        }
    }
    out + rest
}

fn normal(entry: &str) -> String {
    let entry = entry.replace('"', "").replace('/', "\\");
    entry.trim().trim_end_matches('\\').to_owned()
}

fn same(a: &str, b: &str) -> bool {
    // One-to-one case mapping like Windows, so `ß` never equals `ss`.
    let fold = |s: &str| -> String {
        normal(s)
            .chars()
            .map(|c| {
                let mut upper = c.to_uppercase();
                match (upper.next(), upper.next()) {
                    (Some(u), None) => u,
                    _ => c,
                }
            })
            .collect()
    };
    fold(a) == fold(b)
}

fn absolute(path: &str) -> bool {
    path.starts_with(r"\\")
        || matches!(path.as_bytes(), [d, b':', b'\\', ..] if d.is_ascii_alphabetic())
}

/// The PATH spelling of `bin`, or why it cannot have one.
fn entry_for(bin: &Path) -> Result<String, String> {
    let dir = bin
        .to_str()
        .map(|s| display_path(&s.replace('/', "\\"), true))
        .ok_or("The shim directory name is not valid Unicode.")?;
    if dir.starts_with(r"\\?\") || !absolute(&dir) {
        return Err("The shim directory is not an ordinary absolute path.".into());
    }
    if dir.contains([';', '%', '"']) || dir.chars().any(char::is_control) {
        return Err("The shim directory contains a character that PATH cannot hold.".into());
    }
    Ok(dir)
}

fn failed(err: io::Error) -> String {
    format!("Your user Path could not be read or changed: {err}")
}

const BUSY: &str = "Another program keeps changing your user Path.";

pub(crate) struct UserPath(Box<dyn System>);

impl UserPath {
    /// The real user's settings.
    #[cfg(not(test))]
    pub fn current() -> Self {
        UserPath(Box::new(registry::Registry))
    }

    /// Unit tests never reach the registry: the code that does is not compiled in.
    #[cfg(test)]
    pub fn current() -> Self {
        UserPath(Box::<tests::Memory>::default())
    }

    /// Synthetic settings below `dir`, for tests.
    #[cfg(test)]
    pub fn fixture(_dir: &Path) -> Self {
        Self::current()
    }

    /// Put `bin` first for new terminals and record the change under `root`.
    pub fn add(&self, root: &Path, bin: &Path) -> PathAdded {
        let dir = match entry_for(bin) {
            Ok(dir) => dir,
            Err(reason) => return PathAdded {
                change: Added::Manual {
                    reason,
                    step:
                        "Set PI_AOT_HOME to an absolute directory without ; or %, then run pi-aot shim install again."
                            .into(),
                },
                shadowed_by: None,
            },
        };
        let change = self
            .prepend(&root.join(RECORD), &dir)
            .unwrap_or_else(|reason| Added::Manual {
                reason,
                step: format!(
                    "Open \"Edit environment variables for your account\" and put this directory first in Path: {dir}"
                ),
            });
        PathAdded {
            change,
            shadowed_by: self.shadow(&dir),
        }
    }

    /// Undo only the change recorded under `root`.
    pub fn remove(&self, root: &Path, bin: &Path) -> PathRemoved {
        let path = root.join(RECORD);
        let bytes = match fs::read(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return PathRemoved::Nothing,
            other => other.unwrap_or_default(),
        };
        let manual = |reason: String, dir: &str| {
            PathRemoved::Manual {
            reason,
            step: format!(
                "Open \"Edit environment variables for your account\" and remove this directory from Path: {dir}"
            ),
        }
        };
        let record = serde_json::from_slice::<Record>(&bytes)
            .ok()
            .filter(|r| r.schema == 1);
        let Some(record) = record else {
            return match entry_for(bin) {
                Ok(dir) if self.value().is_ok_and(|v| self.has(&v, &dir)) => manual(
                    format!(
                        "The record of the PATH change is damaged: {}",
                        path.display()
                    ),
                    &dir,
                ),
                _ => PathRemoved::Nothing,
            };
        };
        match self.withdraw(&record) {
            Err(reason) => manual(reason, &record.entry),
            Ok(changed) => {
                // A leftover record is harmless: the entry it names is gone.
                let _ = fs::remove_file(&path);
                if changed {
                    PathRemoved::Changed(PLACE.into())
                } else {
                    PathRemoved::Nothing
                }
            }
        }
    }

    /// An error means the entry is not in the value.
    fn prepend(&self, record: &Path, dir: &str) -> Result<Added, String> {
        let mut recorded = false;
        let result = self.try_prepend(record, dir, &mut recorded);
        if recorded && !matches!(result, Ok(Added::Already | Added::Changed(_))) {
            let _ = fs::remove_file(record);
        }
        result
    }

    fn try_prepend(&self, record: &Path, dir: &str, recorded: &mut bool) -> Result<Added, String> {
        for _ in 0..TRIES {
            let before = self.0.read().map_err(failed)?;
            let mut value = Value::decode(before.as_ref())?;
            if self.has(&value, dir) {
                return Ok(Added::Already);
            }
            value.text = if value.text.is_empty() {
                dir.to_owned()
            } else {
                format!("{dir};{}", value.text)
            };
            if value.text.encode_utf16().count() >= LIMIT {
                return Ok(Added::Manual {
                    reason: "Your user Path would be longer than Windows allows.".into(),
                    step: "Remove entries you no longer need from it, then run pi-aot shim install again."
                        .into(),
                });
            }
            super::write_json(
                record,
                &Record {
                    schema: 1,
                    entry: dir.to_owned(),
                    created: before.is_none(),
                },
            )
            .map_err(|e| format!("The PATH change could not be recorded: {}", e.cause))?;
            *recorded = true;
            if self.0.read().map_err(failed)? != before {
                // Nothing was written, so an entry that appears now is not ours.
                let _ = fs::remove_file(record);
                continue;
            }
            self.0.write(Some(&value.encode())).map_err(failed)?;
            // Unreadable now still means written.
            if self.value().map_or(true, |now| self.has(&now, dir)) {
                self.0.announce();
                return Ok(Added::Changed(PLACE.into()));
            }
        }
        Err(BUSY.into())
    }

    /// Whether the recorded entry was removed now.
    fn withdraw(&self, record: &Record) -> Result<bool, String> {
        for _ in 0..TRIES {
            let before = self.0.read().map_err(failed)?;
            let value = Value::decode(before.as_ref())?;
            let mut entries: Vec<&str> = value.text.split(';').collect();
            let Some(at) = entries.iter().position(|e| *e == record.entry) else {
                if self.has(&value, &record.entry) {
                    return Err("The PATH entry was edited after Pi AOT added it.".into());
                }
                return Ok(false);
            };
            entries.remove(at);
            let after = Value {
                kind: value.kind,
                text: entries.join(";"),
            };
            let after = (!record.created || !after.text.is_empty()).then(|| after.encode());
            if self.0.read().map_err(failed)? != before {
                continue;
            }
            self.0.write(after.as_ref()).map_err(failed)?;
            let count = value.count(&record.entry);
            if self
                .value()
                .map_or(true, |now| now.count(&record.entry) < count)
            {
                self.0.announce();
                return Ok(true);
            }
        }
        Err(BUSY.into())
    }

    fn value(&self) -> Result<Value, String> {
        Value::decode(self.0.read().map_err(failed)?.as_ref())
    }

    fn expanded(&self, kind: u32, text: &str) -> String {
        if kind == REG_EXPAND_SZ {
            expand(text, |name| self.0.var(name))
        } else {
            text.to_owned()
        }
    }

    /// The directories a new process would search.
    fn dirs(&self, value: &Value) -> Vec<String> {
        let text = self.expanded(value.kind, &value.text);
        text.split(';').map(normal).collect()
    }

    /// Compares whole entries: `%PATH%` may expand to this process's old directories.
    fn has(&self, value: &Value, dir: &str) -> bool {
        let mut entries = value.text.split(';');
        entries.any(|e| same(&self.expanded(value.kind, e), dir))
    }

    /// The first other `pi` ahead of `dir`. New processes search the machine Path first.
    fn shadow(&self, dir: &str) -> Option<PathBuf> {
        let machine = self.0.machine().ok().flatten();
        let mut dirs = machine
            .and_then(|raw| Value::decode(Some(&raw)).ok())
            .map(|v| self.dirs(&v))
            .unwrap_or_default();
        // Without our entry, assume the user follows the manual step and puts it first.
        if let Some(value) = self.value().ok().filter(|v| self.has(v, dir)) {
            dirs.extend(self.dirs(&value));
        }
        let extensions = self
            .0
            .var("PATHEXT")
            .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into())
            .to_ascii_lowercase();
        dirs.iter()
            .take_while(|d| !same(d, dir))
            .map(|d| format!(r"{d}\pi"))
            .filter(|stem| absolute(stem))
            .find_map(|stem| {
                // PowerShell prefers a script to the other files in one directory.
                [".ps1"]
                    .into_iter()
                    .chain(extensions.split(';').filter(|e| e.starts_with('.')))
                    .map(|ext| format!("{stem}{ext}"))
                    .find(|file| self.0.has_file(file))
            })
            .map(PathBuf::from)
    }
}

#[cfg(all(windows, not(test)))]
mod registry {
    use super::{Raw, System};
    use std::ptr::{null, null_mut};
    use std::time::Duration;
    use std::{fs, io, thread};
    use windows_sys::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS, WIN32_ERROR,
    };
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE,
        KEY_SET_VALUE, REG_OPTION_NON_VOLATILE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
    };

    const USER: &str = "Environment";
    const MACHINE: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";

    pub(super) struct Registry;

    struct Key(HKEY);

    impl Drop for Key {
        fn drop(&mut self) {
            unsafe { RegCloseKey(self.0) };
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn check(code: WIN32_ERROR) -> io::Result<()> {
        if code == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code as i32))
        }
    }

    fn query(hive: HKEY, key: &str) -> io::Result<Option<Raw>> {
        let mut handle = null_mut();
        let code =
            unsafe { RegOpenKeyExW(hive, wide(key).as_ptr(), 0, KEY_QUERY_VALUE, &mut handle) };
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        check(code)?;
        let key = Key(handle);
        let name = wide("Path");
        let mut data = vec![0u8; 4096];
        loop {
            let mut kind = 0;
            let mut size = data.len() as u32;
            let code = unsafe {
                RegQueryValueExW(
                    key.0,
                    name.as_ptr(),
                    null(),
                    &mut kind,
                    data.as_mut_ptr(),
                    &mut size,
                )
            };
            match code {
                ERROR_FILE_NOT_FOUND => return Ok(None),
                // The value can grow again before the next call.
                ERROR_MORE_DATA => data.resize((size as usize).max(data.len() * 2), 0),
                _ => {
                    check(code)?;
                    data.truncate(size as usize);
                    return Ok(Some(Raw { kind, data }));
                }
            }
        }
    }

    impl System for Registry {
        fn read(&self) -> io::Result<Option<Raw>> {
            query(HKEY_CURRENT_USER, USER)
        }

        fn write(&self, value: Option<&Raw>) -> io::Result<()> {
            let mut handle = null_mut();
            check(unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    wide(USER).as_ptr(),
                    0,
                    null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE,
                    null(),
                    &mut handle,
                    null_mut(),
                )
            })?;
            let key = Key(handle);
            let name = wide("Path");
            check(unsafe {
                match value {
                    Some(raw) => RegSetValueExW(
                        key.0,
                        name.as_ptr(),
                        0,
                        raw.kind,
                        raw.data.as_ptr(),
                        raw.data.len() as u32,
                    ),
                    None => RegDeleteValueW(key.0, name.as_ptr()),
                }
            })
        }

        fn machine(&self) -> io::Result<Option<Raw>> {
            query(HKEY_LOCAL_MACHINE, MACHINE)
        }

        fn announce(&self) {
            // The timeout applies to each window, so the thread bounds the total wait.
            let sender = thread::Builder::new().spawn(|| {
                let area = wide("Environment");
                unsafe {
                    SendMessageTimeoutW(
                        HWND_BROADCAST,
                        WM_SETTINGCHANGE,
                        0,
                        area.as_ptr() as isize,
                        SMTO_ABORTIFHUNG,
                        1000,
                        null_mut(),
                    )
                };
            });
            if let Ok(sender) = sender {
                for _ in 0..50 {
                    if sender.is_finished() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }

        fn var(&self, name: &str) -> Option<String> {
            std::env::var(name).ok()
        }

        fn has_file(&self, path: &str) -> bool {
            // Not `is_file`: Store app aliases cannot be followed.
            fs::symlink_metadata(path).is_ok_and(|m| !m.is_dir())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::rc::Rc;

    const BIN: &str = r"C:\Fixture\.pi-aot\bin";

    #[derive(Default)]
    pub(super) struct State {
        value: RefCell<Option<Raw>>,
        machine: RefCell<Option<Raw>>,
        files: RefCell<Vec<&'static str>>,
        writes: Cell<usize>,
        announced: Cell<usize>,
        denied: Cell<bool>,
        /// Another program's writes: before our nth read from now, if any.
        races: RefCell<VecDeque<Option<Raw>>>,
    }

    #[derive(Clone, Default)]
    pub(super) struct Memory(Rc<State>);

    impl System for Memory {
        fn read(&self) -> io::Result<Option<Raw>> {
            if let Some(Some(raw)) = self.0.races.borrow_mut().pop_front() {
                *self.0.value.borrow_mut() = Some(raw);
            }
            Ok(self.0.value.borrow().clone())
        }
        fn write(&self, value: Option<&Raw>) -> io::Result<()> {
            if self.0.denied.get() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.0.writes.set(self.0.writes.get() + 1);
            *self.0.value.borrow_mut() = value.cloned();
            Ok(())
        }
        fn machine(&self) -> io::Result<Option<Raw>> {
            match &*self.0.machine.borrow() {
                Some(raw) => Ok(Some(raw.clone())),
                None => Err(io::ErrorKind::PermissionDenied.into()),
            }
        }
        fn announce(&self) {
            self.0.announced.set(self.0.announced.get() + 1);
        }
        fn var(&self, name: &str) -> Option<String> {
            match name {
                "HOME_DIR" => Some(r"C:\Fixture".into()),
                "PATH" => Some(format!(r"C:\Old;{BIN}")),
                "PATHEXT" => Some(".COM;.EXE;.CMD".into()),
                _ => None,
            }
        }
        fn has_file(&self, path: &str) -> bool {
            self.0.files.borrow().contains(&path)
        }
    }

    fn raw(kind: u32, text: &str) -> Raw {
        Value {
            kind,
            text: text.into(),
        }
        .encode()
    }

    struct Setup {
        root: tempfile::TempDir,
        mem: Memory,
        user: UserPath,
    }

    impl Setup {
        fn new(value: Option<Raw>) -> Self {
            let mem = Memory::default();
            *mem.0.value.borrow_mut() = value;
            Setup {
                root: tempfile::tempdir().unwrap(),
                user: UserPath(Box::new(mem.clone())),
                mem,
            }
        }
        fn add(&self) -> PathAdded {
            self.user.add(self.root.path(), Path::new(BIN))
        }
        fn remove(&self) -> PathRemoved {
            self.user.remove(self.root.path(), Path::new(BIN))
        }
        fn value(&self) -> Option<Raw> {
            self.mem.0.value.borrow().clone()
        }
        fn set(&self, kind: u32, text: &str) {
            *self.mem.0.value.borrow_mut() = Some(raw(kind, text));
        }
        fn recorded(&self) -> bool {
            self.root.path().join(RECORD).exists()
        }
    }

    fn changed() -> Added {
        Added::Changed(PLACE.into())
    }

    fn removed() -> PathRemoved {
        PathRemoved::Changed(PLACE.into())
    }

    #[test]
    fn install_twice_and_remove_restores_the_value() {
        let odd = r#"%USERPROFILE%\bin;;"C:\Größe 😀";C:\Other\;"#;
        for before in [
            None,
            Some(raw(REG_SZ, "")),
            Some(raw(REG_SZ, r"C:\100%\bin")),
            Some(raw(REG_EXPAND_SZ, odd)),
        ] {
            let s = Setup::new(before.clone());
            assert_eq!(s.add().change, changed());
            let value = Value::decode(s.value().as_ref()).unwrap();
            assert_eq!(value.text.split(';').next(), Some(BIN));
            assert_eq!(
                value.kind,
                before.as_ref().map_or(REG_EXPAND_SZ, |r| r.kind)
            );
            assert_eq!(s.add().change, Added::Already);
            assert_eq!((s.mem.0.writes.get(), s.mem.0.announced.get()), (1, 1));
            assert_eq!(s.remove(), removed());
            assert_eq!(s.value(), before);
            assert!(!s.recorded());
            assert_eq!(s.remove(), PathRemoved::Nothing);
            assert_eq!(s.mem.0.writes.get(), 2);
        }
    }

    #[test]
    fn an_entry_the_user_had_is_left_alone() {
        for entry in [
            r"C:\Other;c:\fixture\.PI-AOT\bin",
            r#""C:/Fixture/.pi-aot/bin/";C:\Other"#,
            r"C:\Other; %HOME_DIR%\.pi-aot\bin\ ",
        ] {
            let s = Setup::new(Some(raw(REG_EXPAND_SZ, entry)));
            assert_eq!(s.add().change, Added::Already, "{entry}");
            assert!(!s.recorded());
            assert_eq!(s.remove(), PathRemoved::Nothing);
            assert_eq!(s.value(), Some(raw(REG_EXPAND_SZ, entry)));
        }
        let s = Setup::new(Some(raw(REG_EXPAND_SZ, r"%PATH%;C:\Other")));
        assert_eq!(s.add().change, changed());
        // A plain string value is never expanded.
        let s = Setup::new(Some(raw(REG_SZ, r"%HOME_DIR%\.pi-aot\bin")));
        assert_eq!(s.add().change, changed());
    }

    #[test]
    fn case_folding_is_one_to_one() {
        assert!(!same(r"C:\GRÖSSE", r"c:\größe\"));
        assert!(same(r"C:\Ärger", r"c:\ärger\"));
    }

    #[test]
    fn unusual_data() {
        let bytes =
            |text: &str| -> Vec<u8> { text.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        let s = Setup::new(Some(Raw {
            kind: REG_SZ,
            data: bytes(r"C:\Other"),
        }));
        assert_eq!(s.add().change, changed(), "missing terminator");
        assert_eq!(s.value(), Some(raw(REG_SZ, &format!(r"{BIN};C:\Other"))));

        let mut odd = bytes("C:\\Other\0");
        odd.push(0);
        for (kind, data) in [
            (3, bytes("x\0")),
            (7, bytes("a\0b\0\0")),
            (REG_SZ, bytes("a\0b\0")),
            (REG_SZ, vec![0, 0xd8, 0, 0]),
            (REG_SZ, odd),
        ] {
            let before = Some(Raw { kind, data });
            let s = Setup::new(before.clone());
            assert!(matches!(s.add().change, Added::Manual { step, .. } if step.contains(BIN)));
            assert_eq!(s.value(), before);
            assert!(!s.recorded());
        }
    }

    #[test]
    fn length_limit() {
        let room = LIMIT - 1 - BIN.len() - 1;
        let s = Setup::new(Some(raw(REG_SZ, &"x".repeat(room))));
        assert_eq!(s.add().change, changed());
        let s = Setup::new(Some(raw(REG_SZ, &"x".repeat(room + 1))));
        assert!(matches!(s.add().change, Added::Manual { .. }));
        assert_eq!(s.mem.0.writes.get(), 0);
    }

    #[test]
    fn directory_spelling() {
        assert_eq!(entry_for(Path::new(r"\\?\C:\s\bin")).unwrap(), r"C:\s\bin");
        assert_eq!(entry_for(Path::new(r"C:/s\bin")).unwrap(), r"C:\s\bin");
        for bad in [
            r"C:\a;b\bin",
            r"C:\%a%\bin",
            r"relative\bin",
            r"\\?\Volume{a}\bin",
            r"\\?\C:\nul\bin",
        ] {
            let s = Setup::new(None);
            let got = s.user.add(s.root.path(), Path::new(bad));
            assert!(matches!(got.change, Added::Manual { .. }), "{bad}");
            assert_eq!(s.value(), None);
        }
    }

    #[test]
    fn removal_keeps_later_edits() {
        let s = Setup::new(None);
        s.add();
        s.set(REG_SZ, &format!(r"C:\New;{BIN};C:\Mid;{BIN}"));
        assert_eq!(s.remove(), removed());
        assert_eq!(
            s.value(),
            Some(raw(REG_SZ, &format!(r"C:\New;C:\Mid;{BIN}")))
        );

        let s = Setup::new(None);
        s.add();
        s.set(REG_SZ, r"C:\New");
        assert_eq!(s.remove(), PathRemoved::Nothing);
        assert!(!s.recorded());

        let s = Setup::new(None);
        s.add();
        s.set(REG_EXPAND_SZ, r"%HOME_DIR%\.pi-aot\bin");
        assert!(matches!(s.remove(), PathRemoved::Manual { .. }));
        assert_eq!(
            s.value(),
            Some(raw(REG_EXPAND_SZ, r"%HOME_DIR%\.pi-aot\bin"))
        );
        assert!(s.recorded());
    }

    #[test]
    fn interrupted_install() {
        let s = Setup::new(None);
        s.add();
        *s.mem.0.value.borrow_mut() = None;
        assert_eq!(s.remove(), PathRemoved::Nothing);
        s.add();
        *s.mem.0.value.borrow_mut() = None;
        assert_eq!(s.add().change, changed());
        assert_eq!(s.remove(), removed());
        assert_eq!(s.value(), None);
    }

    #[test]
    fn damaged_record() {
        let s = Setup::new(None);
        s.add();
        let before = s.value();
        fs::write(s.root.path().join(RECORD), "{").unwrap();
        assert!(matches!(s.remove(), PathRemoved::Manual { .. }));
        assert_eq!(s.value(), before);
    }

    #[test]
    fn denied_write_leaves_no_record() {
        let s = Setup::new(None);
        s.mem.0.denied.set(true);
        assert!(matches!(s.add().change, Added::Manual { .. }));
        assert!(!s.recorded());
        assert_eq!(s.mem.0.announced.get(), 0);
    }

    #[test]
    fn unrecordable_change_is_not_made() {
        let s = Setup::new(None);
        fs::create_dir(s.root.path().join(RECORD)).unwrap();
        assert!(matches!(s.add().change, Added::Manual { .. }));
        assert_eq!(s.mem.0.writes.get(), 0);
    }

    #[test]
    fn racing_writers() {
        let theirs = || Some(raw(REG_SZ, r"C:\Theirs"));
        let ours = Some(raw(REG_SZ, &format!(r"{BIN};C:\Theirs")));
        // Reads per attempt: first look, before the write, after the write.
        for races in [vec![None, theirs()], vec![None, None, theirs()]] {
            let s = Setup::new(Some(raw(REG_SZ, r"C:\Other")));
            s.mem.0.races.borrow_mut().extend(races);
            assert_eq!(s.add().change, changed());
            assert_eq!(s.value(), ours);
        }
        // Someone else adds the same directory just before our write.
        let s = Setup::new(None);
        s.mem.0.races.borrow_mut().extend([None, ours.clone()]);
        assert_eq!(s.add().change, Added::Already);
        assert!(!s.recorded());
        assert_eq!(s.remove(), PathRemoved::Nothing);
        assert_eq!(s.value(), ours);

        let s = Setup::new(None);
        for _ in 0..TRIES {
            s.mem.0.races.borrow_mut().extend([None, None, theirs()]);
        }
        assert!(matches!(s.add().change, Added::Manual { .. }));
        assert_eq!(s.value(), theirs());
        assert!(!s.recorded());

        let s = Setup::new(Some(raw(REG_SZ, r"C:\Other")));
        s.add();
        s.mem.0.races.borrow_mut().extend([None, None, ours]);
        assert_eq!(s.remove(), removed());
        assert_eq!(s.value(), theirs());
    }

    #[test]
    fn another_pi_ahead() {
        let s = Setup::new(None);
        s.mem.0.files.borrow_mut().extend([
            r"C:\Fixture\npm\pi.cmd",
            r"C:\Fixture\npm\pi.ps1",
            r"C:\User\pi.exe",
            r"relative\pi.exe",
        ]);
        // The machine Path is unreadable, and what follows the shim does not matter.
        s.set(REG_SZ, r"C:\User");
        assert_eq!(s.add().shadowed_by, None);
        s.set(REG_SZ, &format!(r"relative;C:\Empty;C:\User\;{BIN}"));
        let got = s.add();
        assert_eq!(got.change, Added::Already);
        assert_eq!(got.shadowed_by, Some(r"C:\User\pi.exe".into()));
        *s.mem.0.machine.borrow_mut() =
            Some(raw(REG_EXPAND_SZ, r#"%SystemRoot%;"%HOME_DIR%\npm""#));
        assert_eq!(s.add().shadowed_by, Some(r"C:\Fixture\npm\pi.ps1".into()));
        // Still true after the user follows the manual step.
        s.mem.0.value.borrow_mut().as_mut().unwrap().kind = 3;
        assert_eq!(s.add().shadowed_by, Some(r"C:\Fixture\npm\pi.ps1".into()));
    }

    #[test]
    fn expansion() {
        let var = |name: &str| (name == "A").then(|| "x".to_owned());
        for (text, want) in [
            ("%A%;%B%", "x;%B%"),
            ("%B%A%", "%Bx"),
            ("100%", "100%"),
            ("%%A%", "%x"),
        ] {
            assert_eq!(expand(text, var), want);
        }
    }

    #[test]
    fn unit_tests_get_synthetic_settings() {
        let root = tempfile::tempdir().unwrap();
        let bin = Path::new(BIN);
        for user in [UserPath::current(), UserPath::fixture(root.path())] {
            assert_eq!(user.add(root.path(), bin).change, changed());
            assert_eq!(user.remove(root.path(), bin), removed());
        }
    }
}
