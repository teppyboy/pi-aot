use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command as ProcessCommand;

use serde::{Deserialize, Serialize};

use crate::model::{Error, Result};

const TASK_ID: &str = "pi-aot-daily";
const LAUNCHD_LABEL: &str = "dev.pi-aot.daily";
const DAILY_VERB: &str = "daily";
const SYSTEMD_SERVICE: &str = "pi-aot-daily.service";
const SYSTEMD_TIMER: &str = "pi-aot-daily.timer";
const LAUNCHD_PLIST: &str = "dev.pi-aot.daily.plist";

const SYSTEMD_SERVICE_TEMPLATE: &str = include_str!("../scheduler/systemd/pi-aot-daily.service");
const SYSTEMD_TIMER_TEMPLATE: &str = include_str!("../scheduler/systemd/pi-aot-daily.timer");
const LAUNCHD_TEMPLATE: &str = include_str!("../scheduler/launchd/dev.pi-aot.daily.plist");
const WINDOWS_TEMPLATE: &str = include_str!("../scheduler/windows/pi-aot-daily.xml");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Platform {
    Systemd,
    Launchd,
    Windows,
}

impl Platform {
    fn as_str(self) -> &'static str {
        match self {
            Self::Systemd => "systemd",
            Self::Launchd => "launchd",
            Self::Windows => "windows",
        }
    }
}

fn unavailable(platform: &str, cause: impl std::fmt::Display) -> Error {
    Error::new(
        "scheduler",
        format!(
            "daily scheduler unavailable for {platform}: {cause}; retry with `pi-aot setup` or run `pi-aot daily` manually"
        ),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Layout {
    systemd_dir: Option<PathBuf>,
    launchd_dir: Option<PathBuf>,
    windows_xml: Option<PathBuf>,
    uid: u32,
}

impl Layout {
    fn from_env(root: &Path) -> Self {
        let home = nonempty_env("HOME").map(PathBuf::from);
        let xdg = nonempty_env("XDG_CONFIG_HOME").map(PathBuf::from);
        Self {
            systemd_dir: xdg
                .map(|path| path.join("systemd").join("user"))
                .or_else(|| {
                    home.as_ref()
                        .map(|path| path.join(".config").join("systemd").join("user"))
                }),
            launchd_dir: home.map(|path| path.join("Library").join("LaunchAgents")),
            windows_xml: Some(root.join("scheduler").join(format!("{TASK_ID}.xml"))),
            uid: current_uid(),
        }
    }
}

fn nonempty_env(name: &str) -> Option<std::ffi::OsString> {
    env::var_os(name).filter(|value| !value.is_empty())
}

#[cfg(unix)]
fn current_uid() -> u32 {
    unsafe { libc::getuid() }
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileSpec {
    path: PathBuf,
    content: String,
}

impl FileSpec {
    fn bytes(&self, platform: Platform) -> std::borrow::Cow<'_, [u8]> {
        if platform == Platform::Windows {
            // schtasks reads the XML as wide text before parsing its declaration.
            std::iter::once(0xfeff)
                .chain(self.content.encode_utf16())
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>()
                .into()
        } else {
            self.content.as_bytes().into()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Invocation {
    program: String,
    args: Vec<String>,
    ignore_failure: bool,
}

impl Invocation {
    fn new(program: &str, args: &[&str], ignore_failure: bool) -> Self {
        Self {
            program: program.to_string(),
            args: args.iter().map(|arg| (*arg).to_string()).collect(),
            ignore_failure,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RenderedSet {
    platform: Platform,
    task_id: &'static str,
    command: Vec<String>,
    files: Vec<FileSpec>,
    activate: Vec<Invocation>,
    deactivate: Vec<Invocation>,
}

fn absolute_text(path: &Path, platform: Platform, field: &str) -> Result<String> {
    if !path.is_absolute() {
        return Err(unavailable(
            platform.as_str(),
            format!("{field} must be an absolute path"),
        ));
    }
    path.to_str()
        .map(|text| text.to_string())
        .ok_or_else(|| unavailable(platform.as_str(), format!("{field} is not valid UTF-8")))
}

fn systemd_quote(value: &str, platform: Platform) -> Result<String> {
    if value.is_empty() || value.chars().any(|ch| ch.is_control()) {
        return Err(unavailable(
            platform.as_str(),
            "executable path contains unsupported characters",
        ));
    }
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '%' => quoted.push_str("%%"),
            '$' => quoted.push_str("$$"),
            _ => quoted.push(ch),
        }
    }
    quoted.push('"');
    Ok(quoted)
}

fn xml_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn render(platform: Platform, exe: &Path, layout: &Layout) -> Result<RenderedSet> {
    let exe_text = absolute_text(exe, platform, "executable path")?;
    let command = vec![exe_text.clone(), DAILY_VERB.to_string()];
    match platform {
        Platform::Systemd => {
            let dir = layout
                .systemd_dir
                .as_deref()
                .ok_or_else(|| unavailable(platform.as_str(), "no user config directory"))?;
            absolute_text(dir, platform, "systemd user directory")?;
            let service_path = dir.join(SYSTEMD_SERVICE);
            let timer_path = dir.join(SYSTEMD_TIMER);
            let exec_start = format!("{} {}", systemd_quote(&exe_text, platform)?, DAILY_VERB);
            let service = SYSTEMD_SERVICE_TEMPLATE.replace("{{COMMAND}}", &exec_start);
            let files = vec![
                FileSpec {
                    path: service_path,
                    content: service,
                },
                FileSpec {
                    path: timer_path,
                    content: SYSTEMD_TIMER_TEMPLATE.to_string(),
                },
            ];
            let activate = vec![
                Invocation::new("systemctl", &["--user", "daemon-reload"], false),
                Invocation::new(
                    "systemctl",
                    &["--user", "enable", "--now", SYSTEMD_TIMER],
                    false,
                ),
            ];
            let deactivate = vec![
                Invocation::new(
                    "systemctl",
                    &["--user", "disable", "--now", SYSTEMD_TIMER],
                    false,
                ),
                Invocation::new("systemctl", &["--user", "daemon-reload"], false),
            ];
            Ok(RenderedSet {
                platform,
                task_id: TASK_ID,
                command,
                files,
                activate,
                deactivate,
            })
        }
        Platform::Launchd => {
            let dir = layout
                .launchd_dir
                .as_deref()
                .ok_or_else(|| unavailable(platform.as_str(), "no user LaunchAgents directory"))?;
            absolute_text(dir, platform, "launchd agent directory")?;
            let plist_path = dir.join(LAUNCHD_PLIST);
            let plist_arg = absolute_text(&plist_path, platform, "launchd plist path")?;
            let content = LAUNCHD_TEMPLATE.replace("{{EXE}}", &xml_escape(&exe_text));
            let files = vec![FileSpec {
                path: plist_path,
                content,
            }];
            let domain = format!("gui/{}", layout.uid);
            let service_target = format!("{domain}/{LAUNCHD_LABEL}");
            let activate = vec![
                Invocation::new("launchctl", &["bootout", &service_target], true),
                Invocation::new("launchctl", &["bootstrap", &domain, &plist_arg], false),
            ];
            let deactivate = vec![Invocation::new(
                "launchctl",
                &["bootout", &service_target],
                true,
            )];
            Ok(RenderedSet {
                platform,
                task_id: TASK_ID,
                command,
                files,
                activate,
                deactivate,
            })
        }
        Platform::Windows => {
            let xml_path = layout.windows_xml.as_deref().ok_or_else(|| {
                unavailable(platform.as_str(), "no Task Scheduler definition path")
            })?;
            let xml_arg = absolute_text(xml_path, platform, "Task Scheduler definition path")?;
            let quoted_command = format!("\"{}\"", xml_escape(&exe_text));
            let content = WINDOWS_TEMPLATE.replace("{{COMMAND}}", &quoted_command);
            let files = vec![FileSpec {
                path: xml_path.to_path_buf(),
                content,
            }];
            let activate = vec![Invocation::new(
                "schtasks",
                &["/Create", "/TN", TASK_ID, "/XML", &xml_arg],
                false,
            )];
            let deactivate = vec![Invocation::new(
                "schtasks",
                &["/Delete", "/TN", TASK_ID, "/F"],
                true,
            )];
            Ok(RenderedSet {
                platform,
                task_id: TASK_ID,
                command,
                files,
                activate,
                deactivate,
            })
        }
    }
}

fn is_legacy_manage(invocation: &Invocation) -> bool {
    std::iter::once(invocation.program.as_str())
        .chain(invocation.args.iter().map(String::as_str))
        .any(|word| matches!(word, "manage" | "--self" | "update"))
}

fn validate_rendered(set: &RenderedSet) -> Result<()> {
    if set.task_id != TASK_ID
        || set.command.len() != 2
        || set.command[1] != DAILY_VERB
        || !Path::new(&set.command[0]).is_absolute()
        || set.files.is_empty()
    {
        return Err(unavailable(
            set.platform.as_str(),
            "rendered daily task is invalid",
        ));
    }
    for invocation in set.activate.iter().chain(set.deactivate.iter()) {
        if is_legacy_manage(invocation) {
            return Err(unavailable(
                set.platform.as_str(),
                "refusing legacy manage command for the daily task",
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Ownership {
    task_id: String,
    platform: Platform,
    executable: PathBuf,
}

fn marker_path(root: &Path) -> PathBuf {
    root.join("scheduler").join("ownership.json")
}

fn read_ownership(root: &Path) -> Result<Option<Ownership>> {
    let path = marker_path(root);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(Error::new(
                "scheduler",
                format!(
                    "cannot read scheduler ownership marker {}: {err}; retry with `pi-aot setup`",
                    path.display()
                ),
            ))
        }
    };
    let ownership: Ownership = serde_json::from_slice(&bytes).map_err(|err| {
        Error::new(
            "scheduler",
            format!(
                "invalid scheduler ownership marker {}: {err}; retry with `pi-aot setup`",
                path.display()
            ),
        )
    })?;
    if ownership.task_id.is_empty() || !ownership.executable.is_absolute() {
        return Err(Error::new(
            "scheduler",
            format!(
                "invalid scheduler ownership marker {}; retry with `pi-aot setup`",
                path.display()
            ),
        ));
    }
    Ok(Some(ownership))
}

fn write_ownership(root: &Path, ownership: &Ownership) -> Result<()> {
    let dir = root.join("scheduler");
    fs::create_dir_all(&dir).map_err(|err| {
        Error::new(
            "scheduler",
            format!(
                "cannot create scheduler state {}: {err}; retry with `pi-aot setup`",
                dir.display()
            ),
        )
    })?;
    let bytes = serde_json::to_vec_pretty(ownership)
        .map_err(|err| Error::new("scheduler", format!("encode scheduler ownership: {err}")))?;
    let mut file = tempfile::NamedTempFile::new_in(&dir).map_err(|err| {
        Error::new(
            "scheduler",
            format!("cannot create scheduler ownership temp file: {err}"),
        )
    })?;
    file.write_all(&bytes)
        .map_err(|err| Error::new("scheduler", format!("write scheduler ownership: {err}")))?;
    file.as_file()
        .sync_all()
        .map_err(|err| Error::new("scheduler", format!("sync scheduler ownership: {err}")))?;
    file.persist(marker_path(root)).map_err(|err| {
        Error::new(
            "scheduler",
            format!("replace scheduler ownership marker: {}", err.error),
        )
    })?;
    Ok(())
}

fn remove_ownership(root: &Path) -> Result<()> {
    let path = marker_path(root);
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(Error::new(
            "scheduler",
            format!(
                "cannot remove scheduler ownership marker {}: {err}; retry with `pi-aot setup`",
                path.display()
            ),
        )),
    }
}

trait Backend {
    fn install(&mut self, set: &RenderedSet) -> std::result::Result<(), String>;
    fn remove(&mut self, set: &RenderedSet) -> std::result::Result<(), String>;
}

fn configure_with<B: Backend>(
    root: &Path,
    enabled: bool,
    platform: Platform,
    exe: &Path,
    layout: &Layout,
    backend: &mut B,
) -> Result<()> {
    if !root.is_absolute() || !root.is_dir() {
        return Err(unavailable(
            platform.as_str(),
            "state root must be an existing absolute directory",
        ));
    }
    let set = render(platform, exe, layout)?;
    validate_rendered(&set)?;
    let ownership = read_ownership(root)?;
    if ownership.is_none() && !enabled {
        return Ok(());
    }
    if ownership
        .as_ref()
        .is_some_and(|o| o.task_id != set.task_id || o.platform != platform || o.executable != exe)
    {
        return Err(unavailable(
            platform.as_str(),
            "scheduler ownership mismatch",
        ));
    }
    let mut missing = Vec::new();
    for file in &set.files {
        match fs::symlink_metadata(&file.path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => missing.push(file),
            Ok(meta)
                if meta.is_file()
                    && ownership.is_some()
                    && fs::read(&file.path).is_ok_and(|bytes| file.bytes(platform) == bytes) => {}
            _ => {
                return Err(unavailable(
                    platform.as_str(),
                    "refusing foreign scheduler definition",
                ))
            }
        }
    }
    if enabled {
        if ownership.is_some() && missing.is_empty() {
            return Ok(());
        }
        let mut created = Vec::new();
        let install = missing
            .into_iter()
            .try_for_each(|file| {
                write_definition(file, platform)?;
                created.push(file);
                Ok(())
            })
            .and_then(|()| backend.install(&set));
        if let Err(cause) = install {
            for file in created {
                if fs::read(&file.path).is_ok_and(|bytes| file.bytes(platform) == bytes) {
                    fs::remove_file(&file.path)
                        .map_err(|err| unavailable(platform.as_str(), err.to_string()))?;
                }
            }
            return Err(unavailable(platform.as_str(), cause));
        }
        write_ownership(
            root,
            &Ownership {
                task_id: TASK_ID.to_string(),
                platform,
                executable: exe.to_path_buf(),
            },
        )
    } else {
        backend
            .remove(&set)
            .map_err(|cause| unavailable(platform.as_str(), cause))?;
        remove_ownership(root)
    }
}

struct SystemBackend;

impl Backend for SystemBackend {
    fn install(&mut self, set: &RenderedSet) -> std::result::Result<(), String> {
        for invocation in &set.activate {
            run_invocation(invocation)?;
        }
        Ok(())
    }

    fn remove(&mut self, set: &RenderedSet) -> std::result::Result<(), String> {
        for invocation in &set.deactivate {
            run_invocation(invocation)?;
        }
        for file in &set.files {
            match fs::remove_file(&file.path) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(format!(
                        "cannot remove scheduler definition {}: {err}",
                        file.path.display()
                    ))
                }
            }
        }
        Ok(())
    }
}

fn write_definition(file: &FileSpec, platform: Platform) -> std::result::Result<(), String> {
    let parent = file
        .path
        .parent()
        .ok_or_else(|| format!("scheduler definition {} has no parent", file.path.display()))?;
    fs::create_dir_all(parent).map_err(|err| {
        format!(
            "cannot create scheduler directory {}: {err}",
            parent.display()
        )
    })?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|err| format!("cannot create scheduler temp file: {err}"))?;
    temp.write_all(&file.bytes(platform))
        .map_err(|err| format!("write scheduler definition: {err}"))?;
    temp.as_file()
        .sync_all()
        .map_err(|err| format!("sync scheduler definition: {err}"))?;
    temp.persist_noclobber(&file.path).map_err(|err| {
        format!(
            "replace scheduler definition {}: {}",
            file.path.display(),
            err.error
        )
    })?;
    Ok(())
}

fn run_invocation(invocation: &Invocation) -> std::result::Result<(), String> {
    let output = ProcessCommand::new(&invocation.program)
        .args(&invocation.args)
        .output()
        .map_err(|err| format!("{}: {err}", invocation.program))?;
    if output.status.success() || invocation.ignore_failure {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = stderr.trim();
    if detail.is_empty() {
        Err(format!(
            "{} exited with {}",
            invocation.program, output.status
        ))
    } else {
        Err(format!(
            "{} exited with {}: {detail}",
            invocation.program, output.status
        ))
    }
}

fn current_platform() -> Result<Platform> {
    if cfg!(target_os = "linux") {
        Ok(Platform::Systemd)
    } else if cfg!(target_os = "macos") {
        Ok(Platform::Launchd)
    } else if cfg!(target_os = "windows") {
        Ok(Platform::Windows)
    } else {
        Err(unavailable("host", "unsupported operating system"))
    }
}

fn installed_executable(platform: Platform) -> Result<PathBuf> {
    let exe = env::current_exe()
        .map_err(|err| unavailable(platform.as_str(), format!("cannot locate pi-aot: {err}")))?;
    if exe.is_absolute() {
        Ok(exe)
    } else {
        env::current_dir()
            .map(|cwd| cwd.join(&exe))
            .map_err(|err| unavailable(platform.as_str(), format!("cannot resolve cwd: {err}")))
    }
}

pub fn configure(root: &Path, enabled: bool) -> Result<()> {
    let platform = current_platform()?;
    if !root.is_absolute() {
        return Err(unavailable(
            platform.as_str(),
            "state root must be an absolute directory",
        ));
    }
    let exe = installed_executable(platform)?;
    let layout = Layout::from_env(root);
    configure_with(root, enabled, platform, &exe, &layout, &mut SystemBackend)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct FakeBackend {
        installed: BTreeMap<String, RenderedSet>,
        removed: Vec<String>,
        fail_install: bool,
    }

    impl Backend for FakeBackend {
        fn install(&mut self, set: &RenderedSet) -> std::result::Result<(), String> {
            if self
                .installed
                .contains_key(&format!("{}:{}", set.platform.as_str(), set.task_id))
            {
                return Err("duplicate registration".into());
            }
            if self.fail_install {
                return Err("scheduler service not available".to_string());
            }
            self.installed.insert(
                format!("{}:{}", set.platform.as_str(), set.task_id),
                set.clone(),
            );
            Ok(())
        }

        fn remove(&mut self, set: &RenderedSet) -> std::result::Result<(), String> {
            let key = format!("{}:{}", set.platform.as_str(), set.task_id);
            self.installed.remove(&key);
            self.removed.push(key);
            for file in &set.files {
                fs::remove_file(&file.path).unwrap();
            }
            Ok(())
        }
    }

    fn layout_for(base: &Path) -> Layout {
        Layout {
            systemd_dir: Some(base.join("config/systemd/user")),
            launchd_dir: Some(base.join("home/Library/LaunchAgents")),
            windows_xml: Some(base.join("state/scheduler/pi-aot-daily.xml")),
            uid: 501,
        }
    }

    fn file<'a>(set: &'a RenderedSet, suffix: &str) -> &'a FileSpec {
        set.files
            .iter()
            .find(|file| file.path.to_str().unwrap().ends_with(suffix))
            .unwrap()
    }

    #[test]
    fn windows_task_is_utf16le_with_bom() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let layout = layout_for(root);
        let exe = root.join("工具-🚀").join("pi-aot.exe");
        let mut backend = FakeBackend::default();
        for _ in 0..2 {
            configure_with(root, true, Platform::Windows, &exe, &layout, &mut backend).unwrap();
        }
        let bytes = fs::read(layout.windows_xml.unwrap()).unwrap();
        let body = bytes.strip_prefix(&[0xff, 0xfe]).expect("UTF-16LE BOM");
        let (pairs, remainder) = body.as_chunks::<2>();
        assert!(remainder.is_empty());
        let units: Vec<_> = pairs.iter().copied().map(u16::from_le_bytes).collect();
        let xml = String::from_utf16(&units).unwrap();
        assert!(xml.starts_with(r#"<?xml version="1.0" encoding="UTF-16"?>"#));
        assert!(xml.contains(&format!(
            "<Command>\"{}\"</Command>",
            xml_escape(exe.to_str().unwrap())
        )));
    }

    #[test]
    fn retry_after_activation_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let layout = layout_for(&root.join("manager"));
        let exe = root.join("pi-aot");
        let platform = Platform::Windows;
        let mut backend = FakeBackend {
            fail_install: true,
            ..Default::default()
        };
        assert!(configure_with(root, true, platform, &exe, &layout, &mut backend).is_err());
        assert!(!layout.windows_xml.as_ref().unwrap().exists());
        backend.fail_install = false;
        configure_with(root, true, platform, &exe, &layout, &mut backend).unwrap();
        assert!(layout.windows_xml.unwrap().is_file());
    }

    #[test]
    fn foreign_definition() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let layout = layout_for(root);
        let exe = root.join("pi-aot");
        let platform = Platform::Systemd;
        let set = render(platform, &exe, &layout).unwrap();
        let path = &set.files[0].path;
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "foreign").unwrap();
        let mut backend = FakeBackend::default();
        assert!(configure_with(root, true, platform, &exe, &layout, &mut backend).is_err());
        assert!(backend.installed.is_empty());
        assert_eq!(fs::read_to_string(path).unwrap(), "foreign");
    }

    #[test]
    fn daily() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path();
        let exe = base.join("pi aot bin").join("pi-aot");
        let exe_text = exe.to_str().unwrap();
        let layout = layout_for(base);

        let systemd = render(Platform::Systemd, &exe, &layout).unwrap();
        let launchd = render(Platform::Launchd, &exe, &layout).unwrap();
        let windows = render(Platform::Windows, &exe, &layout).unwrap();

        for set in [&systemd, &launchd, &windows] {
            assert_eq!(set.task_id, "pi-aot-daily");
            assert_eq!(
                set.command,
                vec![exe_text.to_string(), "daily".to_string()],
                "task invokes only the internal daily verb"
            );
            for invocation in set.activate.iter().chain(set.deactivate.iter()) {
                let words = std::iter::once(invocation.program.as_str())
                    .chain(invocation.args.iter().map(String::as_str));
                for word in words {
                    assert!(!word.contains("manage"), "legacy manage invoked: {word}");
                    assert!(
                        !word.contains("--self"),
                        "legacy self update invoked: {word}"
                    );
                    assert!(!word.contains("update"), "legacy update invoked: {word}");
                }
            }
            for file_spec in &set.files {
                assert!(file_spec.path.is_absolute());
                let content = &file_spec.content;
                assert!(!content.contains("manage"));
                assert!(!content.contains("--self"));
                assert!(!content.contains("update"));
                assert!(!content.contains("sudo"));
                assert!(!content.contains("HighestAvailable"));
            }
        }

        let service = file(&systemd, ".service");
        assert!(service.content.contains(&format!("\"{}\" daily", exe_text)));
        assert!(service.content.contains("Type=oneshot"));
        let timer = file(&systemd, ".timer");
        assert!(timer.content.contains("OnCalendar=daily"));
        assert!(timer.content.contains("Persistent=true"));
        assert!(systemd
            .activate
            .iter()
            .all(|invocation| invocation.program == "systemctl"
                && invocation.args.first().map(String::as_str) == Some("--user")));
        assert!(systemd
            .deactivate
            .iter()
            .all(|invocation| invocation.program == "systemctl"
                && invocation.args.first().map(String::as_str) == Some("--user")));

        let plist = file(&launchd, ".plist");
        assert!(plist
            .content
            .contains(&format!("<string>{}</string>", exe_text)));
        assert!(plist.content.contains("<string>daily</string>"));
        assert!(plist.content.contains("<key>StartCalendarInterval</key>"));
        assert!(launchd
            .activate
            .iter()
            .chain(launchd.deactivate.iter())
            .all(|invocation| invocation.program == "launchctl"
                && invocation.args.iter().any(|arg| arg.starts_with("gui/501"))));

        let task = file(&windows, ".xml");
        assert!(task
            .content
            .contains(&format!("<Command>\"{}\"</Command>", exe_text)));
        assert!(task.content.contains("<Arguments>daily</Arguments>"));
        assert!(task.content.contains("<ScheduleByDay>"));
        assert!(task.content.contains("<DaysInterval>1</DaysInterval>"));
        assert!(task.content.contains("<RunLevel>LeastPrivilege</RunLevel>"));
        assert!(windows
            .activate
            .iter()
            .all(|invocation| invocation.program == "schtasks"));

        for platform in [Platform::Systemd, Platform::Launchd, Platform::Windows] {
            let profile_root = base.join(platform.as_str());
            fs::create_dir_all(&profile_root).unwrap();
            let mut fake = FakeBackend::default();

            configure_with(&profile_root, true, platform, &exe, &layout, &mut fake).unwrap();
            configure_with(&profile_root, true, platform, &exe, &layout, &mut fake).unwrap();
            assert_eq!(
                fake.installed.len(),
                1,
                "two profiles install one user-wide task"
            );
            assert!(fake
                .installed
                .contains_key(&format!("{}:{TASK_ID}", platform.as_str())));
            assert_eq!(
                read_ownership(&profile_root).unwrap().unwrap().platform,
                platform
            );

            configure_with(&profile_root, false, platform, &exe, &layout, &mut fake).unwrap();
            assert_eq!(fake.removed.len(), 1, "owned task is removed once");
            assert!(fake.installed.is_empty());
            assert!(
                read_ownership(&profile_root).unwrap().is_none(),
                "ownership marker removed with task"
            );

            configure_with(&profile_root, false, platform, &exe, &layout, &mut fake).unwrap();
            assert_eq!(fake.removed.len(), 1, "repeated removal is safe");

            let mut failing = FakeBackend {
                fail_install: true,
                ..FakeBackend::default()
            };
            let err = configure_with(&profile_root, true, platform, &exe, &layout, &mut failing)
                .unwrap_err();
            let message = err.to_string();
            assert!(message.contains("retry"), "{message}");
            assert!(message.contains("pi-aot daily"), "{message}");
            assert!(failing.installed.is_empty());
            assert!(read_ownership(&profile_root).unwrap().is_none());
        }
    }
}
