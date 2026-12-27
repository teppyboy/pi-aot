//! Short extension names from entry IDs, unique within one listing.
use super::escape;
use std::collections::HashMap;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Origin {
    Local,
    Git,
    Npm,
    Other,
}

impl Origin {
    pub const ALL: [Origin; 4] = [Origin::Local, Origin::Git, Origin::Npm, Origin::Other];

    pub fn label(self) -> &'static str {
        match self {
            Origin::Local => "Local",
            Origin::Git => "Git",
            Origin::Npm => "npm",
            Origin::Other => "Other",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Named {
    pub origin: Origin,
    /// Unique within the list passed to [`name_all`]. Not escaped.
    pub name: String,
    /// Source path without the ID prefix or a removable `\\\\?\\`. Not escaped.
    pub path: String,
}

/// Name every entry ID, in order. `owner` keeps a Git repository's owner in its name.
pub(crate) fn name_all(agent: &Path, ids: &[String], owner: bool) -> Vec<Named> {
    name_with(&agent.to_string_lossy(), ids, owner, cfg!(windows))
}

/// `(label, "a, b")` per origin that has entries.
pub(crate) fn groups(names: &[Named]) -> Vec<(&'static str, String)> {
    Origin::ALL
        .into_iter()
        .filter_map(|origin| {
            let list: Vec<_> = names
                .iter()
                .filter(|n| n.origin == origin)
                .map(|n| n.name.as_str())
                .collect();
            (!list.is_empty()).then(|| (origin.label(), list.join(", ")))
        })
        .collect()
}

pub(super) fn name_with(agent: &str, ids: &[String], owner: bool, windows: bool) -> Vec<Named> {
    let base = display_path(agent, windows);
    // Each entry's spellings, shortest first. Only clashing names move to a longer one.
    let options: Vec<(Origin, [String; 4])> = ids
        .iter()
        .map(|id| {
            let path = display_path(id.strip_prefix("global:").unwrap_or(id), windows);
            let (origin, short, tail) = split(&base, &path, owner, windows);
            // Quoting distinguishes literal escapes and prefixes.
            (origin, [short, tail, path, format!("{id:?}")])
        })
        .collect();
    let mut level = vec![0; ids.len()];
    loop {
        let mut seen: HashMap<_, Vec<usize>> = HashMap::new();
        for (i, (origin, names)) in options.iter().enumerate() {
            seen.entry((*origin, escape(&names[level[i]])))
                .or_default()
                .push(i);
        }
        let mut grew = false;
        for i in seen.into_values().filter(|same| same.len() > 1).flatten() {
            if level[i] < 3 {
                level[i] += 1;
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    options
        .into_iter()
        .zip(level)
        .map(|((origin, names), level)| Named {
            origin,
            name: names[level].clone(),
            path: names[2].clone(),
        })
        .collect()
}

/// Origin, short name, and the path below that origin's directory.
fn split(base: &str, path: &str, owner: bool, windows: bool) -> (Origin, String, String) {
    let other = || (Origin::Other, path.to_owned(), path.to_owned());
    let sep = if windows { '\\' } else { '/' };
    let Some(relative) = path
        .strip_prefix(base.trim_end_matches(sep))
        .and_then(|s| s.strip_prefix(sep))
    else {
        return other();
    };
    let parts: Vec<&str> = relative.split(sep).collect();
    if parts.iter().any(|p| matches!(*p, "" | "." | "..")) || (windows && relative.contains('/')) {
        return other();
    }
    let join = |parts: &[&str]| parts.join("/");
    match parts.as_slice() {
        ["npm", "node_modules", scope, name, ..] if scope.starts_with('@') => {
            (Origin::Npm, join(&[scope, name]), join(&parts[2..]))
        }
        ["npm", "node_modules", name, _, ..] => {
            (Origin::Npm, (*name).to_owned(), join(&parts[2..]))
        }
        ["git", _, user, repo, _, ..] => {
            let short = if owner {
                join(&[user, repo])
            } else {
                (*repo).to_owned()
            };
            (Origin::Git, short, join(&parts[1..]))
        }
        ["git", rest @ ..] => (Origin::Git, join(rest), join(rest)),
        ["extensions", rest @ ..] if !rest.is_empty() => {
            let tail = join(rest);
            let short = match rest {
                [file] => stem(file),
                [dir, file] if stem(file) == "index" => (*dir).to_owned(),
                _ => tail.clone(),
            };
            (Origin::Local, short, tail)
        }
        _ => other(),
    }
}

/// Drop a script extension only, so `a.b` and `a.b.ts` stay readable.
fn stem(file: &str) -> String {
    ["ts", "js", "mjs", "cjs", "mts", "cts", "tsx", "jsx"]
        .iter()
        .find_map(|ext| file.strip_suffix(ext)?.strip_suffix('.'))
        .filter(|s| !s.is_empty())
        .unwrap_or(file)
        .to_owned()
}

/// Drop a verbatim prefix only when the ordinary spelling names the same file.
pub(crate) fn display_path(path: &str, windows: bool) -> String {
    if !windows {
        return path.to_owned();
    }
    let Some(rest) = path.strip_prefix(r"\\?\") else {
        return path.to_owned();
    };
    let unc = rest.strip_prefix(r"UNC\");
    let tail = if let Some(network) = unc {
        if network.split('\\').count() < 2 {
            return path.to_owned();
        }
        network
    } else if matches!(
        rest.as_bytes(),
        [b'A'..=b'Z' | b'a'..=b'z', b':', b'\\', ..]
    ) {
        &rest[3..]
    } else {
        return path.to_owned();
    };
    // Verbatim paths can name files that ordinary Win32 paths cannot.
    if tail.split('\\').any(|part| {
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        part.is_empty()
            || part.ends_with([' ', '.'])
            || part.contains(['/', ':', '*', '?', '"', '<', '>', '|'])
            || part.chars().any(char::is_control)
            || matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            )
            || matches!(
                stem.strip_prefix("COM")
                    .or_else(|| stem.strip_prefix("LPT")),
                Some("0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
            )
    }) {
        return path.to_owned();
    }
    match unc {
        Some(network) => format!(r"\\{network}"),
        None => rest.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(agent: &str, ids: &[&str], owner: bool, windows: bool) -> Vec<(Origin, String)> {
        let ids: Vec<String> = ids.iter().map(|s| (*s).to_owned()).collect();
        name_with(agent, &ids, owner, windows)
            .into_iter()
            .map(|n| (n.origin, n.name))
            .collect()
    }

    #[test]
    fn verbatim_prefixes() {
        assert_eq!(display_path(r"\\?\C:\agent", true), r"C:\agent");
        assert_eq!(
            display_path(r"\\?\UNC\server\share\agent", true),
            r"\\server\share\agent"
        );
        for path in [
            r"\\.\device",
            r"\\?\Volume{a}\f",
            r"\\?\C:\nul.txt",
            r"\\?\C:\name.",
            r"\\server\share\f",
        ] {
            assert_eq!(display_path(path, true), path);
        }
    }

    #[test]
    fn short_names_by_origin() {
        let ids = [
            r"global:\\?\C:\u\agent\extensions\alpha.ts",
            r"global:\\?\C:\u\agent\extensions\beta\index.ts",
            r"global:\\?\C:\u\agent\git\github.com\team\tool\src\index.ts",
            r"global:\\?\C:\u\agent\npm\node_modules\@scope\pkg\dist\index.js",
            r"global:\\?\C:\u\agent\npm\node_modules\plain\index.js",
            r"global:\\?\D:\else\index.ts",
        ];
        let expect = |git: &str| {
            vec![
                (Origin::Local, "alpha".to_owned()),
                (Origin::Local, "beta".into()),
                (Origin::Git, git.into()),
                (Origin::Npm, "@scope/pkg".into()),
                (Origin::Npm, "plain".into()),
                (Origin::Other, r"D:\else\index.ts".into()),
            ]
        };
        assert_eq!(names(r"C:\u\agent", &ids, false, true), expect("tool"));
        assert_eq!(
            names(r"\\?\C:\u\agent", &ids, true, true),
            expect("team/tool")
        );
    }

    #[test]
    fn clashing_names_grow_until_unique() {
        let ids = [
            "global:/a/extensions/x.ts",
            "global:/a/extensions/x/index.ts",
            "global:/a/git/h/one/tool/index.ts",
            "global:/a/git/h/two/tool/index.ts",
            "global:/a/npm/node_modules/p/a.js",
            "global:/a/npm/node_modules/p/b.js",
            "/a/extensions/solo.ts",
            "global:/a/extensions/solo.ts",
            "global:/a/../out.ts",
        ];
        let got: Vec<_> = names("/a", &ids, false, false)
            .into_iter()
            .map(|n| n.1)
            .collect();
        assert_eq!(
            got,
            [
                "x.ts",
                "x/index.ts",
                "h/one/tool/index.ts",
                "h/two/tool/index.ts",
                "p/a.js",
                "p/b.js",
                "\"/a/extensions/solo.ts\"",
                "\"global:/a/extensions/solo.ts\"",
                "/a/../out.ts",
            ]
        );
    }
}
