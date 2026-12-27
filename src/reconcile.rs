use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::compile::Inputs;
use crate::lock::Guard;
use crate::model::{
    Candidate, Decision, Entry, Error, Keys, Mode, Op, Profile, Request, Result, Snapshot, Verdict,
};
use crate::{consent, keys, observe, policy, probe, rollback, store};

pub(crate) const PENDING_COMPILER: &str = "pending-compiler.json";
pub(crate) const PENDING_FILE: &str = "pending.json";
const STAGE_DIR: &str = "stage";
const BUNDLE_DIR: &str = "bundles";

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending<S> {
    schema: u32,
    native: S,
    probe: S,
    reason: S,
}

fn ensure_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(path).map_err(|err| {
        Error::new(
            "reconcile",
            format!("create private state directory: {err}"),
        )
    })?;
    let metadata = fs::symlink_metadata(path)
        .map_err(|err| Error::new("reconcile", format!("inspect state directory: {err}")))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(Error::new(
            "reconcile",
            "state directory must be a real directory",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .map_err(|err| Error::new("reconcile", format!("protect state directory: {err}")))?;
    }
    Ok(())
}

fn stage_path(root: &Path) -> Result<PathBuf> {
    let stage = root.join(STAGE_DIR);
    ensure_dir(&stage)?;
    // An interrupted adapter can leave files before writing its ownership marker.
    // Never remove or rename an unmarked tree.
    if !stage
        .join(".pi-aot-stage")
        .try_exists()
        .map_err(|err| Error::new("stage", err.to_string()))?
        && fs::read_dir(&stage)
            .map_err(|err| Error::new("stage", err.to_string()))?
            .next()
            .is_some()
    {
        let retry = root.join("stage-retry");
        ensure_dir(&retry)?;
        return Ok(retry);
    }
    Ok(stage)
}

fn adapter_path() -> Result<PathBuf> {
    let executable = std::env::current_exe()
        .map_err(|err| Error::new("reconcile", format!("locate pi-aot executable: {err}")))?;
    let parent = executable
        .parent()
        .ok_or_else(|| Error::new("reconcile", "pi-aot executable has no parent directory"))?;
    let path = parent.join("adapter").join("main.js");
    if !path.is_absolute() || !path.is_file() {
        return Err(Error::new(
            "reconcile",
            format!("bundled adapter is unavailable at {}", path.display()),
        ));
    }
    Ok(path)
}

fn request(
    p: &Profile,
    stage: &Path,
    bundles: &Path,
    entries: Vec<Entry>,
    op: Op,
    force: bool,
) -> Request {
    Request {
        schema: 1,
        op,
        profile_id: p.id.clone(),
        agent_dir: p.agent_dir.clone(),
        package_root: p.upstream.package_root.clone().unwrap_or_default(),
        stage_dir: stage.to_path_buf(),
        bundle_dir: bundles.to_path_buf(),
        bun_path: PathBuf::new(),
        entries,
        bundle_keys: Default::default(),
        excluded: Vec::new(),
        force,
    }
}

fn with_compiler(mut req: Request, compiler: &crate::model::Compiler) -> Request {
    req.bun_path = compiler.path.clone();
    req
}

fn write_pending(p: &Profile, k: &Keys, reason: &str) -> Result<()> {
    ensure_dir(&p.state_root)?;
    let bytes = serde_json::to_vec(&Pending {
        schema: 1,
        native: k.native.as_str(),
        probe: k.probe.as_str(),
        reason,
    })
    .map_err(|err| Error::new("reconcile", format!("encode pending state: {err}")))?;
    let mut temp = tempfile::NamedTempFile::new_in(&p.state_root)
        .map_err(|err| Error::new("reconcile", format!("create pending state: {err}")))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o600))
            .map_err(|err| Error::new("reconcile", format!("protect pending state: {err}")))?;
    }
    temp.write_all(&bytes)
        .map_err(|err| Error::new("reconcile", format!("write pending state: {err}")))?;
    temp.as_file()
        .sync_all()
        .map_err(|err| Error::new("reconcile", format!("sync pending state: {err}")))?;
    temp.persist(p.state_root.join(PENDING_FILE))
        .map_err(|err| Error::new("reconcile", format!("replace pending state: {err}")))?;
    #[cfg(unix)]
    File::open(&p.state_root)
        .and_then(|dir| dir.sync_all())
        .map_err(|err| Error::new("reconcile", format!("sync profile state: {err}")))?;
    Ok(())
}

pub(crate) fn pending_state(p: &Profile) -> Result<&'static str> {
    let path = p.state_root.join(PENDING_FILE);
    match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok("none"),
        Err(err) => {
            return Err(Error::new(
                "reconcile",
                format!("inspect pending state: {err}"),
            ))
        }
        Ok(meta) if !meta.is_file() || meta.len() > 65536 => return Ok("invalid"),
        Ok(_) => {}
    }
    let bytes = fs::read(path)
        .map_err(|err| Error::new("reconcile", format!("read pending state: {err}")))?;
    let Ok(record) = serde_json::from_slice::<Pending<String>>(&bytes) else {
        return Ok("invalid");
    };
    if record.schema != 1
        || ![record.native, record.probe]
            .iter()
            .all(|key| key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Ok("invalid");
    }
    Ok(match record.reason.as_str() {
        "daily mode never runs user probes" => "present (daily validation deferred)",
        "probe approval required" => "present (probe approval required)",
        "inputs changed before probe" | "inputs changed before publish" => {
            "present (inputs changed)"
        }
        "probe approval became stale" | "probe approval became stale before publish" => {
            "present (approval stale)"
        }
        "attributed probe failure requires exclusion retry" => "present (exclusion retry required)",
        _ => "present (validation incomplete)",
    })
}

pub(crate) fn clear_pending(p: &Profile) -> Result<()> {
    remove_pending(p, PENDING_FILE)?;
    remove_pending(p, PENDING_COMPILER)?;
    #[cfg(unix)]
    File::open(&p.state_root)
        .and_then(|dir| dir.sync_all())
        .map_err(|err| Error::new("reconcile", format!("sync profile state: {err}")))?;
    Ok(())
}

fn remove_pending(p: &Profile, name: &str) -> Result<()> {
    let path = p.state_root.join(name);
    match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(Error::new(
            "reconcile",
            format!("inspect pending state: {err}"),
        )),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => Err(
            Error::new("reconcile", "pending state must be a regular file"),
        ),
        Ok(_) => fs::remove_file(&path)
            .map_err(|err| Error::new("reconcile", format!("remove pending state: {err}"))),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeExclusions {
    variant: String,
    entries: Vec<PathBuf>,
}

fn exclusions(p: &Profile, snapshot: &Snapshot, k: &Keys) -> Result<Vec<String>> {
    let mut ids = policy::excluded(p, k)?;
    let Some(file) = std::env::var_os("PI_AOT_BENCH_RUNTIME_EXCLUSIONS_FILE") else {
        return Ok(ids);
    };
    let bytes = fs::read(file).map_err(|e| Error::new("benchmark", e.to_string()))?;
    let core: RuntimeExclusions =
        serde_json::from_slice(&bytes).map_err(|e| Error::new("benchmark", e.to_string()))?;
    let mut paths: BTreeSet<_> = core.entries.iter().collect();
    if core.variant != "core-aot" || paths.len() != core.entries.len() {
        return Err(Error::new("benchmark", "invalid core exclusions"));
    }
    for entry in snapshot
        .entries
        .iter()
        .filter(|e| e.enabled && e.origin == "global")
    {
        let source = entry
            .source
            .canonicalize()
            .map_err(|e| Error::new("benchmark", e.to_string()))?;
        if !paths.remove(&source) {
            return Err(Error::new(
                "benchmark",
                "missing global entry in core exclusions",
            ));
        }
        ids.push(entry.id.clone());
    }
    if !paths.is_empty() {
        return Err(Error::new("benchmark", "unknown core exclusion"));
    }
    ids.sort();
    ids.dedup();
    Ok(ids)
}

fn embedded(snapshot: &Snapshot, excluded: &[String]) -> Vec<Entry> {
    let excluded: BTreeSet<&str> = excluded.iter().map(String::as_str).collect();
    snapshot
        .entries
        .iter()
        .filter(|entry| {
            entry.enabled && entry.origin == "global" && !excluded.contains(entry.id.as_str())
        })
        .cloned()
        .collect()
}

fn dispatch_path(path: &Path) -> std::borrow::Cow<'_, Path> {
    #[cfg(windows)]
    if let Some(text) = path.to_str() {
        if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{unc}")).into();
        }
        if let Some(dos) = text
            .strip_prefix(r"\\?\")
            .filter(|s| s.as_bytes().get(1) == Some(&b':'))
        {
            return Path::new(dos).into();
        }
    }
    path.into()
}

#[cfg(all(test, windows))]
#[test]
fn dispatch_aliases() {
    for (source, alias) in [
        (r"C:\a", r"\\?\C:\a"),
        (r"\\srv\share\a", r"\\?\UNC\srv\share\a"),
    ] {
        assert_eq!(
            dispatch_path(Path::new(source)),
            dispatch_path(Path::new(alias))
        );
    }
}

/// Entries the build serves from its own bundles.
/// Match adapter/patch.ts: ambiguous sources and shared bundles stay runtime-only.
pub(crate) fn compiled(entries: &[Entry]) -> Vec<&Entry> {
    let mut sources = std::collections::BTreeMap::new();
    for entry in entries {
        *sources.entry(dispatch_path(&entry.source)).or_insert(0) += 1;
    }
    let mut bundles = std::collections::BTreeMap::<_, Vec<_>>::new();
    for entry in entries {
        if entry.enabled
            && entry.origin == "global"
            && sources[&dispatch_path(&entry.source)] == 1
            && entry.source.is_absolute()
        {
            if let Some(bundle) = &entry.bundle {
                if bundle.is_absolute() && dispatch_path(bundle) != dispatch_path(&entry.source) {
                    bundles
                        .entry(dispatch_path(bundle))
                        .or_default()
                        .push(entry);
                }
            }
        }
    }
    bundles
        .into_values()
        .filter(|same| same.len() == 1)
        .flatten()
        .collect()
}

fn active(generation: crate::model::Generation, reused: bool) -> Decision {
    if crate::cli::reporting() {
        let count = compiled(&generation.candidate.snapshot.entries).len();
        if reused {
            crate::cli::result("Reused", "existing build active", Some(count));
        } else {
            crate::cli::result("Ready", "build active", Some(count));
        }
    }
    Decision::Active(Box::new(generation))
}

fn official(reason: &'static str) -> Decision {
    crate::cli::result("Official", reason, None);
    Decision::Official
}

pub(crate) fn current_fresh(p: &Profile, snapshot: &Snapshot) -> Result<bool> {
    let check = observe::check(p, snapshot)?;
    Ok(!check.rediscover && check.changes.is_empty())
}

fn hold_allows(
    p: &Profile,
    generation: Option<&crate::model::Generation>,
    compiler: &crate::model::Compiler,
    mode: Mode,
) -> Result<bool> {
    if mode == Mode::Rebuild {
        return Ok(true);
    }
    if rollback::held_compiler(p, compiler)? {
        return Ok(false);
    }
    if let Some(generation) = generation {
        if rollback::held(p, &generation.candidate.keys.native)?
            || rollback::held(p, &generation.id)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn fresh_graph(
    p: &Profile,
    inputs: &Inputs<'_>,
    req: &Request,
) -> Result<(Snapshot, crate::model::Reply)> {
    let inspected = inputs.inspect(req)?;
    let snapshot = observe::observe_graph(
        p,
        &inspected.entries,
        &inspected.watch_paths,
        &inputs.snapshot.compiler,
        observe::read_epoch(p)?,
    )?;
    let keys = keys::keys(&snapshot, &[]);
    for failure in &inspected.failures {
        let Some(id) = failure
            .entry_id
            .as_deref()
            .filter(|_| failure.phase == "inspect")
        else {
            return Err(Error::new(
                "reconcile",
                "unattributed adapter inspection failure",
            ));
        };
        policy::record_failure(p, &keys, id, &failure.reason)?;
    }
    Ok((snapshot, inspected))
}

fn candidate_for(
    p: &Profile,
    mode: Mode,
    snapshot: &Snapshot,
    k: &Keys,
    inputs: &Inputs<'_>,
    req: &Request,
    inspected: &crate::model::Reply,
) -> Result<Option<Candidate>> {
    let mut excluded = exclusions(p, snapshot, k)?;
    let selected = embedded(snapshot, &excluded);
    let selected_keys = keys::keys(snapshot, &selected);
    let mut prepare = with_compiler(
        Request {
            op: Op::Prepare,
            entries: inspected.entries.clone(),
            bundle_keys: selected_keys.bundle_keys.clone(),
            excluded: excluded.clone(),
            force: mode == Mode::Rebuild,
            ..req.clone()
        },
        &snapshot.compiler,
    );

    for attempt in 0..=1 {
        if attempt == 0 {
            crate::cli::step("Prepare", "Bundling extensions", "Bundled extensions");
        } else {
            crate::cli::step(
                "Retry",
                "Bundling again without the failed extensions",
                "Bundled extensions without them",
            );
        }
        let reply = inputs.prepare(&prepare)?;
        let failures: Vec<_> = reply
            .failures
            .iter()
            .filter(|f| f.phase != "exclude")
            .collect();
        if !failures.is_empty() {
            let attributed: Option<Vec<_>> = failures
                .iter()
                .map(|f| {
                    let id = f.entry_id.as_deref()?;
                    // An unknown id blames nothing we can exclude.
                    selected_keys.exclusions.get(id)?;
                    Some((id, &f.reason))
                })
                .collect();
            if let Some(attributed) = attributed.filter(|_| attempt == 0) {
                crate::cli::build::done(match attributed.len() {
                    1 => "One extension could not be bundled".into(),
                    n => format!("{n} extensions could not be bundled"),
                });
                for (id, reason) in attributed {
                    policy::record_failure(p, &selected_keys, id, reason)?;
                }
                excluded = exclusions(p, snapshot, &selected_keys)?;
                prepare.excluded = excluded.clone();
                continue;
            }
            return Err(Error::new("reconcile", "adapter prepare reported failures"));
        }
        if !current_fresh(p, snapshot)? {
            return Err(Error::new("reconcile", "inputs changed during preparation"));
        }
        let bundled = crate::cli::build::extensions(compiled(&reply.entries).len());
        crate::cli::build::done(if attempt == 0 {
            format!("Bundled {bundled}")
        } else {
            format!("Bundled {bundled} without the rest")
        });
        let all_embedded = embedded(
            &Snapshot {
                entries: reply.entries.clone(),
                ..snapshot.clone()
            },
            &excluded,
        );
        let mut watched_paths = reply.watch_paths.clone();
        watched_paths.extend(all_embedded.iter().filter_map(|entry| entry.bundle.clone()));
        watched_paths.extend(
            all_embedded
                .iter()
                .flat_map(|entry| entry.chunks.iter().cloned()),
        );
        // Staged assets are outputs checked by the generation store, not launch inputs.
        watched_paths.sort();
        watched_paths.dedup();
        let prepared_snapshot = observe::observe_graph(
            p,
            &reply.entries,
            &watched_paths,
            &snapshot.compiler,
            snapshot.install_epoch,
        )?;
        let final_keys = keys::keys(&prepared_snapshot, &all_embedded);
        crate::cli::step("Compile", "Compiling Pi", "Compiled Pi");
        let candidate = inputs.compile(&prepare, &reply)?;
        let mut candidate = candidate;
        candidate.snapshot = prepared_snapshot;
        candidate.keys = final_keys;
        crate::cli::step("Smoke", "Starting the compiled Pi", "Compiled Pi starts");
        probe::trusted_smoke(&candidate)?;
        candidate.validation.trusted_smoke = true;
        return Ok(Some(candidate));
    }
    Ok(None)
}

fn reusable(g: &Guard, p: &Profile, c: &Candidate) -> Result<bool> {
    Ok(!g.dirty()?
        && current_fresh(p, &c.snapshot)?
        && keys::keys(
            &c.snapshot,
            &embedded(&c.snapshot, &exclusions(p, &c.snapshot, &c.keys)?),
        ) == c.keys)
}

/// Whether a new build would need an approval that this run cannot ask for. Building it on every
/// launch only to throw it away would delay Pi each time.
fn awaits_approval(
    p: &Profile,
    mode: Mode,
    current: Option<&crate::model::Generation>,
) -> Result<bool> {
    if !matches!(mode, Mode::Launch | Mode::Mutation) || consent::asks(mode) {
        return Ok(false);
    }
    // An update can restore the approved inputs, so an earlier refusal does not settle it.
    if mode == Mode::Launch
        && !matches!(
            pending_state(p)?,
            "none" | "invalid" | "present (inputs changed)"
        )
    {
        return Ok(true);
    }
    let Some(snapshot) = current.map(|g| &g.candidate.snapshot) else {
        return Ok(false);
    };
    // Builds without extensions are not tested, and the epoch alone keeps an approval valid.
    Ok(snapshot
        .entries
        .iter()
        .any(|entry| entry.enabled && entry.origin == "global")
        && observe::check(p, snapshot)?
            .changes
            .iter()
            .any(|change| !matches!(change, observe::Change::Epoch { .. })))
}

/// Whether the next launch starts the active build as it is.
pub(crate) fn launches_current(g: &Guard, p: &Profile) -> Result<bool> {
    let Some(current) = store::current(p)? else {
        return Ok(false);
    };
    let compiler = observe::read_compiler(p)?;
    Ok(hold_allows(p, Some(&current), &compiler, Mode::Launch)?
        && reusable(g, p, &current.candidate)?)
}

fn reconcile_with(g: &Guard, p: &Profile, mode: Mode, adapter: &Path) -> Result<Decision> {
    if !p.state_root.is_absolute() || !adapter.is_absolute() {
        return Err(Error::new(
            "reconcile",
            "profile and adapter paths must be absolute",
        ));
    }
    ensure_dir(&p.state_root)?;
    let bundles = p.state_root.join(BUNDLE_DIR);
    ensure_dir(&bundles)?;

    let current = store::current(p)?;
    let compiler = observe::read_compiler(p)?;
    if !hold_allows(p, current.as_ref(), &compiler, mode)? {
        return Ok(official("rollback hold"));
    }
    if mode == Mode::Rebuild {
        policy::clear_automatic(p)?;
    } else if let Some(current) = &current {
        let c = &current.candidate;
        if reusable(g, p, c)? {
            // Repair an interrupted activation or a relocated manager before handing off.
            crate::shim::refresh_direct(p, current)?;
            if matches!(mode, Mode::Setup | Mode::UpdateBun | Mode::Daily) {
                clear_pending(p)?;
            }
            return Ok(active(current.clone(), true));
        }
    }
    if awaits_approval(p, mode, current.as_ref())? {
        return Ok(Decision::Pending);
    }
    crate::cli::step(
        "Inspect",
        "Checking Pi and extensions",
        "Checked Pi and extensions",
    );
    let stage = stage_path(&p.state_root)?;
    let observed = observe::observe(p, None, mode == Mode::Rebuild)?;
    let req = with_compiler(
        request(
            p,
            &stage,
            &bundles,
            observed.entries.clone(),
            Op::Inspect,
            mode == Mode::Rebuild,
        ),
        &compiler,
    );
    let adapter_file = adapter;
    let inspect_inputs = Inputs {
        adapter: adapter_file,
        snapshot: &observed,
        keys: &keys::keys(&observed, &[]),
    };
    let (mut snapshot, inspected) = fresh_graph(p, &inspect_inputs, &req)?;
    let found = snapshot.entries.iter().filter(|e| e.enabled).count();
    crate::cli::build::done(format!(
        "Pi {}, {}",
        p.upstream.version,
        crate::cli::build::extensions(found)
    ));
    // Inspection succeeded even if a rollback hold ends the build next.
    crate::cli::build::pause();
    let source_snapshot = snapshot.clone();
    let discovered = keys::keys(&snapshot, &[]);
    let excluded = exclusions(p, &snapshot, &discovered)?;
    // Restore only unchanged embedded outputs when a runtime-only input changed.
    if let Some(previous) = current.as_ref().filter(|_| mode != Mode::Rebuild) {
        let old = &previous.candidate.snapshot;
        let old_inputs = keys::keys(old, &[]);
        for entry in &mut snapshot.entries {
            if excluded.contains(&entry.id)
                || old_inputs.exclusions.get(&entry.id) != discovered.exclusions.get(&entry.id)
            {
                continue;
            }
            if let Some(prior) = old
                .entries
                .iter()
                .find(|e| e.id == entry.id && e.bundle.is_some())
            {
                entry.bundle.clone_from(&prior.bundle);
                entry.chunks.clone_from(&prior.chunks);
            }
        }
        snapshot = observe::observe_graph(
            p,
            &snapshot.entries,
            &inspected.watch_paths,
            &compiler,
            snapshot.install_epoch,
        )?;
    }
    let final_keys = keys::keys(&snapshot, &[]);
    let inputs = Inputs {
        adapter: adapter_file,
        snapshot: &snapshot,
        keys: &final_keys,
    };

    let selected = embedded(&snapshot, &excluded);
    let k = keys::keys(&snapshot, &selected);
    if rollback::held(p, &k.native)? && mode != Mode::Rebuild {
        return Ok(official("build held after rollback"));
    }
    if rollback::held_compiler(p, &snapshot.compiler)? && mode != Mode::Rebuild {
        return Ok(official("compiler held after rollback"));
    }

    let cached = if mode == Mode::Rebuild {
        None
    } else {
        store::lookup(p, &k.native)?
    };
    let reused = cached.is_some();
    let mut candidate = if let Some(cached) = cached {
        crate::cli::step("Load", "Checking the cached build", "Cached build ready");
        let mut candidate = cached.candidate;
        candidate.snapshot = snapshot.clone();
        candidate.keys = k.clone();
        candidate.validation.permit = None;
        candidate.validation.verdict = None;
        candidate
    } else {
        match candidate_for(
            p,
            mode,
            &source_snapshot,
            &discovered,
            &inputs,
            &req,
            &inspected,
        )? {
            Some(candidate) => candidate,
            None => return Ok(official("preparation produced no candidate")),
        }
    };

    let snapshot = candidate.snapshot.clone();
    if snapshot.profile != *p {
        return Err(Error::new(
            "reconcile",
            "candidate snapshot belongs to another profile",
        ));
    }
    let requires_probe = snapshot
        .entries
        .iter()
        .any(|entry| entry.enabled && entry.origin == "global");
    if requires_probe {
        if mode == Mode::Daily {
            write_pending(p, &candidate.keys, "daily mode never runs user probes")?;
            crate::cli::result("Pending", "interactive validation required", None);
            return Ok(Decision::Pending);
        }
        crate::cli::build::pause();
        crate::cli::step("Consent", "", "");
        let decision = consent::authorize(p, &candidate.keys, mode)?;
        let permit = match decision {
            Decision::Approved(permit) => permit,
            Decision::Pending => {
                write_pending(p, &candidate.keys, "probe approval required")?;
                crate::cli::result("Pending", "approval required", None);
                return Ok(Decision::Pending);
            }
            _ => return Ok(official("approval unavailable")),
        };
        let fresh = observe::observe(p, Some(&snapshot), false)?;
        let check = observe::check(p, &snapshot)?;
        let fresh_keys = keys::keys(
            &fresh,
            &embedded(&fresh, &exclusions(p, &fresh, &candidate.keys)?),
        );
        if check.rediscover || !check.changes.is_empty() || fresh_keys != candidate.keys {
            write_pending(p, &candidate.keys, "inputs changed before probe")?;
            return Ok(official("inputs changed before validation"));
        }
        let permit = match consent::recheck(p, &fresh_keys, &permit) {
            Ok(permit) => permit,
            Err(_) => {
                write_pending(p, &fresh_keys, "probe approval became stale")?;
                return Ok(official("approval expired before validation"));
            }
        };
        candidate.validation.permit = Some(permit.clone());
        crate::cli::step(
            "Validate",
            "Testing extensions",
            "Extensions match official Pi",
        );
        match probe::validate(&candidate, &permit)? {
            Verdict::Verified => {
                candidate.validation.verdict = Some(Verdict::Verified);
                crate::cli::build::pause();
            }
            Verdict::Attributed(ids) if ids.len() == 1 && mode != Mode::Daily => {
                policy::record_failure(
                    p,
                    &candidate.keys,
                    &ids[0],
                    "authorized probe attributed failure",
                )?;
                write_pending(
                    p,
                    &candidate.keys,
                    "attributed probe failure requires exclusion retry",
                )?;
                return Ok(official("validation failed; exclusion retry required"));
            }
            Verdict::Attributed(_) => return Ok(official("validation failed")),
            Verdict::Unverified(reason) => {
                write_pending(p, &candidate.keys, &reason)?;
                return Ok(official("validation could not verify the build"));
            }
        }
    } else {
        candidate.validation.verdict = Some(Verdict::Verified);
    }

    let latest = observe::observe(p, Some(&snapshot), false)?;
    let latest_check = observe::check(p, &snapshot)?;
    if latest_check.rediscover || !latest_check.changes.is_empty() || latest != snapshot {
        write_pending(p, &candidate.keys, "inputs changed before publish")?;
        return Ok(official("inputs changed before activation"));
    }
    if let Some(permit) = &candidate.validation.permit {
        let current_keys = keys::keys(
            &latest,
            &embedded(&latest, &exclusions(p, &latest, &candidate.keys)?),
        );
        if consent::recheck(p, &current_keys, permit).is_err() {
            write_pending(
                p,
                &current_keys,
                "probe approval became stale before publish",
            )?;
            return Ok(official("approval expired before activation"));
        }
    }
    if rollback::held(p, &candidate.keys.native)? && mode != Mode::Rebuild {
        return Ok(official("build held after rollback"));
    }
    if rollback::held_compiler(p, &candidate.snapshot.compiler)? && mode != Mode::Rebuild {
        return Ok(official("compiler held after rollback"));
    }
    publish_if_fresh(g, p, mode, &candidate, &snapshot)?;
    let Some(generation) = store::current(p)? else {
        return Ok(official("no active build after publication"));
    };
    if mode == Mode::Rebuild {
        rollback::clear_hold(p)?;
    }
    // Launch and mutation may publish with the working compiler while an upgrade waits.
    if !matches!(mode, Mode::Launch | Mode::Mutation)
        || !p
            .state_root
            .join(PENDING_COMPILER)
            .try_exists()
            .map_err(|err| Error::new("reconcile", format!("inspect pending compiler: {err}")))?
    {
        clear_pending(p)?;
    }
    Ok(active(generation, reused))
}

fn publish_if_fresh(
    g: &Guard,
    p: &Profile,
    mode: Mode,
    candidate: &Candidate,
    snapshot: &Snapshot,
) -> Result<()> {
    let check = observe::check(p, snapshot)?;
    if check.rediscover || !check.changes.is_empty() {
        return Err(Error::new("reconcile", "inputs changed before publish"));
    }
    if let Some(permit) = &candidate.validation.permit {
        let current = observe::observe(p, Some(snapshot), false)?;
        let current_keys = keys::keys(
            &current,
            &embedded(&current, &exclusions(p, &current, &candidate.keys)?),
        );
        consent::recheck(p, &current_keys, permit)?;
    }
    if mode != Mode::Rebuild
        && (rollback::held(p, &candidate.keys.native)?
            || rollback::held_compiler(p, &candidate.snapshot.compiler)?)
    {
        return Err(Error::new(
            "reconcile",
            "candidate is held against activation",
        ));
    }
    crate::cli::step("Activate", "Activating the build", "Activated the build");
    store::publish(g, candidate, snapshot)?;
    if g.dirty()? {
        g.clear()?;
    }
    Ok(())
}

pub fn reconcile(g: &Guard, p: &Profile, mode: Mode) -> Result<Decision> {
    if p.upstream.package_root.is_none() {
        return Ok(official("Pi package unavailable"));
    }
    let launch = matches!(mode, Mode::Launch | Mode::Mutation);
    let _hashes = crate::hashes::Scope::open(&p.state_root, launch);
    adapter_path().and_then(|adapter| reconcile_with(g, p, mode, &adapter))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock;
    use crate::model::{Candidate, Compiler, Profile, Upstream, ValidationRecord};
    use sha2::Digest;
    use std::fs;
    use tempfile::tempdir;

    fn profile(root: &Path) -> Profile {
        let package = root.join("pi");
        Profile {
            id: "synthetic-profile".into(),
            agent_dir: root.join("agent"),
            upstream: Upstream {
                install_root: package.clone(),
                executable: package.join("bin/pi"),
                package_root: Some(package.join("package")),
                version: "1.10.0".into(),
            },
            state_root: root.join("state"),
        }
    }

    #[test]
    fn opaque_setup_stops_before_registration() {
        let tmp = tempdir().unwrap();
        let mut p = profile(tmp.path());
        p.upstream.package_root = None;
        let result = crate::manage::manage(crate::model::Command::Setup, &p, reconcile);
        assert!(result.unwrap_err().cause.contains("--upstream"));
        assert!(!p.state_root.exists());
    }

    fn compiler(root: &Path) -> Compiler {
        let path = root.join("bun");
        fs::write(&path, b"synthetic bun").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        Compiler {
            path,
            revision: "synthetic-rev".into(),
            digest: format!("{:x}", sha2::Sha256::digest(b"synthetic bun")),
        }
    }

    fn seed_compiler(p: &Profile, compiler: &Compiler) {
        fs::create_dir_all(&p.state_root).unwrap();
        fs::write(
            p.state_root.join("compiler.json"),
            serde_json::to_vec(compiler).unwrap(),
        )
        .unwrap();
    }

    fn executable(path: &Path, source: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn interrupted_stage_is_preserved() {
        let tmp = tempdir().unwrap();
        let stage = tmp.path().join(STAGE_DIR);
        fs::create_dir(&stage).unwrap();
        assert_eq!(stage_path(tmp.path()).unwrap(), stage);
        fs::write(stage.join("partial"), "keep").unwrap();
        assert_eq!(
            stage_path(tmp.path()).unwrap(),
            tmp.path().join("stage-retry")
        );
        assert_eq!(fs::read(stage.join("partial")).unwrap(), b"keep");
        fs::write(stage.join(".pi-aot-stage"), "pi-aot-v1").unwrap();
        assert_eq!(stage_path(tmp.path()).unwrap(), stage);
    }

    const SCRIPT: &str = r#"#!/usr/bin/python3
import json,sys,pathlib
P=pathlib.Path
root=P(__file__).parent
def log(op):
    with (root/'calls').open('a') as f: print(op,file=f)
if sys.argv[1]=='--revision':
    log('revision'); print('synthetic-rev'); sys.exit()
if sys.argv[1]=='build':
    log('build'); out=P('out/pi')
    out.write_text('#!/bin/sh\nif [ "$1" = --version ]; then echo 1.10.0; else echo --aot-smoke; fi\n')
    out.chmod(0o700); sys.exit()
r=json.load(sys.stdin); log(r['op']); stage=P(r['stageDir'])
source=P(r['agentDir'])/'runtime.ts'
entries=[dict(id=x.stem,origin='global',source=str(x),enabled=True,dependencies=[],assets=[],bundle=None,chunks=[]) for x in sorted(source.parent.glob('*.ts'))]
reply=dict(schema=1,entries=entries,watchPaths=[str(source)],cli=None,workers=[],assets=[],failures=[])
if r['op']=='prepare':
    log('force' if r['force'] else 'reuse')
    log('excluded='+','.join(r['excluded']))
    # One failure list for the first prepare, one for the retry.
    if (root/'failures.json').exists():
        reply['failures']=json.loads((root/'failures.json').read_text())[bool(r['excluded'])]
    files=[stage/x for x in ['dist/bun/cli.js','src/utils/image-resize-worker.ts','src/extensions/codemode/worker.ts']]
    for x in files: x.parent.mkdir(parents=True,exist_ok=True); x.touch()
    (stage/'out').mkdir(exist_ok=True); (stage/'out/pi').unlink(missing_ok=True)
    reply.update(cli=str(files[0]),workers=list(map(str,files[1:])))
print(json.dumps(reply))
"#;

    #[test]
    fn counted_transitions() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let p = profile(root);
        fs::create_dir_all(&p.agent_dir).unwrap();
        fs::create_dir_all(p.upstream.package_root.as_ref().unwrap()).unwrap();
        let mut bun = compiler(root);
        executable(&bun.path, SCRIPT);
        bun.digest = format!("{:x}", sha2::Sha256::digest(SCRIPT));
        seed_compiler(&p, &bun);
        let adapter = root.join("adapter.js");
        fs::write(&adapter, "").unwrap();
        let g = lock::acquire(&crate::profile::install_state_root(&p)).unwrap();
        let run = |mode| reconcile_with(&g, &p, mode, &adapter).unwrap();
        let calls = || fs::read_to_string(root.join("calls")).unwrap();
        assert!(matches!(run(Mode::Setup), Decision::Active(_)));
        let first = calls();
        assert_eq!(first.matches("build").count(), 1);
        assert!(matches!(run(Mode::Launch), Decision::Active(_)));
        assert_eq!(calls(), first);
        assert!(matches!(run(Mode::Rebuild), Decision::Active(_)));
        assert_eq!(calls().matches("build").count(), 2);
        assert_eq!(calls().matches("force").count(), 1);
        let source = p.agent_dir.join("runtime.ts");
        fs::write(&source, "runtime").unwrap();
        let mut keys = store::current(&p).unwrap().unwrap().candidate.keys;
        keys.exclusions.insert("runtime".into(), "manual".into());
        policy::set_manual(&p, &keys, "runtime", "fixture").unwrap();
        assert_eq!(run(Mode::Launch), Decision::Pending);
        assert_eq!(
            calls().matches("build").count(),
            2,
            "runtime-only change must not rebuild"
        );
        let waiting = calls();
        assert_eq!(run(Mode::Launch), Decision::Pending);
        assert_eq!(calls(), waiting, "a waiting build is not prepared again");
        fs::write(
            p.upstream
                .package_root
                .as_ref()
                .unwrap()
                .join("package.json"),
            "{}",
        )
        .unwrap();
        assert_eq!(run(Mode::Daily), Decision::Pending);
        assert_eq!(calls().matches("build").count(), 3);
        assert_eq!(calls().matches("reuse").count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn attributed_prepare_failures_retry_once() {
        // Failures as (entry, phase), first prepare then retry; expected result, prepares, recorded.
        type Failures = &'static [(Option<&'static str>, &'static str)];
        type Case = (
            Failures,
            Failures,
            bool,
            &'static [&'static str],
            &'static [&'static str],
        );
        let both: Failures = &[(Some("a"), "bundle"), (Some("b"), "inspect")];
        let cases: [Case; 5] = [
            (&both[..1], &[], true, &["", "a"], &["a"]),
            (both, &[], true, &["", "a,b"], &["a", "b"]),
            (
                both,
                &[(Some("c"), "bundle")],
                false,
                &["", "a,b"],
                &["a", "b"],
            ),
            (
                &[(Some("a"), "bundle"), (None, "patch")],
                &[],
                false,
                &[""],
                &[],
            ),
            (
                &[(Some("a"), "bundle"), (Some("unknown"), "bundle")],
                &[],
                false,
                &[""],
                &[],
            ),
        ];
        for (first, retry, succeeds, prepares, recorded) in cases {
            let tmp = tempdir().unwrap();
            let root = tmp.path();
            let p = profile(root);
            fs::create_dir_all(&p.agent_dir).unwrap();
            fs::create_dir_all(p.upstream.package_root.as_ref().unwrap()).unwrap();
            for id in ["a", "b", "c"] {
                fs::write(p.agent_dir.join(format!("{id}.ts")), id).unwrap();
            }
            let failures = [first, retry].map(|list| {
                list.iter()
                    .map(|(id, phase)| {
                        serde_json::json!({"entryId": id, "phase": phase, "reason": "fixture"})
                    })
                    .collect::<Vec<_>>()
            });
            fs::write(
                root.join("failures.json"),
                serde_json::to_vec(&failures).unwrap(),
            )
            .unwrap();
            let mut bun = compiler(root);
            executable(&bun.path, SCRIPT);
            bun.digest = format!("{:x}", sha2::Sha256::digest(SCRIPT));
            seed_compiler(&p, &bun);
            let adapter = root.join("adapter.js");
            fs::write(&adapter, "").unwrap();
            let g = lock::acquire(&crate::profile::install_state_root(&p)).unwrap();

            let result = reconcile_with(&g, &p, Mode::Launch, &adapter);
            if succeeds {
                assert_eq!(result.unwrap(), Decision::Pending, "{first:?}");
            } else {
                assert!(result.is_err(), "{first:?}");
            }
            let calls = fs::read_to_string(root.join("calls")).unwrap();
            let excluded: Vec<_> = calls
                .lines()
                .filter_map(|line| line.strip_prefix("excluded="))
                .collect();
            assert_eq!(excluded, prepares, "{first:?}");
            assert_eq!(calls.matches("build").count(), usize::from(succeeds));
            let state: serde_json::Value = fs::read(p.state_root.join("exclusions.json"))
                .map(|bytes| serde_json::from_slice(&bytes).unwrap())
                .unwrap_or_default();
            let mut ids: Vec<_> = state["automatic"]
                .as_object()
                .into_iter()
                .flat_map(|records| records.values())
                .map(|record| record["entry_id"].as_str().unwrap())
                .collect();
            ids.sort_unstable();
            assert_eq!(ids, recorded, "{first:?}");
        }
    }

    #[test]
    fn raced_input() {
        let tmp = tempdir().unwrap();
        let p = profile(tmp.path());
        fs::create_dir_all(&p.agent_dir).unwrap();
        let compiler = compiler(tmp.path());
        seed_compiler(&p, &compiler);
        let g = lock::acquire(&crate::profile::install_state_root(&p)).unwrap();

        let source = p
            .upstream
            .package_root
            .as_ref()
            .unwrap()
            .join("dist/bun/cli.js");
        executable(&source, "one");
        let entry = Entry {
            id: "global-one".into(),
            origin: "global".into(),
            source: source.clone(),
            enabled: true,
            dependencies: vec![],
            assets: vec![],
            bundle: Some(tmp.path().join("bundles/one.js")),
            chunks: vec![],
        };
        let before =
            observe::observe_graph(&p, &[entry], std::slice::from_ref(&source), &compiler, 0)
                .unwrap();
        assert_eq!(before.pi_digest.len(), 64);
        fs::write(&source, "two").unwrap();
        let check = observe::check(&p, &before).unwrap();
        assert!(check
            .changes
            .iter()
            .any(|change| matches!(change, observe::Change::Pi)));
        assert!(check.rediscover, "shared Pi edits require fresh discovery");
        let stage = p.state_root.join("candidate");
        fs::create_dir_all(&stage).unwrap();
        let executable = stage.join("pi");
        fs::write(&executable, b"candidate").unwrap();
        let candidate = Candidate {
            profile: p.clone(),
            stage,
            executable,
            snapshot: before.clone(),
            keys: keys::keys(&before, &[]),
            validation: ValidationRecord {
                trusted_smoke: true,
                permit: None,
                verdict: Some(Verdict::Verified),
            },
        };
        assert!(publish_if_fresh(&g, &p, Mode::Launch, &candidate, &before).is_err());
        assert!(
            store::current(&p).unwrap().is_none(),
            "stale candidate is not published"
        );
        drop(g);
    }

    #[test]
    fn unrelated_ui_change_starts_no_bun() {
        let tmp = tempdir().unwrap();
        let p = profile(tmp.path());
        fs::create_dir_all(&p.agent_dir).unwrap();
        fs::create_dir_all(p.upstream.package_root.as_ref().unwrap()).unwrap();
        let compiler = compiler(tmp.path());
        seed_compiler(&p, &compiler);
        let snapshot = observe::observe_graph(&p, &[], &[], &compiler, 0).unwrap();
        let stage = p.state_root.join("seed");
        fs::create_dir_all(&stage).unwrap();
        let executable = stage.join("pi");
        fs::write(&executable, b"validated fixture").unwrap();
        let candidate = Candidate {
            profile: p.clone(),
            stage,
            executable,
            snapshot: snapshot.clone(),
            keys: keys::keys(&snapshot, &[]),
            validation: ValidationRecord {
                trusted_smoke: true,
                permit: None,
                verdict: Some(Verdict::Verified),
            },
        };
        let g = lock::acquire(&crate::profile::install_state_root(&p)).unwrap();
        store::publish(&g, &candidate, &snapshot).unwrap();
        fs::write(p.agent_dir.join("settings.json"), br#"{"model":"changed"}"#).unwrap();
        assert!(
            matches!(
                reconcile_with(&g, &p, Mode::Launch, &tmp.path().join("missing-adapter.js")),
                Ok(Decision::Active(_))
            ),
            "irrelevant UI changes preserve the active generation without resolving or running Bun"
        );
        assert!(!g.dirty().unwrap());
    }
}
