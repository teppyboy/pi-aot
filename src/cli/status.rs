//! `status`: is a build active, what is compiled in, and what needs attention.
use super::names::{display_path, groups, name_with, Named};
use super::reasons;
use super::view::{Report, Section, Tone};
use crate::model::{Compiler, Entry, Outcome, Profile, Result, Snapshot};
use crate::observe::Change;
use crate::policy::Exclusion;
use crate::profile::install_state_root;
use crate::{keys, manage, observe, policy, reconcile, registry, rollback, store};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) fn status(p: &Profile, verbose: bool) -> Result<Outcome> {
    report(&gather(p, &registry::state_root()?)?, verbose).print();
    Ok(Outcome::Exit(0))
}

struct Facts {
    windows: bool,
    home: String,
    profile: Profile,
    /// Commands without `--agent-dir` act on another profile.
    other_agent: bool,
    target: String,
    pi_found: bool,
    registered: bool,
    /// The selection, and whether its file exists.
    compiler: Option<(Compiler, bool)>,
    build: Build,
    hold_build: bool,
    hold_compiler: bool,
    pending: &'static str,
    pending_bun: &'static str,
    pending_file: PathBuf,
}

enum Build {
    None,
    /// Recorded, but its files no longer verify.
    Damaged(String),
    Recorded(Recorded),
}

struct Recorded {
    id: String,
    compiler: Compiler,
    entries: Vec<Entry>,
    exclusions: Vec<Exclusion>,
    inputs: Inputs,
}

#[derive(Clone)]
enum Inputs {
    Same,
    /// `test`: the new build may need approval, which a launch never asks for.
    Changed {
        what: &'static str,
        test: bool,
    },
    Unreadable(String),
}

/// Reads only. The order of checks in [`report`] follows a launch.
fn gather(p: &Profile, global: &Path) -> Result<Facts> {
    let target = manage::current_target();
    let compiler = observe::read_compiler(p).ok();
    let mut hold_build = false;
    let build = match store::current(p) {
        Err(err) => Build::Damaged(err.cause),
        Ok(None) => Build::None,
        Ok(Some(generation)) => {
            let candidate = generation.candidate;
            hold_build =
                rollback::held(p, &candidate.keys.native)? || rollback::held(p, &generation.id)?;
            let exclusions = policy::read(p, &candidate.keys)?;
            let mut inputs = inputs(p, &candidate.snapshot);
            // A launch also rebuilds when the set of extensions to compile changed.
            if matches!(inputs, Inputs::Same) {
                let selected: Vec<_> = candidate
                    .snapshot
                    .entries
                    .iter()
                    .filter(|e| global_enabled(e) && !exclusions.iter().any(|x| x.entry_id == e.id))
                    .cloned()
                    .collect();
                if keys::keys(&candidate.snapshot, &selected) != candidate.keys {
                    inputs = Inputs::Changed {
                        what: "The set of extensions to compile",
                        test: true,
                    };
                }
            }
            // An interrupted Pi update. A launch checks everything again.
            if matches!(inputs, Inputs::Same)
                && install_state_root(p)
                    .join("dirty")
                    .try_exists()
                    .unwrap_or(true)
            {
                inputs = Inputs::Changed {
                    what: "The Pi installation",
                    test: false,
                };
            }
            Build::Recorded(Recorded {
                id: generation.id,
                compiler: candidate.snapshot.compiler,
                entries: candidate.snapshot.entries,
                exclusions,
                inputs,
            })
        }
    };
    let home = std::env::home_dir().unwrap_or_default();
    let agent = std::env::var_os("PI_CODING_AGENT_DIR")
        .filter(|v| !v.is_empty())
        .map_or_else(|| home.join(".pi/agent"), PathBuf::from);
    let real = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    Ok(Facts {
        windows: cfg!(windows),
        home: real(&home).to_string_lossy().into_owned(),
        other_agent: real(&agent) != real(&p.agent_dir),
        profile: p.clone(),
        target: format!("{} {} {}", target.os, target.arch, target.abi),
        pi_found: p.upstream.package_root.is_some() && p.upstream.executable.is_file(),
        registered: registry::enrolled(global, p)?,
        hold_build,
        hold_compiler: match &compiler {
            Some(compiler) => rollback::held_compiler(p, compiler)?,
            None => false,
        },
        compiler: compiler.map(|c| {
            let found = fs::symlink_metadata(&c.path).is_ok_and(|m| m.is_file());
            (c, found)
        }),
        build,
        pending: reconcile::pending_state(p)?,
        pending_bun: match manage::retry_target(p) {
            Ok(Some(_)) => "verified",
            Ok(None) => "none",
            Err(_) => "invalid",
        },
        pending_file: p.state_root.join(reconcile::PENDING_FILE),
    })
}

fn global_enabled(entry: &Entry) -> bool {
    entry.enabled && entry.origin == "global"
}

fn inputs(p: &Profile, snapshot: &Snapshot) -> Inputs {
    let changes = match observe::check(p, snapshot) {
        Ok(check) => check.changes,
        Err(err) => return Inputs::Unreadable(err.cause),
    };
    let any = |f: fn(&Change) -> bool| changes.iter().any(f);
    if changes.is_empty() {
        return Inputs::Same;
    }
    let extensions = any(|c| {
        matches!(
            c,
            Change::Settings
                | Change::Removed(_)
                | Change::Membership(_)
                | Change::Resolution(_)
                | Change::Metadata(_)
        )
    });
    Inputs::Changed {
        what: if any(|c| matches!(c, Change::Adapter)) {
            "Pi AOT"
        } else if any(|c| matches!(c, Change::Pi | Change::Profile)) {
            "Pi"
        } else if any(|c| matches!(c, Change::Compiler)) {
            "The selected Bun"
        } else if extensions {
            "An extension or a setting"
        } else {
            "The Pi installation"
        },
        // Only a build with extensions is tested. The epoch alone keeps an approval valid.
        test: any(|c| !matches!(c, Change::Epoch { .. }))
            && (extensions || snapshot.entries.iter().any(global_enabled)),
    }
}

impl Facts {
    fn path(&self, path: &Path) -> String {
        display_path(&path.to_string_lossy(), self.windows)
    }

    /// The home directory as `~`.
    fn short_path(&self, path: &Path) -> String {
        let path = self.path(path);
        let home = display_path(&self.home, self.windows);
        match path.strip_prefix(&home) {
            Some("") if !home.is_empty() => "~".into(),
            Some(rest) if home.len() > 1 && rest.starts_with(['/', '\\']) => format!("~{rest}"),
            _ => path,
        }
    }

    fn command(&self, name: &str) -> String {
        if self.other_agent {
            let agent = self.path(&self.profile.agent_dir);
            format!("pi-aot {name} --agent-dir \"{agent}\"")
        } else {
            format!("pi-aot {name}")
        }
    }

    /// Title, tone, explanation and the last line, in the order a launch decides.
    fn verdict(&self) -> (&'static str, Tone, Vec<String>, String) {
        const NONE: &str = "No compiled build";
        const STALE: &str = "Compiled build out of date";
        const OFFICIAL: &str = "Pi starts without Pi AOT.";
        let run = |name: &str, why: &str| format!("Run {} {why}", self.command(name));
        let warn = |title, text: &[&str], end| {
            let text = text.iter().map(|t| (*t).to_owned()).collect();
            (title, Tone::Warn, text, end)
        };
        let recorded = match &self.build {
            Build::Recorded(build) => Some(build),
            _ => None,
        };
        let waiting = self.pending != "none" || self.pending_bun != "none";
        if !self.pi_found {
            return warn(
                NONE,
                &["The Pi installation is missing or incomplete."],
                "Reinstall Pi, or run pi-aot setup --upstream with the path to Pi.".into(),
            );
        }
        if !self.registered {
            return warn(
                NONE,
                &["This profile is not set up.", OFFICIAL],
                run("setup", "to set it up."),
            );
        }
        if let Build::Damaged(cause) = &self.build {
            return warn(
                NONE,
                &["The recorded build is damaged.", OFFICIAL, cause],
                format!(
                    "Run {}, then {} to start again.",
                    self.command("uninstall"),
                    self.command("setup")
                ),
            );
        }
        // An invalid waiting compiler stops setup and rebuild too.
        let repair = |otherwise: String| {
            if self.pending_bun == "invalid" {
                run("update-bun", "to download Bun again.")
            } else if !self.compiler.as_ref().is_some_and(|(_, found)| *found) {
                run("setup", "to download Bun again.")
            } else {
                otherwise
            }
        };
        if self.compiler.is_none() {
            return warn(
                if recorded.is_some() { STALE } else { NONE },
                &["No Bun compiler is selected.", OFFICIAL],
                repair(String::new()),
            );
        }
        if self.hold_build || self.hold_compiler {
            return warn(
                "Compiled build on hold",
                &["A rollback stopped automatic builds.", OFFICIAL],
                repair(run("rebuild", "to build again and clear the hold.")),
            );
        }
        let Some(build) = recorded else {
            let text = if waiting {
                "A new build is waiting for a test."
            } else {
                "No build has finished yet."
            };
            return warn(
                NONE,
                &[text, OFFICIAL],
                repair(run("rebuild", "to build and test.")),
            );
        };
        match &build.inputs {
            Inputs::Unreadable(cause) => warn(
                STALE,
                &["Pi AOT cannot check your files.", OFFICIAL, cause],
                run("rebuild", "after you fix this."),
            ),
            Inputs::Changed { what, test } => {
                let what = format!("{what} changed after this build.");
                let repaired = repair(String::new());
                if waiting || *test || !repaired.is_empty() {
                    let next = if waiting {
                        "Pi starts without Pi AOT until a new build passes its test."
                    } else {
                        "The next start checks the change. If it needs a test, Pi starts without Pi AOT until you run one."
                    };
                    warn(
                        STALE,
                        &[&what, next],
                        repair(run("rebuild", "to build and test.")),
                    )
                } else {
                    let next = "The next start of Pi updates the build.";
                    warn(STALE, &[&what, next], "Nothing to do.".into())
                }
            }
            Inputs::Same => {
                let mut text = Vec::new();
                if self.pending_bun == "invalid" {
                    text.push("A downloaded Bun update is damaged.".into());
                } else if self.pending_bun != "none" {
                    text.push("A Bun update is waiting for a test.".into());
                } else if waiting {
                    text.push("Another build did not finish its test.".into());
                }
                if self.compiler.as_ref().is_some_and(|(_, found)| !found) {
                    text.push("The Bun compiler for the next build is missing.".into());
                }
                let end = repair(if waiting {
                    run("rebuild", "to build and test.")
                } else {
                    "Nothing to do.".into()
                });
                ("Compiled build active", Tone::Good, text, end)
            }
        }
    }
}

fn report(facts: &Facts, verbose: bool) -> Report {
    let p = &facts.profile;
    let (title, tone, text, end) = facts.verdict();
    let mut report = Report::new("Pi AOT", &end);
    if !verbose {
        report.hint = "pi-aot status --verbose shows paths and digests".into();
    }
    let recorded = match &facts.build {
        Build::Recorded(build) => Some(build),
        _ => None,
    };
    let compiler = recorded
        .map(|b| &b.compiler)
        .or(facts.compiler.as_ref().map(|(c, _)| c));
    let mut top = Section::new(tone, title).field("Pi", &p.upstream.version);
    if let Some(compiler) = compiler {
        top = top.field("Bun", bun(compiler));
    }
    top = top.field("Profile", facts.short_path(&p.agent_dir));
    report
        .sections
        .push(text.into_iter().fold(top, Section::text));
    if let Some(build) = recorded {
        extensions(facts, build, verbose, &mut report.sections);
    }
    if verbose {
        report.sections.push(details(facts, recorded));
    }
    report
}

/// `1.5.1-canary.1+f4d77acea` already names its commit. Otherwise add a short digest.
fn bun(compiler: &Compiler) -> String {
    match compiler.revision.split_once('+') {
        Some((version, commit)) => format!("{version} {commit}"),
        None => {
            let digest: String = compiler.digest.chars().take(9).collect();
            format!("{} {digest}", compiler.revision)
        }
    }
}

fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 extension {one}")
    } else {
        format!("{n} extensions {many}")
    }
}

fn extensions(facts: &Facts, build: &Recorded, verbose: bool, sections: &mut Vec<Section>) {
    let ids: Vec<_> = build.entries.iter().map(|e| e.id.clone()).collect();
    let agent = facts.profile.agent_dir.to_string_lossy();
    let names = name_with(&agent, &ids, false, facts.windows);
    let served = reconcile::compiled(&build.entries);
    let (mut compiled, mut runtime, mut other) = (Vec::new(), Vec::new(), Vec::new());
    for (entry, name) in build.entries.iter().zip(names) {
        if served.iter().any(|e| std::ptr::eq(*e, entry)) {
            compiled.push(name);
        } else if global_enabled(entry) {
            runtime.push((entry, name));
        } else {
            other.push((entry, name));
        }
    }

    let title = count(compiled.len(), "compiled in", "compiled in");
    let mut section = Section::new(Tone::Info, title);
    if verbose {
        for name in &compiled {
            section = section.text(&name.name).detail(&name.path);
        }
    } else {
        for (label, list) in groups(&compiled) {
            section = section.field(label, list);
        }
    }
    sections.push(section);

    if !runtime.is_empty() {
        let title = count(runtime.len(), "loads at runtime", "load at runtime");
        let section = Section::new(Tone::Warn, title);
        sections.push(if verbose {
            runtime.iter().fold(section, |section, (entry, name)| {
                let section = section.text(&name.name).detail(&name.path);
                match exclusion(build, entry) {
                    Some(x) => {
                        let kind = if x.manual { "manual" } else { "automatic" };
                        format!("{kind}: {}", x.reason)
                            .lines()
                            .fold(section, Section::detail)
                    }
                    None => section.detail(unrecorded(entry)),
                }
            })
        } else {
            by_reason(build, &runtime)
                .into_iter()
                .fold(section, |section, (reason, names)| {
                    section.text(names.join(", ")).detail(reason)
                })
        });
    }

    if !other.is_empty() {
        let title = count(other.len(), "not counted", "not counted");
        let section = Section::new(Tone::Info, title);
        sections.push(other.iter().fold(section, |section, (entry, name)| {
            let why = if entry.enabled {
                "not a global extension"
            } else {
                "disabled"
            };
            section.text(&name.name).detail(why)
        }));
    }
}

fn exclusion<'a>(build: &'a Recorded, entry: &Entry) -> Option<&'a Exclusion> {
    build.exclusions.iter().find(|x| x.entry_id == entry.id)
}

/// Without an exclusion, only the loader's own rules keep a bundled entry out.
fn unrecorded(entry: &Entry) -> &'static str {
    if entry.bundle.is_some() {
        "it shares a file with another extension"
    } else {
        "no reason was recorded"
    }
}

/// Names that share a reason, in order of first appearance.
fn by_reason(build: &Recorded, runtime: &[(&Entry, Named)]) -> Vec<(String, Vec<String>)> {
    // Names are unique per origin only, and this list has no origin column.
    let mut uses = HashMap::new();
    for (_, name) in runtime {
        *uses.entry(&name.name).or_insert(0) += 1;
    }
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for (entry, name) in runtime {
        let reason = exclusion(build, entry).map_or_else(
            || unrecorded(entry).to_owned(),
            |x| reasons::short(&entry.id, &x.reason),
        );
        let label = if uses[&name.name] > 1 {
            format!("{} ({})", name.name, name.origin.label())
        } else {
            name.name.clone()
        };
        match out.iter_mut().find(|(known, _)| *known == reason) {
            Some((_, names)) => names.push(label),
            None => out.push((reason, vec![label])),
        }
    }
    out
}

fn details(facts: &Facts, recorded: Option<&Recorded>) -> Section {
    let p = &facts.profile;
    let yes = |held| if held { "yes" } else { "no" };
    let mut section = Section::new(Tone::Info, "Details")
        .field("Build", recorded.map_or("none", |b| &b.id))
        .field("Profile ID", &p.id)
        .field(
            "Holds",
            format!(
                "build {}, compiler {}",
                yes(facts.hold_build),
                yes(facts.hold_compiler)
            ),
        )
        .field("Pending", facts.pending)
        .field("Pending at", facts.path(&facts.pending_file))
        .field("Bun update", facts.pending_bun);
    section = match &facts.compiler {
        Some((c, _)) => section
            .field("Compiler", facts.path(&c.path))
            .field("Revision", &c.revision)
            .field("Digest", &c.digest),
        None => section.field("Compiler", "unavailable"),
    };
    section
        .field("Target", &facts.target)
        .field("Executable", facts.path(&p.upstream.executable))
        .field("Install", facts.path(&p.upstream.install_root))
        .field(
            "Package",
            p.upstream
                .package_root
                .as_ref()
                .map_or("none".into(), |path| facts.path(path)),
        )
        .field("Agent dir", facts.path(&p.agent_dir))
        .field("State root", facts.path(&p.state_root))
}

#[cfg(test)]
mod tests {
    use super::super::view::Look;
    use super::*;
    use crate::model::{Candidate, Upstream, ValidationRecord, Verdict};

    const AGENT: &str = r"\\?\C:\Users\sample\.pi\agent";
    const REQUIRE: &str = "unsafe dynamic require: specifier must be a single string literal";

    fn entry(tail: &str, compiled: bool) -> Entry {
        let source = format!(r"{AGENT}\{tail}");
        Entry {
            id: format!("global:{source}"),
            origin: "global".into(),
            // Path rules follow the host, so sources are only distinct absolute paths here.
            source: std::env::temp_dir().join(tail.replace('\\', "/")),
            enabled: true,
            dependencies: vec![],
            assets: vec![],
            bundle: compiled.then(|| std::env::temp_dir().join("b").join(tail.replace('\\', "/"))),
            chunks: vec![],
        }
    }

    fn healthy() -> Facts {
        let compiler = Compiler {
            path: r"C:\Users\sample\AppData\Local\pi-aot\compilers\bun.exe".into(),
            revision: "1.5.1-canary.1+f4d77acea".into(),
            digest: "ab".repeat(32),
        };
        Facts {
            windows: true,
            home: r"\\?\C:\Users\sample".into(),
            profile: Profile {
                id: "12".repeat(32),
                agent_dir: AGENT.into(),
                upstream: Upstream {
                    install_root: r"C:\Users\sample\pi".into(),
                    executable: r"C:\Users\sample\pi\bin\pi.cmd".into(),
                    package_root: Some(r"C:\Users\sample\pi\package".into()),
                    version: "1.11.0".into(),
                },
                state_root: r"C:\Users\sample\AppData\Local\pi-aot\profiles\12".into(),
            },
            other_agent: false,
            target: "windows x64 msvc".into(),
            pi_found: true,
            registered: true,
            compiler: Some((compiler.clone(), true)),
            build: Build::Recorded(Recorded {
                id: "cd".repeat(32),
                compiler,
                entries: [
                    r"extensions\quick-notes.ts",
                    r"extensions\status-line\index.ts",
                    r"git\github.com\sample\commit-helper\index.ts",
                    r"npm\node_modules\@sample\file-finder\dist\index.js",
                    r"npm\node_modules\pi-tasks\index.ts",
                ]
                .map(|t| entry(t, true))
                .into(),
                exclusions: vec![],
                inputs: Inputs::Same,
            }),
            hold_build: false,
            hold_compiler: false,
            pending: "none",
            pending_bun: "none",
            pending_file: r"C:\Users\sample\AppData\Local\pi-aot\profiles\12\pending.json".into(),
        }
    }

    fn recorded(facts: &mut Facts) -> &mut Recorded {
        let Build::Recorded(build) = &mut facts.build else {
            panic!()
        };
        build
    }

    fn exclude(facts: &mut Facts, tail: &str, reason: String) {
        let build = recorded(facts);
        let entry = entry(tail, false);
        build.exclusions.push(Exclusion {
            entry_id: entry.id.clone(),
            key: "k".into(),
            reason,
            manual: false,
        });
        build.entries.push(entry);
    }

    fn eighteen() -> Facts {
        let mut facts = healthy();
        let from = format!(r"from {AGENT}\npm\node_modules");
        for (tail, reason) in [
            (r"extensions\web-access.ts", REQUIRE.to_owned()),
            (r"extensions\lens\index.ts", REQUIRE.into()),
            (r"extensions\theme-switch.ts", REQUIRE.into()),
            (
                r"extensions\old-helper.ts",
                format!("cannot resolve left-pad {from}"),
            ),
            (
                r"extensions\image-tools\index.ts",
                "ambiguous resource rewrite: computed import.meta.url access".into(),
            ),
            (
                r"git\github.com\sample\review-bot\src\index.ts",
                REQUIRE.into(),
            ),
            (
                r"git\github.com\sample\session-export\index.ts",
                format!("unsupported Bun builtin ws {from}"),
            ),
            (
                r"git\github.com\other\model-list\index.ts",
                "unsafe dynamic import: specifier must be a single string literal".into(),
            ),
            (
                r"git\github.com\other\router\index.ts",
                "authorized probe attributed failure".into(),
            ),
            (
                r"npm\node_modules\@sample\pi-search\index.ts",
                REQUIRE.into(),
            ),
            (
                r"npm\node_modules\@sample\pi-images\index.ts",
                "ambiguous resource rewrite: optional import.meta.url access".into(),
            ),
            (
                r"npm\node_modules\@sample\pi-mail\index.ts",
                format!("unsupported Bun builtin ws {from}"),
            ),
            (r"npm\node_modules\@other\pi-usage\index.ts", REQUIRE.into()),
            (
                r"npm\node_modules\@other\pi-voice\index.ts",
                "unsafe dynamic import: specifier must be a single string literal".into(),
            ),
            (
                r"npm\node_modules\pi-agents\index.ts",
                format!("ambiguous directory entry {AGENT}\\npm\\node_modules\\pi-agents"),
            ),
            (r"npm\node_modules\pi-memory\index.ts", REQUIRE.into()),
            (r"npm\node_modules\pi-diagrams\index.ts", REQUIRE.into()),
            (
                r"npm\node_modules\pi-browser\index.ts",
                "a reason nobody mapped yet\nwith a second line".into(),
            ),
        ] {
            exclude(&mut facts, tail, reason);
        }
        facts
    }

    fn look(width: usize) -> Look {
        Look {
            rich: true,
            color: false,
            width,
        }
    }

    fn plain(facts: &Facts, verbose: bool) -> String {
        report(facts, verbose).render(Look::PLAIN)
    }

    #[test]
    fn healthy_plain() {
        assert_eq!(
            plain(&healthy(), false),
            "Compiled build active
  Pi          1.11.0
  Bun         1.5.1-canary.1 f4d77acea
  Profile     ~\\.pi\\agent

5 extensions compiled in
  Local       quick-notes, status-line
  Git         commit-helper
  npm         @sample/file-finder, pi-tasks

Nothing to do. pi-aot status --verbose shows paths and digests
"
        );
    }

    #[test]
    fn many_exclusions_share_reasons_and_need_nothing() {
        let facts = eighteen();
        let text = plain(&facts, false);
        assert!(text.contains("\n18 extensions load at runtime\n"), "{text}");
        assert!(text.contains(
            "  web-access, lens, theme-switch, review-bot, @sample/pi-search, @other/pi-usage, pi-memory, pi-diagrams\n    a require() path is only known at runtime\n"
        ), "{text}");
        assert!(text.contains("  old-helper\n    module left-pad cannot be found\n"));
        assert!(text.contains("  pi-browser\n    a reason nobody mapped yet\n"));
        assert!(text.contains("\nNothing to do. "));
        assert!(
            !text.contains(r"C:\") && !text.contains("global:"),
            "{text}"
        );

        let text = plain(&facts, true);
        for part in [
            REQUIRE,
            "automatic: a reason nobody mapped yet\n    with a second line\n",
            r"C:\Users\sample\.pi\agent\npm\node_modules\pi-memory\index.ts",
            &format!("  Build       {}\n", "cd".repeat(32)),
            &format!("  Profile ID  {}\n", "12".repeat(32)),
            "  Holds       build no, compiler no\n",
            &format!("  Digest      {}\n", "ab".repeat(32)),
            "  Executable  C:\\Users\\sample\\pi\\bin\\pi.cmd\n",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
    }

    #[test]
    fn frames_fit() {
        for facts in [healthy(), eighteen()] {
            for (width, verbose) in [(45, false), (90, false), (45, true), (90, true)] {
                let text = report(&facts, verbose).render(look(width));
                for line in text.lines() {
                    assert!(console::measure_text_width(line) <= width, "{line}");
                }
                println!("== {width} columns, verbose {verbose}\n{text}");
            }
        }
    }

    #[test]
    fn attention() {
        type Edit = fn(&mut Facts);
        let cases: [(Edit, &str, &str); 14] = [
            (|f| f.pi_found = false, "No compiled build", "Reinstall Pi"),
            (
                |f| f.registered = false,
                "No compiled build",
                "Run pi-aot setup ",
            ),
            (
                |f| f.build = Build::None,
                "No compiled build",
                "Run pi-aot rebuild ",
            ),
            (
                |f| f.build = Build::Damaged("digest mismatch".into()),
                "No compiled build",
                "Run pi-aot uninstall, then pi-aot setup ",
            ),
            (
                |f| f.compiler = None,
                "Compiled build out of date",
                "Run pi-aot setup ",
            ),
            (
                |f| f.compiler.as_mut().unwrap().1 = false,
                "Compiled build active",
                "Run pi-aot setup ",
            ),
            (
                |f| f.hold_build = true,
                "Compiled build on hold",
                "Run pi-aot rebuild ",
            ),
            (
                |f| f.hold_compiler = true,
                "Compiled build on hold",
                "Run pi-aot rebuild ",
            ),
            (
                |f| f.pending = "present (probe approval required)",
                "Compiled build active",
                "Run pi-aot rebuild ",
            ),
            (
                |f| f.pending_bun = "verified",
                "Compiled build active",
                "Run pi-aot rebuild ",
            ),
            (
                |f| f.pending_bun = "invalid",
                "Compiled build active",
                "Run pi-aot update-bun ",
            ),
            (
                |f| {
                    recorded(f).inputs = Inputs::Changed {
                        what: "Pi",
                        test: true,
                    }
                },
                "Compiled build out of date",
                "Run pi-aot rebuild ",
            ),
            (
                |f| {
                    recorded(f).inputs = Inputs::Changed {
                        what: "Pi",
                        test: false,
                    }
                },
                "Compiled build out of date",
                "Nothing to do.",
            ),
            (
                |f| recorded(f).inputs = Inputs::Unreadable("cannot inspect x".into()),
                "Compiled build out of date",
                "Run pi-aot rebuild ",
            ),
        ];
        for (edit, title, end) in cases {
            let mut facts = healthy();
            edit(&mut facts);
            let text = plain(&facts, false);
            assert!(text.starts_with(&format!("{title}\n")), "{text}");
            assert!(text.lines().last().unwrap().starts_with(end), "{text}");
        }
        let mut facts = healthy();
        facts.pending_bun = "verified";
        facts.other_agent = true;
        assert!(plain(&facts, false)
            .contains("Run pi-aot rebuild --agent-dir \"C:\\Users\\sample\\.pi\\agent\" to "));
    }

    #[test]
    fn counts_leave_out_disabled_and_local_entries() {
        let mut facts = healthy();
        let entries = &mut recorded(&mut facts).entries;
        entries[0].enabled = false;
        entries[1].origin = "project".into();
        entries[3].bundle = entries[2].bundle.clone();
        let text = plain(&facts, false);
        assert!(text.contains("\n1 extension compiled in\n  npm         pi-tasks\n"));
        assert!(text.contains(
            "\n2 extensions load at runtime\n  commit-helper, @sample/file-finder\n    it shares a file with another extension\n"
        ), "{text}");
        assert!(text.contains("\n2 extensions not counted\n  quick-notes\n    disabled\n"));
    }

    #[test]
    fn unsafe_characters_and_repeated_names() {
        let mut facts = healthy();
        exclude(
            &mut facts,
            r"extensions\tool.ts",
            "bad \u{202e}\x1b[2J".into(),
        );
        exclude(
            &mut facts,
            r"npm\node_modules\tool\index.js",
            REQUIRE.into(),
        );
        for verbose in [false, true] {
            for look in [Look::PLAIN, look(45)] {
                let text = report(&facts, verbose).render(look);
                assert!(!text.contains(['\u{202e}', '\x1b']), "{text}");
                assert!(text.contains(r"\u{202e}\u{1b}[2J"), "{text}");
            }
        }
        let text = plain(&facts, false);
        assert!(text.contains("  tool (Local)\n") && text.contains("  tool (npm)\n"));
    }

    /// The states a launch would act on, from real files.
    #[test]
    fn gathered_from_a_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let write = |path: &Path, text: &str| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let p = Profile {
            id: "sample".into(),
            agent_dir: root.join("agent"),
            upstream: Upstream {
                install_root: root.join("pi"),
                executable: root.join("pi/bin/pi"),
                package_root: Some(root.join("pi/package")),
                version: "1.11.0".into(),
            },
            state_root: root.join("global/profiles/sample"),
        };
        let global = root.join("global");
        let source = p.agent_dir.join("extensions/one.ts");
        write(&source, "one");
        write(&p.upstream.executable, "pi");
        write(
            &p.upstream
                .package_root
                .as_ref()
                .unwrap()
                .join("package.json"),
            "{}",
        );
        let compiler = Compiler {
            path: root.join("bun"),
            revision: "rev".into(),
            digest: "ab".repeat(32),
        };
        write(&compiler.path, "bun");
        let selection = p.state_root.join("compiler.json");
        write(&selection, &serde_json::to_string(&compiler).unwrap());
        let title = || {
            let text = plain(&gather(&p, &global).unwrap(), false);
            text.lines().next().unwrap().to_owned() + " | " + text.lines().last().unwrap()
        };
        assert!(title().contains("| Run pi-aot setup"), "{}", title());
        write(
            &global.join("registry.json"),
            &serde_json::json!([{"id": p.id, "agentDir": p.agent_dir, "upstream": p.upstream}])
                .to_string(),
        );
        assert!(title().starts_with("No compiled build | Run pi-aot rebuild"));

        let bundle = root.join("bundles/one.js");
        write(&bundle, "bundle");
        let entries = [Entry {
            id: format!("global:{}", source.display()),
            origin: "global".into(),
            enabled: true,
            source: source.clone(),
            dependencies: vec![],
            assets: vec![],
            bundle: Some(bundle),
            chunks: vec![],
        }];
        let snapshot = observe::observe_graph(&p, &entries, &[], &compiler, 0).unwrap();
        let stage = p.state_root.join("seed");
        write(&stage.join("pi"), "compiled");
        let candidate = Candidate {
            profile: p.clone(),
            stage: stage.clone(),
            executable: stage.join("pi"),
            keys: keys::keys(&snapshot, &entries),
            snapshot: snapshot.clone(),
            validation: ValidationRecord {
                trusted_smoke: true,
                permit: None,
                verdict: Some(Verdict::Verified),
            },
        };
        let guard = crate::lock::acquire(&install_state_root(&p)).unwrap();
        store::publish(&guard, &candidate, &snapshot).unwrap();
        drop(guard);
        assert!(
            title().starts_with("Compiled build active | Nothing to do."),
            "{}",
            title()
        );

        policy::record_failure(&p, &candidate.keys, &entries[0].id, REQUIRE).unwrap();
        assert!(title().starts_with("Compiled build out of date | Run pi-aot rebuild"));
        policy::clear_automatic(&p).unwrap();

        let dirty = install_state_root(&p).join("dirty");
        write(&dirty, "dirty");
        assert!(title().starts_with("Compiled build out of date | Nothing to do."));
        fs::remove_file(&dirty).unwrap();

        write(&source, "changed");
        assert!(title().starts_with("Compiled build out of date | Run pi-aot rebuild"));
        write(&source, "one");
        assert!(title().starts_with("Compiled build active"));

        write(&p.agent_dir.join("settings.json"), "{");
        assert!(title().starts_with("Compiled build out of date | Run pi-aot rebuild"));
        fs::remove_file(p.agent_dir.join("settings.json")).unwrap();

        fs::remove_file(&selection).unwrap();
        assert!(title().starts_with("Compiled build out of date | Run pi-aot setup"));
        write(&selection, &serde_json::to_string(&compiler).unwrap());

        let id = store::current(&p).unwrap().unwrap().id;
        write(
            &p.state_root.join("generations").join(id).join("pi"),
            "damaged",
        );
        assert!(title().starts_with("No compiled build | Run pi-aot uninstall"));
    }
}
