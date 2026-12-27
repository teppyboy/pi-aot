//! A marked block in the shell startup file, following install/get.sh.
use super::{write_json, Added, PathAdded, PathRemoved};
use std::ffi::{OsStr, OsString};
use std::fs::{self, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{fchown, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

const BEGIN: &str = "# pi-aot shim PATH";
const END: &str = "# end pi-aot shim PATH";
const RECORD: &str = "shim-path.json";

pub(crate) struct UserPath {
    home: Option<PathBuf>,
    shell: Option<OsString>,
    zdotdir: Option<PathBuf>,
    config: Option<PathBuf>,
    path: OsString,
    macos: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Record {
    schema: u32,
    file: PathBuf,
    /// The exact inserted text, with the line break that separates it.
    block: String,
    created: bool,
}

/// Why nothing was changed, and what the user can do instead.
type Manual = (String, String);

struct Startup {
    fish: bool,
    file: PathBuf,
    /// Files where the user may have set PATH already.
    all: Vec<PathBuf>,
}

/// A startup file as it was when read, to notice a concurrent change.
#[derive(PartialEq)]
struct Seen {
    bytes: Vec<u8>,
    id: (u64, u64),
    owner: (u32, u32),
    mode: u32,
}

impl Seen {
    /// Refuses files that a replacement would damage.
    fn read(file: &Path) -> Result<Option<Self>, String> {
        let meta = match fs::symlink_metadata(file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other.map_err(|e| format!("cannot be read ({e})"))?,
        };
        if meta.is_symlink() {
            return Err("is a symbolic link".into());
        }
        if !meta.is_file() {
            return Err("is not a regular file".into());
        }
        if meta.nlink() > 1 {
            return Err("has more than one hard link".into());
        }
        fs::OpenOptions::new()
            .append(true)
            .open(file)
            .map_err(|e| format!("cannot be written ({e})"))?;
        Ok(Some(Seen {
            bytes: fs::read(file).map_err(|e| format!("cannot be read ({e})"))?,
            id: (meta.dev(), meta.ino()),
            owner: (meta.uid(), meta.gid()),
            mode: meta.mode() & 0o7777,
        }))
    }
}

impl UserPath {
    /// The real user's settings. Unit tests get none, so they cannot reach HOME.
    pub fn current() -> Self {
        let var = |key| std::env::var_os(key).filter(|v| !v.is_empty() && !cfg!(test));
        UserPath {
            home: var("HOME").map(Into::into),
            shell: var("SHELL"),
            zdotdir: var("ZDOTDIR").map(Into::into),
            config: var("XDG_CONFIG_HOME").map(Into::into),
            path: var("PATH").unwrap_or_default(),
            macos: cfg!(target_os = "macos"),
        }
    }

    /// Synthetic settings below `dir`, for tests.
    #[cfg(test)]
    pub fn fixture(dir: &Path) -> Self {
        UserPath {
            home: Some(dir.into()),
            shell: Some("/bin/bash".into()),
            zdotdir: None,
            config: None,
            path: dir.join("other").into(),
            macos: false,
        }
    }

    /// Put `bin` first for new terminals and record the change under `root`.
    pub fn add(&self, root: &Path, bin: &Path) -> PathAdded {
        let (change, shadowed_by) = self
            .try_add(root, bin)
            .unwrap_or_else(|(reason, step)| (Added::Manual { reason, step }, None));
        PathAdded {
            change,
            shadowed_by,
        }
    }

    /// Undo only the change recorded under `root`.
    pub fn remove(&self, root: &Path, _bin: &Path) -> PathRemoved {
        let undone = record(root).and_then(|old| match old {
            Some(old) => Ok(self.undo(root, &old)?.then(|| self.name(&old.file))),
            None => Ok(None),
        });
        match undone {
            Ok(Some(place)) => PathRemoved::Changed(place),
            Ok(None) => PathRemoved::Nothing,
            Err((reason, step)) => PathRemoved::Manual { reason, step },
        }
    }

    fn try_add(&self, root: &Path, bin: &Path) -> Result<(Added, Option<PathBuf>), Manual> {
        let Some(dir) = bin
            .to_str()
            .filter(|d| d.starts_with('/') && !d.contains([':', '\n']))
        else {
            return Err((
                format!("PATH cannot hold {} safely.", bin.display()),
                "Set PI_AOT_HOME to an absolute UTF-8 path without colons or line breaks, then run pi-aot shim install again.".into(),
            ));
        };
        let Some(startup) = self.startup() else {
            return Err((
                "Pi AOT does not know the startup file of your shell.".into(),
                format!("Put {dir} first on PATH in your shell configuration."),
            ));
        };
        // Edit what a link leads to, such as a dotfiles checkout, and keep the link.
        let file = &fs::canonicalize(&startup.file)
            .ok()
            .filter(|_| startup.file.is_symlink())
            .unwrap_or_else(|| startup.file.clone());
        let (line, block) = entry(startup.fish, dir);
        let manual = |why: String| {
            let reason = format!("{} {why}. Put this line at its end:", self.name(file));
            (reason, line.clone())
        };

        let text = contents(file).map_err(|e| manual(format!("cannot be read ({e})")))?;
        if let Some(at) = find(&text, &block) {
            // Only text after the block can put another directory ahead of it.
            let last = text[at + block.len()..].trim_ascii().is_empty();
            let other = if last {
                None
            } else {
                self.ahead(bin).flatten()
            };
            return Ok((Added::Already, other));
        }
        // PATH alone may come from this session, so a startup file must agree.
        // When in doubt the block is added, which is harmless.
        if self.ahead(bin) == Some(None) && startup.all.iter().any(|f| self.sets(f, dir)) {
            return Ok((Added::Already, None));
        }

        Seen::read(file).map_err(manual)?;
        if let Some(old) = record(root)? {
            self.undo(root, &old).map_err(|(reason, step)| {
                (
                    reason,
                    format!("{step} Then run pi-aot shim install again."),
                )
            })?;
        }
        let seen = Seen::read(file).map_err(manual)?;
        let mut bytes = seen.as_ref().map_or(Vec::new(), |s| s.bytes.clone());
        let block = if bytes.is_empty() {
            block
        } else {
            format!("\n{block}")
        };
        bytes.extend(block.as_bytes());
        // Recorded first: a record without its block is redone or dropped later.
        let record = Record {
            schema: 1,
            file: file.clone(),
            block,
            created: seen.is_none(),
        };
        write_json(&root.join(RECORD), &record)
            .map_err(|e| manual(format!("was not changed ({})", e.cause)))?;
        if let Err(why) = replace(file, seen.as_ref(), &bytes) {
            let _ = fs::remove_file(root.join(RECORD));
            return Err(manual(why));
        }
        Ok((Added::Changed(self.name(file)), None))
    }

    /// True if the block was removed now, false if it was already gone.
    fn undo(&self, root: &Path, old: &Record) -> Result<bool, Manual> {
        let name = self.name(&old.file);
        let manual = |why: String| {
            (
                format!("{name} {why}."),
                format!("Delete the lines from \"{BEGIN}\" to \"{END}\" in {name}."),
            )
        };
        let text = contents(&old.file).map_err(|e| manual(format!("cannot be read ({e})")))?;
        let lines = old.block.trim_start_matches('\n');
        let removed = if let Some(mut start) = find(&text, lines) {
            let end = start + lines.len();
            let seen = Seen::read(&old.file).map_err(manual)?;
            if seen.as_ref().is_none_or(|s| s.bytes != text) {
                return Err(manual("changed while it was being edited".into()));
            }
            // Keep the separator if it now ends a line before the user's later text.
            if old.block.starts_with('\n')
                && start > 0
                && (end == text.len() || start == 1 || text[start - 2] == b'\n')
            {
                start -= 1;
            }
            let rest = [&text[..start], &text[end..]].concat();
            if old.created && rest.is_empty() {
                fs::remove_file(&old.file)
                    .map_err(|e| manual(format!("cannot be removed ({e})")))?;
            } else {
                replace(&old.file, seen.as_ref(), &rest).map_err(manual)?;
            }
            true
        } else if position(&text, &BEGIN[2..]).is_some() {
            return Err(manual("has an edited Pi AOT entry".into()));
        } else {
            false
        };
        let _ = fs::remove_file(root.join(RECORD));
        Ok(removed)
    }

    fn startup(&self) -> Option<Startup> {
        let home = self.home.as_ref()?;
        let shell = self.shell.as_deref().unwrap_or(OsStr::new("sh"));
        let shell = Path::new(shell).file_name()?.to_str()?;
        let (dir, name, all): (PathBuf, &str, &[&str]) = match shell {
            "bash" => {
                let login = [".bash_profile", ".bash_login", ".profile"];
                let name = if self.macos {
                    let found = login.into_iter().find(|f| home.join(f).is_file());
                    found.unwrap_or(login[0])
                } else {
                    ".bashrc"
                };
                let all = &[".bashrc", ".bash_profile", ".bash_login", ".profile"];
                (home.clone(), name, all)
            }
            "zsh" => (
                self.zdotdir.as_ref().unwrap_or(home).clone(),
                ".zshrc",
                &[".zshenv", ".zprofile", ".zshrc", ".zlogin"],
            ),
            "fish" => (
                self.config
                    .clone()
                    .unwrap_or_else(|| home.join(".config"))
                    .join("fish"),
                "config.fish",
                &["config.fish", "fish_variables"],
            ),
            "sh" | "dash" | "ash" | "ksh" | "mksh" => (home.clone(), ".profile", &[".profile"]),
            _ => return None,
        };
        dir.is_absolute().then(|| Startup {
            fish: shell == "fish",
            file: dir.join(name),
            all: all.iter().map(|f| dir.join(f)).collect(),
        })
    }

    /// Whether `file` has a line of the user's own that puts `dir` on PATH.
    fn sets(&self, file: &Path, dir: &str) -> bool {
        let mut forms = vec![dir.to_string()];
        let below = self
            .home
            .as_ref()
            .and_then(|h| Path::new(dir).strip_prefix(h).ok());
        if let Some(rel) = below.and_then(Path::to_str) {
            forms.extend(["$HOME", "${HOME}", "\"$HOME\"", "~"].map(|h| format!("{h}/{rel}")));
        }
        let text = contents(file).unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        let mut ours = false;
        text.lines().any(|line| {
            let line = line.trim();
            ours = (ours || line == BEGIN) && line != END;
            !ours
                && !line.starts_with('#')
                && line.to_ascii_lowercase().contains("path")
                && forms.iter().any(|form| {
                    line.match_indices(form.as_str()).any(|(at, _)| {
                        let next = line[at + form.len()..].chars().next();
                        next.is_none_or(|c| ":;\"')\\ \t".contains(c))
                    })
                })
        })
    }

    /// Another `pi` found before `bin` on this process's PATH; None if `bin` is not on it.
    fn ahead(&self, bin: &Path) -> Option<Option<PathBuf>> {
        let shim = fs::canonicalize(bin.join("pi")).ok();
        let mut other = None;
        for dir in std::env::split_paths(&self.path) {
            if dir == bin {
                return Some(other);
            }
            let file = dir.join("pi");
            let runs = fs::metadata(&file).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0);
            if other.is_none() && dir.is_absolute() && runs && fs::canonicalize(&file).ok() != shim
            {
                other = Some(file);
            }
        }
        None
    }

    fn name(&self, file: &Path) -> String {
        match self.home.as_ref().and_then(|h| file.strip_prefix(h).ok()) {
            Some(rel) => format!("~/{}", rel.display()),
            None => file.display().to_string(),
        }
    }
}

/// The single line for a manual edit, and the marked block.
fn entry(fish: bool, dir: &str) -> (String, String) {
    if fish {
        // --path changes this session's PATH, not the universal fish_user_paths.
        let dir = dir.replace('\\', "\\\\").replace('\'', "\\'");
        let line = format!("fish_add_path --path --move --prepend '{dir}'");
        let block = format!("{BEGIN}\n{line}\n{END}\n");
        return (line, block);
    }
    let dir = format!("'{}'", dir.replace('\'', "'\\''"));
    // Moves the directory to the front, so nested shells do not grow PATH.
    let block = format!(
        r#"{BEGIN}
_pi_aot_bin={dir}
_pi_aot_path=":${{PATH-}}:"
case $_pi_aot_path in
    *:"$_pi_aot_bin":*) _pi_aot_path=${{_pi_aot_path%%:"$_pi_aot_bin":*}}:${{_pi_aot_path#*:"$_pi_aot_bin":}} ;;
esac
_pi_aot_path=${{_pi_aot_path#:}}
_pi_aot_path=${{_pi_aot_path%:}}
export PATH="$_pi_aot_bin${{_pi_aot_path:+:$_pi_aot_path}}"
unset _pi_aot_bin _pi_aot_path
{END}
"#
    );
    (format!("export PATH={dir}\"${{PATH:+:$PATH}}\""), block)
}

fn record(root: &Path) -> Result<Option<Record>, Manual> {
    let file = root.join(RECORD);
    let bytes = match fs::read(&file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other.unwrap_or_default(),
    };
    match serde_json::from_slice::<Record>(&bytes) {
        Ok(r) if r.schema == 1 && r.block.trim_start_matches('\n').starts_with(BEGIN) => {
            Ok(Some(r))
        }
        _ => Err((
            format!("The PATH record {} is not readable.", file.display()),
            format!("Delete it, and any lines from \"{BEGIN}\" to \"{END}\" in your shell startup file."),
        )),
    }
}

/// The text of a regular file, through links; empty if there is none.
fn contents(file: &Path) -> io::Result<Vec<u8>> {
    match fs::metadata(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Ok(meta) if !meta.is_file() => Err(io::Error::other("not a regular file")),
        Ok(_) => fs::read(file),
        Err(e) => Err(e),
    }
}

fn position(text: &[u8], part: &str) -> Option<usize> {
    text.windows(part.len()).position(|w| w == part.as_bytes())
}

/// Where `block` stands on its own lines.
fn find(text: &[u8], block: &str) -> Option<usize> {
    position(text, block).filter(|&at| at == 0 || text[at - 1] == b'\n')
}

fn replace(file: &Path, seen: Option<&Seen>, bytes: &[u8]) -> Result<(), String> {
    let failed = |e: io::Error| format!("cannot be replaced ({e})");
    let dir = file.parent().unwrap_or(Path::new("/"));
    let mut builder = tempfile::Builder::new();
    builder.prefix(".pi-aot-");
    let new = Permissions::from_mode(0o666);
    if seen.is_none() {
        fs::create_dir_all(dir).map_err(failed)?;
        builder.permissions(new);
    }
    let mut staged = builder.tempfile_in(dir).map_err(failed)?;
    staged.write_all(bytes).map_err(failed)?;
    if let Some(seen) = seen {
        let meta = staged.as_file().metadata().map_err(failed)?;
        if (meta.uid(), meta.gid()) != seen.owner {
            fchown(staged.as_file(), Some(seen.owner.0), Some(seen.owner.1)).map_err(failed)?;
        }
        staged
            .as_file()
            .set_permissions(Permissions::from_mode(seen.mode))
            .map_err(failed)?;
    }
    staged.as_file().sync_all().map_err(failed)?;
    // shortcut: a write between this check and the rename is lost; needs an atomic exchange.
    if Seen::read(file)?.as_ref() != seen {
        return Err("changed while it was being edited".into());
    }
    match seen {
        Some(_) => staged.persist(file),
        None => staged.persist_noclobber(file),
    }
    .map(drop)
    .map_err(|e| failed(e.error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    const ORIGINAL: &[u8] = b"# keep \xff\r\nexport FOO=1";

    struct Case {
        dir: tempfile::TempDir,
        root: PathBuf,
        bin: PathBuf,
        user: UserPath,
    }

    /// A shim below `name`, and another `pi` in `other`.
    fn case(name: &str) -> Case {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(name);
        let bin = root.join("bin");
        for d in [&bin, &dir.path().join("other")] {
            fs::create_dir_all(d).unwrap();
            fs::write(d.join("pi"), "#!/bin/sh\n").unwrap();
            fs::set_permissions(d.join("pi"), Permissions::from_mode(0o755)).unwrap();
        }
        let user = UserPath::fixture(dir.path());
        Case {
            dir,
            root,
            bin,
            user,
        }
    }

    impl Case {
        fn file(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }
        fn add(&self) -> PathAdded {
            self.user.add(&self.root, &self.bin)
        }
        fn remove(&self) -> PathRemoved {
            self.user.remove(&self.root, &self.bin)
        }
        fn recorded(&self) -> bool {
            self.root.join(RECORD).exists()
        }
        fn shell(&self, program: &str, args: &[&str], path: &str) -> String {
            let out = Command::new(program)
                .args(args)
                .env_clear()
                .env("HOME", self.dir.path())
                .env("PATH", path)
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap()
        }
        fn path(&self) -> String {
            format!("{}:/usr/bin:/bin", self.file("other").display())
        }
        /// The `pi` and PATH of a new interactive bash.
        fn terminal(&self, path: &str) -> (String, String) {
            let out = self.shell("bash", &["-ic", "type -P pi; printf %s \"$PATH\""], path);
            let (pi, path) = out.split_once('\n').unwrap();
            (pi.into(), path.into())
        }
    }

    fn changed(name: &str) -> PathAdded {
        PathAdded {
            change: Added::Changed(name.into()),
            shadowed_by: None,
        }
    }

    const ALREADY: PathAdded = PathAdded {
        change: Added::Already,
        shadowed_by: None,
    };

    fn manual(added: PathAdded) -> (String, String) {
        match added.change {
            Added::Manual { reason, step } => (reason, step),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn shim_wins_in_real_shells() {
        for name in ["state", "a b $(false) `x` ' '' \" \\ * } é"] {
            let c = case(name);
            let shim = c.bin.join("pi").to_str().unwrap().to_string();
            let bin = c.bin.to_str().unwrap();
            let rc = c.file(".bashrc");
            let other = c.file("other").display().to_string();
            fs::write(
                &rc,
                format!("# pi-aot PATH\nexport PATH=\"{other}:$PATH\"\nset -u\n"),
            )
            .unwrap();
            assert!(c.terminal(&c.path()).0.starts_with(&other));
            assert_eq!(c.add(), changed("~/.bashrc"));
            let (pi, first) = c.terminal(&c.path());
            assert_eq!(pi, shim);
            assert!(first.starts_with(&format!("{bin}:{other}:")));
            let nested = c.terminal(&first).1;
            assert_eq!(nested.matches(bin).count(), 1);
            assert_eq!(c.terminal(&format!("{}:{bin}", c.path())).0, shim);

            let script = ". \"$1\"; . \"$1\"; printf %s \"$PATH\"";
            let args = ["-c", script, "sh", rc.to_str().unwrap()];
            let path = c.shell("/bin/sh", &args, &c.path());
            assert!(path.starts_with(&format!("{bin}:")), "{path}");
            assert_eq!(path.matches(bin).count(), 1);

            let line = entry(false, bin).0;
            let args = ["-c", &format!("{line}; printf %s \"$PATH\"")];
            assert_eq!(c.shell("/bin/sh", &args, "/x"), format!("{bin}:/x"));
        }
    }

    #[test]
    fn block_keeps_the_rest_of_path() {
        let c = case("state");
        let bin = c.bin.to_str().unwrap();
        let block = entry(false, bin).1;
        let script = format!("{block}printf %s \"$PATH\"");
        for (before, after) in [
            ("", bin.to_string()),
            (bin, bin.to_string()),
            ("/a:/b:", format!("{bin}:/a:/b:")),
            (&format!("/a:{bin}:/b"), format!("{bin}:/a:/b")),
            (&format!("/a:{bin}2"), format!("{bin}:/a:{bin}2")),
        ] {
            assert_eq!(c.shell("/bin/sh", &["-c", &script], before), after);
        }
    }

    #[test]
    fn install_twice_and_remove_restores_the_bytes() {
        for original in [ORIGINAL, b"a\n", b"", b"\n", b"a\n\n"] {
            let c = case("state");
            let rc = c.file(".bashrc");
            fs::write(&rc, original).unwrap();
            fs::set_permissions(&rc, Permissions::from_mode(0o640)).unwrap();
            assert_eq!(c.add(), changed("~/.bashrc"));
            let edited = fs::read(&rc).unwrap();
            assert!(edited.starts_with(original));
            assert_eq!(c.add(), ALREADY);
            assert_eq!(fs::read(&rc).unwrap(), edited);
            assert_eq!(rc.metadata().unwrap().mode() & 0o777, 0o640);
            assert_eq!(c.remove(), PathRemoved::Changed("~/.bashrc".into()));
            assert_eq!(fs::read(&rc).unwrap(), original);
            assert_eq!(rc.metadata().unwrap().mode() & 0o777, 0o640);
            assert!(!c.recorded());
            assert_eq!(c.remove(), PathRemoved::Nothing);
        }
    }

    #[test]
    fn created_file_is_removed_only_when_empty() {
        let c = case("state");
        let rc = c.file(".bashrc");
        c.add();
        c.remove();
        assert!(!rc.exists());
        c.add();
        let mut text = fs::read(&rc).unwrap();
        text.extend(b"mine");
        fs::write(&rc, text).unwrap();
        c.remove();
        assert_eq!(fs::read(&rc).unwrap(), b"mine");
    }

    #[test]
    fn later_text_stays_on_its_own_line() {
        let c = case("state");
        let rc = c.file(".bashrc");
        fs::write(&rc, "a").unwrap();
        c.add();
        let mut text = fs::read(&rc).unwrap();
        text.extend(b"b\n");
        fs::write(&rc, text).unwrap();
        c.remove();
        assert_eq!(fs::read(&rc).unwrap(), b"a\nb\n");
    }

    #[test]
    fn edited_block_is_left_alone() {
        let c = case("state");
        let rc = c.file(".bashrc");
        c.add();
        let text = fs::read_to_string(&rc).unwrap().replace("unset", "# unset");
        fs::write(&rc, &text).unwrap();
        let PathRemoved::Manual { step, .. } = c.remove() else {
            panic!()
        };
        assert!(step.contains(BEGIN) && step.contains("~/.bashrc"));
        assert!(manual(c.add()).0.contains("edited"));
        assert_eq!(fs::read_to_string(&rc).unwrap(), text);
        fs::write(&rc, "").unwrap();
        assert_eq!(c.remove(), PathRemoved::Nothing);
        assert!(!c.recorded());
    }

    #[test]
    fn existing_entry_of_the_user() {
        let mut c = case("state");
        let rc = c.file(".bashrc");
        let first = format!("{}:{}", c.bin.display(), c.path());
        // Only this session has it.
        c.user.path = first.clone().into();
        for (text, own) in [
            ("# export PATH=\"$HOME/state/bin:$PATH\"\n", false),
            ("export PATH=\"$HOME/state/bin2:$PATH\"\n", false),
            ("export PATH=\"$HOME/state/bin:$PATH\"\n", true),
            ("PATH=~/state/bin:$PATH\n", true),
        ] {
            fs::write(&rc, text).unwrap();
            assert_eq!(c.add() == ALREADY, own, "{text}");
            assert_eq!(c.recorded(), !own);
            c.remove();
            assert_eq!(fs::read_to_string(&rc).unwrap(), text);
        }
        // The entry exists but another pi comes first.
        c.user.path = format!("{}:{}", c.path(), c.bin.display()).into();
        assert_eq!(c.add(), changed("~/.bashrc"));
        assert_eq!(c.terminal(&c.path()).0, c.bin.join("pi").to_str().unwrap());
        assert_eq!(c.add(), ALREADY);
    }

    #[test]
    fn later_entry_that_wins_is_named() {
        let mut c = case("state");
        let rc = c.file(".bashrc");
        c.add();
        let mut text = fs::read_to_string(&rc).unwrap();
        text += "export PATH=\"$HOME/other:$PATH\"\n";
        fs::write(&rc, text).unwrap();
        let (pi, path) = c.terminal(&c.path());
        assert_eq!(Path::new(&pi), c.file("other/pi"));
        c.user.path = path.into();
        assert_eq!(c.add().shadowed_by, Some(c.file("other/pi")));
    }

    #[test]
    fn unsafe_files_are_refused() {
        let c = case("state");
        let rc = c.file(".bashrc");
        let refused = |why: &str| {
            let (reason, step) = manual(c.add());
            assert!(
                reason.contains("~/.bashrc") && reason.contains(why),
                "{reason}"
            );
            assert_eq!(step, entry(false, c.bin.to_str().unwrap()).0);
            assert!(!c.recorded());
        };
        fs::write(c.file("real"), ORIGINAL).unwrap();
        std::os::unix::fs::symlink(c.file("missing"), &rc).unwrap();
        refused("symbolic link");
        fs::remove_file(&rc).unwrap();
        fs::hard_link(c.file("real"), &rc).unwrap();
        refused("hard link");
        fs::remove_file(&rc).unwrap();
        fs::create_dir(&rc).unwrap();
        refused("not a regular file");
        fs::remove_dir(&rc).unwrap();
        fs::write(&rc, ORIGINAL).unwrap();
        fs::set_permissions(&rc, Permissions::from_mode(0o400)).unwrap();
        // Root can write anything.
        if fs::OpenOptions::new().append(true).open(&rc).is_err() {
            refused("cannot be written");
        }
        assert_eq!(fs::read(&rc).unwrap(), ORIGINAL);
        assert_eq!(fs::read(c.file("real")).unwrap(), ORIGINAL);
    }

    #[test]
    fn linked_startup_file_is_edited_in_place() {
        let c = case("state");
        let (rc, real) = (c.file(".bashrc"), c.file("dotfiles/bashrc"));
        fs::create_dir(c.file("dotfiles")).unwrap();
        fs::write(&real, ORIGINAL).unwrap();
        std::os::unix::fs::symlink("dotfiles/bashrc", &rc).unwrap();
        assert!(matches!(c.add().change, Added::Changed(_)));
        assert!(rc.is_symlink() && fs::read(&real).unwrap().len() > ORIGINAL.len());
        assert_eq!(c.terminal(&c.path()).0, c.bin.join("pi").to_str().unwrap());
        assert_eq!(c.add(), ALREADY);
        assert!(matches!(c.remove(), PathRemoved::Changed(_)));
        assert!(rc.is_symlink());
        assert_eq!(fs::read(&real).unwrap(), ORIGINAL);
    }

    #[test]
    fn removal_refuses_a_file_that_became_a_link() {
        let c = case("state");
        let rc = c.file(".bashrc");
        c.add();
        fs::rename(&rc, c.file("real")).unwrap();
        std::os::unix::fs::symlink(c.file("real"), &rc).unwrap();
        assert!(matches!(c.remove(), PathRemoved::Manual { .. }));
        assert!(rc.is_symlink() && c.recorded());
    }

    #[test]
    fn concurrent_change_is_kept() {
        let c = case("state");
        let rc = c.file(".bashrc");
        fs::write(&rc, "a\n").unwrap();
        let seen = Seen::read(&rc).unwrap();
        fs::write(&rc, "a\nb\n").unwrap();
        assert!(replace(&rc, seen.as_ref(), b"ours").is_err());
        assert!(replace(&rc, None, b"ours").is_err());
        assert_eq!(fs::read(&rc).unwrap(), b"a\nb\n");
    }

    #[test]
    fn interrupted_edits_recover() {
        let c = case("state");
        let rc = c.file(".bashrc");
        c.add();
        // Recorded as created, but the edit never happened and the user made the file.
        fs::write(&rc, "").unwrap();
        assert_eq!(c.add(), changed("~/.bashrc"));
        c.remove();
        assert!(rc.exists());
        // A lost record leaves the block unclaimed.
        c.add();
        fs::remove_file(c.root.join(RECORD)).unwrap();
        assert_eq!(c.add(), ALREADY);
        assert_eq!(c.remove(), PathRemoved::Nothing);
        // A damaged record stops both.
        fs::write(
            c.root.join(RECORD),
            r#"{"schema":1,"file":"/x","block":"","created":true}"#,
        )
        .unwrap();
        assert!(matches!(c.remove(), PathRemoved::Manual { .. }));
        fs::write(&rc, "").unwrap();
        manual(c.add());
        assert_eq!(fs::read(&rc).unwrap(), b"");
    }

    #[test]
    fn another_shell_moves_the_entry() {
        let mut c = case("state");
        fs::write(c.file(".bashrc"), ORIGINAL).unwrap();
        c.add();
        c.user.shell = Some("/bin/zsh".into());
        fs::create_dir(c.file(".zshrc")).unwrap();
        manual(c.add());
        assert_ne!(fs::read(c.file(".bashrc")).unwrap(), ORIGINAL);
        fs::remove_dir(c.file(".zshrc")).unwrap();
        assert_eq!(c.add(), changed("~/.zshrc"));
        assert_eq!(fs::read(c.file(".bashrc")).unwrap(), ORIGINAL);
        assert_eq!(c.remove(), PathRemoved::Changed("~/.zshrc".into()));
        assert!(!c.file(".zshrc").exists());
    }

    #[test]
    fn startup_files_follow_the_installer() {
        let mut c = case("state");
        let mut check = |shell: &str, macos: bool, file: &str| {
            c.user.shell = (!shell.is_empty()).then(|| shell.into());
            c.user.macos = macos;
            let found = c.user.startup().map(|s| c.user.name(&s.file));
            assert_eq!(
                found.as_deref(),
                (!file.is_empty()).then_some(file),
                "{shell}"
            );
        };
        check("/usr/bin/bash", false, "~/.bashrc");
        check("bash", true, "~/.bash_profile");
        check("zsh", true, "~/.zshrc");
        check("fish", false, "~/.config/fish/config.fish");
        check("dash", false, "~/.profile");
        check("ksh", true, "~/.profile");
        check("", false, "~/.profile");
        check("nu", false, "");
        fs::write(c.file(".profile"), "").unwrap();
        c.user.shell = Some("bash".into());
        c.user.macos = true;
        assert_eq!(c.add(), changed("~/.profile"));
        c.remove();

        c.user.shell = Some("zsh".into());
        c.user.zdotdir = Some(c.file("z"));
        assert_eq!(c.add(), changed("~/z/.zshrc"));
        c.user.shell = Some("fish".into());
        c.user.config = Some(c.file("x"));
        assert_eq!(c.add(), changed("~/x/fish/config.fish"));
        c.user.config = Some("relative".into());
        manual(c.add());
        c.user.home = None;
        manual(c.add());
        assert!(UserPath::current().home.is_none());
    }

    #[test]
    fn fish_entry_leaves_no_universal_variable() {
        let (line, block) = entry(true, r"/a 'b\$c");
        assert_eq!(line, r"fish_add_path --path --move --prepend '/a \'b\\$c'");
        assert_eq!(block, format!("{BEGIN}\n{line}\n{END}\n"));
    }

    #[test]
    fn directories_path_cannot_hold() {
        use std::os::unix::ffi::OsStrExt;
        let c = case("state");
        for bin in [
            Path::new("/a:b/bin"),
            Path::new("/a\nb/bin"),
            Path::new("a/bin"),
            Path::new(OsStr::from_bytes(b"/\xff/bin")),
        ] {
            let (_, step) = manual(c.user.add(&c.root, bin));
            assert!(step.contains("PI_AOT_HOME"));
        }
        assert!(!c.file(".bashrc").exists() && !c.recorded());
    }
}
