use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::fs;
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::model::{Env, Error, Profile, Result, Upstream};

const PROFILE_DOMAIN: &[u8] = b"pi-aot-profile-v1";
const INSTALL_DOMAIN: &[u8] = b"pi-aot-install-v1";
const AGENT_DIR_FLAG: &str = "--agent-dir";
const ARG_SEPARATOR: &str = "--";

pub fn select(env: &Env, up: &Upstream, argv: &[OsString]) -> Result<Profile> {
    if !up.install_root.is_absolute() {
        return Err(Error::new(
            "profile",
            "upstream install root must be absolute",
        ));
    }
    let install_root = canonicalize_like_pi(&normalize_path(&up.install_root));
    ensure_utf8(&install_root, "upstream install root")?;

    let raw_agent_dir = match split_agent_dir(argv)?.0 {
        Some(dir) => dir,
        None => match env
            .agent_override
            .as_deref()
            .filter(|p| !p.as_os_str().is_empty())
        {
            Some(dir) => dir.to_path_buf(),
            None => env
                .home
                .as_ref()
                .ok_or_else(|| {
                    Error::new(
                        "profile",
                        "home directory unavailable for default agent dir",
                    )
                })?
                .join(".pi")
                .join("agent"),
        },
    };
    let expanded = expand_agent_dir(&raw_agent_dir, env.home.as_deref())?;
    let absolute_agent_dir = absolute_path(&expanded, &env.cwd)?;
    let agent_dir = canonicalize_like_pi(&absolute_agent_dir);
    ensure_utf8(&agent_dir, "agent dir")?;

    let id = profile_id(&install_root, &agent_dir);
    let state_root = env.state_root.join("profiles").join(&id);
    Ok(Profile {
        id,
        agent_dir,
        upstream: up.clone(),
        state_root,
    })
}

pub fn install_state_root(p: &Profile) -> PathBuf {
    let base = match p.state_root.parent() {
        Some(profiles) if profiles.file_name() == Some(OsStr::new("profiles")) => {
            profiles.parent().unwrap_or(profiles)
        }
        _ => p.state_root.as_path(),
    };
    let install_root = canonical_install_root(&p.upstream.install_root);
    base.join("installs")
        .join(stable_install_hash(&install_root))
}

pub(crate) fn split_agent_dir(
    argv: &[OsString],
) -> Result<(Option<PathBuf>, std::borrow::Cow<'_, [OsString]>)> {
    let mut selected = None;
    let mut filtered = Vec::new();
    let mut start = 0;
    let mut args = argv.iter().enumerate();
    while let Some((i, arg)) = args.next() {
        if arg == ARG_SEPARATOR {
            break;
        }
        if arg == AGENT_DIR_FLAG {
            let (_, dir) = args
                .next()
                .filter(|(_, d)| !d.is_empty())
                .ok_or_else(|| Error::new("profile", "--agent-dir requires a directory"))?;
            selected = Some(PathBuf::from(dir));
            filtered.extend_from_slice(&argv[start..i]);
            start = i + 2;
        }
    }
    if start == 0 {
        return Ok((None, argv.into()));
    }
    filtered.extend_from_slice(&argv[start..]);
    Ok((selected, filtered.into()))
}

fn expand_agent_dir(path: &Path, home: Option<&Path>) -> Result<PathBuf> {
    if let Some(text) = path.to_str() {
        if text == "~" {
            let home = home.ok_or_else(|| {
                Error::new("profile", "home directory unavailable for ~ expansion")
            })?;
            return Ok(home.to_path_buf());
        }
        if text.starts_with("~/") || (cfg!(windows) && text.starts_with("~\\")) {
            let home = home.ok_or_else(|| {
                Error::new("profile", "home directory unavailable for ~ expansion")
            })?;
            return Ok(home.join(&text[2..]));
        }
        if text.starts_with("file://") {
            return Err(Error::new(
                "profile",
                "agent dir file URLs cannot be enrolled implicitly",
            ));
        }
    }
    Ok(path.to_path_buf())
}

fn absolute_path(path: &Path, cwd: &Path) -> Result<PathBuf> {
    let normalized = if path.is_absolute() {
        normalize_path(path)
    } else {
        if !cwd.is_absolute() {
            return Err(Error::new(
                "profile",
                "cwd must be absolute to resolve relative paths",
            ));
        }
        normalize_path(&cwd.join(path))
    };
    if !normalized.is_absolute() {
        return Err(Error::new(
            "profile",
            "path must resolve to an absolute path",
        ));
    }
    Ok(normalized)
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                let can_pop = matches!(
                    normalized.components().next_back(),
                    Some(Component::Normal(_))
                );
                if can_pop {
                    normalized.pop();
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn canonicalize_like_pi(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn canonical_install_root(install_root: &Path) -> PathBuf {
    if install_root.is_absolute() {
        canonicalize_like_pi(&normalize_path(install_root))
    } else {
        canonicalize_like_pi(install_root)
    }
}

fn ensure_utf8(path: &Path, field: &str) -> Result<()> {
    if path.to_str().is_none() {
        return Err(Error::new(
            "profile",
            format!("{field} encoding is unsupported"),
        ));
    }
    Ok(())
}

fn profile_id(install_root: &Path, agent_dir: &Path) -> String {
    let install = path_bytes(install_root);
    let agent = path_bytes(agent_dir);
    hash_parts(PROFILE_DOMAIN, &[&install, &agent])
}

fn stable_install_hash(install_root: &Path) -> String {
    let install = path_bytes(install_root);
    hash_parts(INSTALL_DOMAIN, &[&install])
}

fn hash_parts(domain: &[u8], parts: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    for part in parts {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(windows)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    let mut bytes = Vec::new();
    for unit in path.as_os_str().encode_wide() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

#[cfg(not(any(unix, windows)))]
fn path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().as_bytes().to_vec()
}

#[cfg(test)]
mod tests {
    use super::{install_state_root, select};
    use crate::model::{Env, Upstream};
    use std::ffi::OsString;
    use std::fs;
    use std::path::{Path, PathBuf};

    fn env(root: &Path, cwd: &Path) -> Env {
        Env {
            argv0: OsString::from("pi"),
            cwd: cwd.to_path_buf(),
            path: OsString::from(""),
            home: Some(root.join("home")),
            agent_override: None,
            state_root: root.join("state"),
        }
    }

    fn upstream(root: &Path, version: &str) -> Upstream {
        let install_root = root.join("install");
        Upstream {
            executable: install_root.join("releases").join(version).join("bin/pi"),
            package_root: Some(install_root.join("releases").join(version).join("package")),
            install_root,
            version: version.to_string(),
        }
    }

    #[test]
    fn identity() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let home = root.join("home");
        let cwd_a = root.join("project-a");
        let cwd_b = root.join("project-b");
        let default_agent = home.join(".pi").join("agent");
        let dir_a = root.join("agent-a");
        let dir_b = root.join("agent-b");
        let rel = cwd_a.join("rel-agent");
        let custom = home.join("custom-agent");
        for dir in [
            &home,
            &cwd_a,
            &cwd_b,
            &default_agent,
            &dir_a,
            &dir_b,
            &rel,
            &custom,
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        let base_env = env(root, &cwd_a);
        let up = upstream(root, "1.10.0");

        let first = select(&base_env, &up, &[]).unwrap();
        assert_eq!(first.agent_dir, fs::canonicalize(&default_agent).unwrap());
        assert_eq!(
            first.state_root,
            base_env.state_root.join("profiles").join(&first.id)
        );
        assert!(!first.id.is_empty());
        assert!(first.id.chars().all(|c| c.is_ascii_hexdigit()));

        let cwd_changed = env(root, &cwd_b);
        assert_eq!(
            select(&cwd_changed, &up, &[]).unwrap().id,
            first.id,
            "cwd change preserves profile key"
        );

        let up_changed = upstream(root, "1.11.0");
        assert_ne!(up_changed.executable, up.executable);
        let release_changed = select(&base_env, &up_changed, &[]).unwrap();
        assert_eq!(
            release_changed.id, first.id,
            "Pi release change preserves profile key"
        );
        assert_eq!(
            install_state_root(&release_changed),
            install_state_root(&first)
        );
        let installs = base_env.state_root.join("installs");
        let install_root = install_state_root(&first);
        assert_eq!(install_root.parent(), Some(installs.as_path()));
        assert!(install_root.file_name().is_some());

        let env_a = Env {
            agent_override: Some(dir_a.clone()),
            ..base_env.clone()
        };
        let with_env_a = select(&env_a, &up, &[]).unwrap();
        assert_eq!(with_env_a.agent_dir, fs::canonicalize(&dir_a).unwrap());
        assert_ne!(with_env_a.id, first.id);

        let cli_b = vec![
            OsString::from("--agent-dir"),
            dir_b.clone().into_os_string(),
        ];
        let with_cli_b = select(&env_a, &up, &cli_b).unwrap();
        assert_eq!(with_cli_b.agent_dir, fs::canonicalize(&dir_b).unwrap());
        assert_ne!(with_cli_b.id, with_env_a.id);

        let env_b = Env {
            agent_override: Some(dir_b.clone()),
            ..base_env.clone()
        };
        let with_env_b = select(&env_b, &up, &[]).unwrap();
        assert_eq!(with_cli_b.id, with_env_b.id);
        assert_ne!(with_env_a.id, with_env_b.id, "distinct dirs differ");

        let after_sep = vec![
            OsString::from("--"),
            OsString::from("--agent-dir"),
            dir_b.clone().into_os_string(),
        ];
        assert_eq!(select(&env_a, &up, &after_sep).unwrap().id, with_env_a.id);

        let last_wins = vec![
            OsString::from("--agent-dir"),
            dir_b.clone().into_os_string(),
            OsString::from("--agent-dir"),
            dir_a.clone().into_os_string(),
        ];
        assert_eq!(
            select(&base_env, &up, &last_wins).unwrap().id,
            with_env_a.id
        );

        let equals_form = vec![OsString::from("--agent-dir=/tmp/not-an-override")];
        assert_eq!(select(&env_a, &up, &equals_form).unwrap().id, with_env_a.id);

        let tilde = vec![
            OsString::from("--agent-dir"),
            OsString::from("~/custom-agent"),
        ];
        assert_eq!(
            select(&base_env, &up, &tilde).unwrap().agent_dir,
            fs::canonicalize(&custom).unwrap()
        );
        let relative = vec![OsString::from("--agent-dir"), OsString::from("rel-agent")];
        assert_eq!(
            select(&base_env, &up, &relative).unwrap().agent_dir,
            fs::canonicalize(&rel).unwrap()
        );

        #[cfg(unix)]
        {
            let alias = root.join("agent-a-link");
            std::os::unix::fs::symlink(&dir_a, &alias).unwrap();
            let via_link = vec![OsString::from("--agent-dir"), alias.into_os_string()];
            let linked = select(&base_env, &up, &via_link).unwrap();
            assert_eq!(linked.agent_dir, fs::canonicalize(&dir_a).unwrap());
            assert_eq!(linked.id, with_env_a.id);
        }
    }

    #[test]
    fn rejects_ambiguous_inputs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let cwd = root.join("project");
        let home = root.join("home");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir_all(&home).unwrap();
        let up = upstream(root, "1.10.0");
        let base_env = env(root, &cwd);

        assert!(select(&base_env, &up, &[OsString::from("--agent-dir")]).is_err());
        assert!(select(
            &base_env,
            &up,
            &[OsString::from("--agent-dir"), OsString::from("")]
        )
        .is_err());
        let no_home = Env {
            home: None,
            ..base_env.clone()
        };
        assert!(select(&no_home, &up, &[]).is_err());

        let relative_install = Upstream {
            install_root: PathBuf::from("install"),
            ..up.clone()
        };
        assert!(select(&base_env, &relative_install, &[]).is_err());
    }
}
