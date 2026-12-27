//! Plain wording for why an extension loads at runtime.
//!
//! The adapter's wording may change, so match stable prefixes and fall back to the original.

const LIMIT: usize = 100;

/// One short line. It names at most a module, never a path, unless the reason is unknown.
pub(super) fn short(id: &str, reason: &str) -> String {
    let reason = reason
        .strip_prefix("bundle ")
        .and_then(|r| r.strip_prefix(id))
        .and_then(|r| r.strip_prefix(": "))
        .unwrap_or(reason);
    plain(reason).unwrap_or_else(|| clip(reason))
}

fn plain(reason: &str) -> Option<String> {
    let after = |prefix: &str| reason.strip_prefix(prefix);
    if after("cannot resolve asset ").is_some() {
        return Some("a file it refers to is missing".into());
    }
    if let Some(rest) = after("cannot resolve ") {
        return Some(match module(rest) {
            Some(name) => format!("module {name} cannot be found"),
            None => "a file it imports is missing".into(),
        });
    }
    if let Some(rest) =
        after("unreadable dependency ").or_else(|| after("dependency is not a file "))
    {
        return Some(match module(rest) {
            Some(name) => format!("module {name} cannot be read"),
            None => "a file it imports cannot be read".into(),
        });
    }
    if let Some(rest) = after("unsupported Bun builtin ") {
        return Some(match module(rest) {
            Some(name) => format!("Bun replaces module {name} with its own version"),
            None => "Bun replaces one of its modules with its own version".into(),
        });
    }
    [
        (
            "unsafe dynamic require",
            "a require() path is only known at runtime",
        ),
        (
            "needs sloppy mode",
            "its code needs JavaScript's old non-strict mode",
        ),
        (
            "unsafe dynamic import",
            "an import() path is only known at runtime",
        ),
        (
            "ambiguous resource rewrite",
            "import.meta.url is used in a way that cannot be compiled",
        ),
        ("asset is not a file", "a file it refers to is missing"),
        ("empty import specifier", "an import names no module"),
        (
            "unsupported import specifier",
            "code is imported from a URL",
        ),
        (
            "ambiguous directory entry",
            "the main file of its folder is unclear",
        ),
        ("missing entry source", "the source file cannot be read"),
        (
            "entry source is not a file",
            "the source file cannot be read",
        ),
        ("missing source", "the source file cannot be read"),
        ("source is not a file", "the source file cannot be read"),
        ("unreadable source", "a source file cannot be read"),
        (
            "missing staged module",
            "it needs a part of Pi that is missing",
        ),
        (
            "unsafe staged module",
            "it needs a part of Pi that is outside the Pi package",
        ),
        ("build failed", "Bun could not bundle it"),
        (
            "authorized probe attributed failure",
            "it failed the test of the compiled build",
        ),
    ]
    .into_iter()
    .find(|(prefix, _)| reason.starts_with(prefix))
    .map(|(_, text)| text.to_owned())
}

/// The specifier before ` from <path>`, when it is a package name rather than a path.
fn module(rest: &str) -> Option<&str> {
    let name = rest.split(" from ").next()?.trim();
    (!name.is_empty()
        && name.chars().count() <= 60
        && !name.starts_with(['.', '/', '#', '~'])
        && !name.contains(|c: char| c.is_whitespace() || matches!(c, '\\' | ':')))
    .then_some(name)
}

fn clip(reason: &str) -> String {
    let line = reason.trim().lines().next().unwrap_or_default();
    if line.chars().count() <= LIMIT {
        return line.to_owned();
    }
    let start: String = line.chars().take(LIMIT - 3).collect();
    format!("{}...", start.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_reasons_name_no_path() {
        let id = r"global:\\?\C:\u\agent\extensions\one.ts";
        let from = r"from \\?\C:\u\agent\extensions";
        for (reason, expected) in [
            (
                "unsafe dynamic require: specifier must be a single string literal".into(),
                "a require() path is only known at runtime",
            ),
            (
                format!("cannot resolve @scope/pkg/sub {from}"),
                "module @scope/pkg/sub cannot be found",
            ),
            (
                format!("bundle {id}: cannot resolve left {from}"),
                "module left cannot be found",
            ),
            (
                format!("cannot resolve ./local.js {from}"),
                "a file it imports is missing",
            ),
            (
                format!(r"cannot resolve C:\u\x.js {from}"),
                "a file it imports is missing",
            ),
            (
                format!("cannot resolve asset ./a.wasm {from}"),
                "a file it refers to is missing",
            ),
            (
                format!("unsupported Bun builtin ws {from}"),
                "Bun replaces module ws with its own version",
            ),
            (
                format!("bundle {id}: unreadable dependency left"),
                "module left cannot be read",
            ),
            (
                r"ambiguous directory entry \\?\C:\u\agent\x".into(),
                "the main file of its folder is unclear",
            ),
            (
                format!("bundle {id}: build failed: error: boom\n at C:\\x"),
                "Bun could not bundle it",
            ),
        ] {
            assert_eq!(short(id, &reason), expected, "{reason}");
        }
    }

    #[test]
    fn unknown_reasons_keep_one_limited_line() {
        assert_eq!(short("x", "new trouble\nstack"), "new trouble");
        let long = short("x", &"é".repeat(300));
        assert_eq!(long.chars().count(), LIMIT);
        assert!(long.ends_with("..."));
    }
}
