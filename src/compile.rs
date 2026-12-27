//! Native compilation of the staged Pi copy.
//!
//! The adapter protocol request does not carry the bundled adapter entry, the
//! authoritative snapshot or its keys, so the caller supplies them in
//! [`Inputs`]. This module never invents a compiler identity or a validation
//! result: the compiler it invokes must be the one the snapshot names, and the
//! returned candidate is unvalidated.

use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::model::{
    decode_reply, Candidate, Error, Keys, Op, Reply, Request, Result, Snapshot, ValidationRecord,
};

const MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

/// Native invocation flags, in the order the build contract specifies them.
const BUILD_FLAGS: &[&str] = &[
    "--compile",
    "--aot",
    "--no-compile-function-source",
    "--aot-allow-code-from-disk",
    "--no-compile-autoload-bunfig",
    "--no-compile-autoload-dotenv",
    "--compile-autoload-package-json",
];

const CLI_ENTRY: &str = "./dist/bun/cli.js";
const WORKER_ENTRIES: &[&str] = &[
    "./src/utils/image-resize-worker.ts",
    "./src/extensions/codemode/worker.ts",
];

/// Caller-owned build inputs.
///
/// `adapter` is the bundled adapter entry run by the request's verified Bun.
/// `snapshot` and `keys` are authoritative: they are copied into the candidate,
/// never recomputed here.
pub struct Inputs<'a> {
    pub adapter: &'a Path,
    pub snapshot: &'a Snapshot,
    pub keys: &'a Keys,
}

impl Inputs<'_> {
    /// Run the adapter in inspect mode. Never starts a native build.
    pub fn inspect(&self, req: &Request) -> Result<Reply> {
        self.adapter(req, Op::Inspect)
    }

    /// Run the adapter in prepare mode and return its reply.
    pub fn prepare(&self, req: &Request) -> Result<Reply> {
        self.adapter(req, Op::Prepare)
    }

    /// Compile the staged Pi copy and return an unvalidated candidate.
    ///
    /// The candidate's stage is `<stageDir>/out`; nothing outside the stage is
    /// published, and a failed build leaves no output behind.
    pub fn compile(&self, req: &Request, r: &Reply) -> Result<Candidate> {
        req.validate()?;
        let stage = canonical_stage(req)?;
        self.verify_compiler(req)?;
        verify_entrypoints(&stage, r)?;

        let out_dir = req.stage_dir.join("out");
        let out_meta = fs::symlink_metadata(&out_dir)
            .map_err(|err| Error::new("compile", format!("inspect out dir: {err}")))?;
        if out_meta.file_type().is_symlink() || !out_meta.is_dir() {
            return Err(Error::new(
                "compile",
                "out directory must be a real directory inside stageDir",
            ));
        }

        let relative = outfile();
        let executable = req.stage_dir.join(relative);
        if fs::symlink_metadata(&executable).is_ok() {
            return Err(Error::new(
                "compile",
                format!("refusing to overwrite existing {}", executable.display()),
            ));
        }

        let mut cmd = Command::new(&req.bun_path);
        cmd.arg("build")
            .args(BUILD_FLAGS)
            .arg(CLI_ENTRY)
            .args(WORKER_ENTRIES)
            .arg("--outfile")
            .arg(relative)
            .current_dir(&req.stage_dir);

        let output = run(cmd, None)?;
        if !output.status.success() {
            let _ = fs::remove_file(&executable);
            return Err(Error::new(
                "compile",
                child_failure("native build", &output),
            ));
        }

        let published = match fs::canonicalize(&executable) {
            Ok(path) => path,
            Err(err) => {
                let _ = fs::remove_file(&executable);
                return Err(Error::new(
                    "compile",
                    format!("native build produced no executable: {err}"),
                ));
            }
        };
        if !published.starts_with(&stage) || !published.is_file() {
            let _ = fs::remove_file(&executable);
            return Err(Error::new(
                "compile",
                "native build output escaped stageDir",
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&published)
                .map_err(|err| Error::new("compile", format!("inspect executable: {err}")))?
                .permissions()
                .mode();
            if mode & 0o111 == 0 {
                let _ = fs::remove_file(&executable);
                return Err(Error::new(
                    "compile",
                    "native build output is not executable",
                ));
            }
        }

        Ok(Candidate {
            profile: self.snapshot.profile.clone(),
            stage: out_dir,
            executable,
            snapshot: self.snapshot.clone(),
            keys: self.keys.clone(),
            validation: ValidationRecord {
                trusted_smoke: false,
                permit: None,
                verdict: None,
            },
        })
    }

    fn adapter(&self, req: &Request, op: Op) -> Result<Reply> {
        req.validate()?;
        if req.op != op {
            return Err(Error::new(
                "compile",
                format!("request op {:?} does not match {:?}", req.op, op),
            ));
        }
        if !self.adapter.is_absolute() || !self.adapter.is_file() {
            return Err(Error::new(
                "compile",
                format!("adapter entry is not a file: {}", self.adapter.display()),
            ));
        }
        self.verify_compiler(req)?;
        let stage = canonical_stage(req)?;

        let payload = serde_json::to_vec(req)
            .map_err(|err| Error::new("compile", format!("encode adapter request: {err}")))?;
        let neutral = tempfile::Builder::new()
            .prefix("pi-aot-adapter-")
            .tempdir()
            .map_err(|err| Error::new("compile", format!("create neutral directory: {err}")))?;
        let mut cmd = Command::new(&req.bun_path);
        cmd.arg(self.adapter).current_dir(neutral.path());

        let output = run(cmd, Some(&payload))?;
        if !output.status.success() {
            return Err(Error::new(
                "compile",
                child_failure(&format!("adapter {op:?}"), &output),
            ));
        }
        if output.stdout.len() > MAX_OUTPUT_BYTES {
            return Err(Error::new(
                "compile",
                format!("adapter reply exceeds {MAX_OUTPUT_BYTES} bytes"),
            ));
        }
        let reply = decode_reply(&output.stdout)?;
        match op {
            Op::Inspect => {
                if reply.cli.is_some() || !reply.workers.is_empty() {
                    return Err(Error::new(
                        "compile",
                        "inspect reply must not carry a CLI or workers",
                    ));
                }
            }
            Op::Prepare => verify_entrypoints(&stage, &reply)?,
        }
        Ok(reply)
    }

    fn verify_compiler(&self, req: &Request) -> Result<()> {
        let expected = &self.snapshot.compiler;
        let mut file =
            fs::File::open(&expected.path).map_err(|err| Error::new("compile", err.to_string()))?;
        let mut hash = Sha256::new();
        std::io::copy(&mut file, &mut hash)
            .map_err(|err| Error::new("compile", err.to_string()))?;
        if format!("{:x}", hash.finalize()) != expected.digest {
            return Err(Error::new("compile", "compiler digest mismatch"));
        }
        if req.bun_path != expected.path {
            return Err(Error::new(
                "compile",
                format!(
                    "bunPath {} does not match snapshot compiler {}",
                    req.bun_path.display(),
                    expected.path.display()
                ),
            ));
        }
        let neutral = tempfile::Builder::new()
            .prefix("pi-aot-revision-")
            .tempdir()
            .map_err(|err| Error::new("compile", format!("create neutral directory: {err}")))?;
        let mut cmd = Command::new(&req.bun_path);
        cmd.arg("--revision").current_dir(neutral.path());
        let output = run(cmd, None)?;
        if !output.status.success() {
            return Err(Error::new(
                "compile",
                child_failure("bun --revision", &output),
            ));
        }
        let revision = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if revision != expected.revision {
            return Err(Error::new(
                "compile",
                "compiler revision does not match snapshot revision",
            ));
        }
        Ok(())
    }
}

fn outfile() -> &'static str {
    if cfg!(windows) {
        "out/pi.exe"
    } else {
        "out/pi"
    }
}

fn canonical_stage(req: &Request) -> Result<PathBuf> {
    let meta = fs::symlink_metadata(&req.stage_dir)
        .map_err(|err| Error::new("compile", format!("inspect stageDir: {err}")))?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(Error::new("compile", "stageDir must be a real directory"));
    }
    fs::canonicalize(&req.stage_dir)
        .map_err(|err| Error::new("compile", format!("canonicalize stageDir: {err}")))
}

fn canonical_file(stage: &Path, path: &Path, label: &str) -> Result<PathBuf> {
    let canonical = fs::canonicalize(path).map_err(|err| {
        Error::new(
            "compile",
            format!("{label} {} is unreadable: {err}", path.display()),
        )
    })?;
    if !canonical.starts_with(stage) {
        return Err(Error::new(
            "compile",
            format!("{label} {} escapes stageDir", path.display()),
        ));
    }
    if !canonical.is_file() {
        return Err(Error::new(
            "compile",
            format!("{label} {} is not a file", path.display()),
        ));
    }
    Ok(canonical)
}

/// Require the adapter to name exactly the three entrypoints of the native
/// invocation, all inside the stage.
fn verify_entrypoints(stage: &Path, reply: &Reply) -> Result<()> {
    reply.validate()?;
    if let Some(failure) = reply.failures.iter().find(|f| f.entry_id.is_none()) {
        // Adapter exceptions may contain private paths or arbitrary source text.
        let phase = match failure.phase.as_str() {
            "stage" | "patch" => failure.phase.as_str(),
            _ => "compile",
        };
        if std::env::var_os("PI_AOT_DEBUG").as_deref() == Some(std::ffi::OsStr::new("1")) {
            crate::cli::build::above(|| {
                eprintln!(
                    "pi-aot: debug: {phase} in {stage:?}: {:?}",
                    excerpt(failure.reason.as_bytes())
                )
            });
        }
        let reason = failure.reason.replace('\\', "/");
        let safe = match reason.strip_prefix("unsupported Pi layout: missing ") {
            Some(
                "quickjs.wasm dependency"
                | "photon_rs_bg.wasm dependency"
                | "dist/bun/cli.js"
                | "dist/extensions/codemode/worker.js"
                | "dist/utils/image-resize-worker.js"
                | "dist/utils/image-resize-core.js"
                | "dist/utils/exif-orientation.js"
                | "dist/utils/photon.js"
                | "dist/core/export-html/template.html"
                | "dist/core/export-html/template.css"
                | "dist/core/export-html/template.js"
                | "dist/core/export-html/vendor/marked.js"
                | "dist/core/export-html/vendor/marked.min.js"
                | "dist/core/export-html/vendor/marked-cjk-friendly.min.js"
                | "dist/core/export-html/vendor/highlight.min.js",
            ) => reason.as_str(),
            _ if reason == "stageDir must be empty" => {
                "unrecognized files in the staging directory; set PI_AOT_DEBUG=1 to locate it"
            }
            _ if reason.starts_with("pi-aot patch:") => "incompatible Pi extension loader",
            _ if reason.starts_with("pi-aot resource loader:") => "incompatible Pi resource loader",
            _ if reason.starts_with("EPERM:") || reason.starts_with("EACCES:") => {
                "permission denied while staging Pi"
            }
            _ if reason.starts_with("ENAMETOOLONG:") => {
                "staging path too long; try a shorter PI_AOT_HOME"
            }
            _ if reason.starts_with("ENOSPC:") => "not enough disk space to stage Pi",
            _ => "adapter failure; set PI_AOT_DEBUG=1 for details",
        };
        crate::cli::diagnostic(safe);
        return Err(Error::new(phase, safe));
    }
    let cli = reply
        .cli
        .as_ref()
        .ok_or_else(|| Error::new("compile", "prepare reply carries no CLI entrypoint"))?;
    if reply.workers.len() != WORKER_ENTRIES.len() {
        return Err(Error::new(
            "compile",
            format!(
                "prepare reply must carry {} worker entrypoints, found {}",
                WORKER_ENTRIES.len(),
                reply.workers.len()
            ),
        ));
    }

    let mut actual = BTreeSet::new();
    actual.insert(canonical_file(stage, cli, "CLI entrypoint")?);
    for (index, worker) in reply.workers.iter().enumerate() {
        actual.insert(canonical_file(
            stage,
            worker,
            &format!("worker entrypoint {index}"),
        )?);
    }

    let mut expected = BTreeSet::new();
    for relative in std::iter::once(CLI_ENTRY).chain(WORKER_ENTRIES.iter().copied()) {
        expected.insert(canonical_file(
            stage,
            &stage.join(relative),
            "expected entrypoint",
        )?);
    }

    if actual != expected {
        return Err(Error::new(
            "compile",
            "adapter entrypoints do not match the native invocation",
        ));
    }
    Ok(())
}

fn run(mut cmd: Command, stdin_bytes: Option<&[u8]>) -> Result<Output> {
    cmd.stdin(if stdin_bytes.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|err| Error::new("compile", format!("spawn subprocess: {err}")))?;
    if let Some(bytes) = stdin_bytes {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| Error::new("compile", "subprocess stdin unavailable"))?;
        stdin
            .write_all(bytes)
            .map_err(|err| Error::new("compile", format!("write subprocess stdin: {err}")))?;
    }
    child
        .wait_with_output()
        .map_err(|err| Error::new("compile", format!("wait for subprocess: {err}")))
}

fn child_failure(operation: &str, output: &Output) -> String {
    if std::env::var_os("PI_AOT_DEBUG").as_deref() == Some(std::ffi::OsStr::new("1")) {
        crate::cli::build::above(|| {
            eprintln!("pi-aot: debug: {operation}: {:?}", excerpt(&output.stderr))
        });
    }
    let reason = format!(
        "{operation} failed ({}); set PI_AOT_DEBUG=1 for details",
        output.status
    );
    crate::cli::diagnostic(&reason);
    reason
}

fn excerpt(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    let mut out: String = trimmed.chars().take(2000).collect();
    if trimmed.chars().count() > 2000 {
        out.push('…');
    }
    out
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;

    use crate::model::{Profile, Target, Upstream};
    use tempfile::tempdir;

    const REVISION: &str = "1.5.1-canary.1+bf1961009";

    const FAKE_BUN: &str = r#"#!/bin/sh
{
  printf 'INVOKE\n'
  printf 'A'
  for a in "$@"; do printf '\t%s' "$a"; done
  printf '\n'
  printf 'C\t%s\n' "$(pwd)"
  printf 'E\tNODE_OPTIONS\t%s\n' "${NODE_OPTIONS-unset}"
  printf 'E\tBUN_OPTIONS\t%s\n' "${BUN_OPTIONS-unset}"
  printf 'E\tNODE_PATH\t%s\n' "${NODE_PATH-unset}"
  printf 'E\tSystemRoot\t%s\n' "${SystemRoot-unset}"
  printf 'E\tCUSTOM_BUILD_VAR\t%s\n' "${CUSTOM_BUILD_VAR-unset}"
  printf 'E\tHOME\t%s\n' "${HOME-unset}"
} >> "$PI_AOT_TEST_LOG"

if [ "$1" = "--revision" ]; then
  printf '%s\n' "$PI_AOT_TEST_REVISION"
  exit 0
fi

if [ "$1" = "$PI_AOT_TEST_ADAPTER" ]; then
  cat > /dev/null
  printf '%s' "$PI_AOT_TEST_REPLY"
  exit 0
fi

out=
prev=
for a in "$@"; do
  if [ "$prev" = "--outfile" ]; then out="$a"; fi
  prev="$a"
done

if [ -n "$PI_AOT_TEST_FAIL" ]; then
  if [ -n "$out" ]; then mkdir -p "$(dirname "$out")"; printf 'partial' > "$out"; fi
  printf 'synthetic native build failure\n' >&2
  exit 77
fi

if [ -n "$out" ]; then
  mkdir -p "$(dirname "$out")"
  printf '#!/bin/sh\nexit 0\n' > "$out"
  chmod +x "$out"
fi
exit 0
"#;

    #[derive(Default)]
    struct Call {
        args: Vec<String>,
        cwd: String,
        env: BTreeMap<String, String>,
    }

    fn write(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn executable(path: &Path, body: &str) {
        write(path, body.as_bytes());
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn snapshot(root: &Path, compiler: crate::model::Compiler) -> Snapshot {
        Snapshot {
            profile: Profile {
                id: "profile".to_string(),
                agent_dir: root.join("agent dir"),
                upstream: Upstream {
                    install_root: root.join("install"),
                    executable: root.join("install/bin/pi"),
                    package_root: Some(root.join("install/pkg")),
                    version: "1.10.0".to_string(),
                },
                state_root: root.join("state"),
            },
            target: Target {
                os: "linux".to_string(),
                arch: "x64".to_string(),
                abi: "gnu".to_string(),
            },
            compiler,
            pi_digest: "pi".to_string(),
            adapter_version: "adapter-v1".to_string(),
            config_digest: "config".to_string(),
            entries: Vec::new(),
            watched_paths: Vec::new(),
            install_epoch: 1,
        }
    }

    fn request(stage: &Path, bun: &Path, op: Op) -> Request {
        Request {
            schema: 1,
            op,
            profile_id: "profile".to_string(),
            agent_dir: stage.join("agent"),
            package_root: stage.join("pkg"),
            stage_dir: stage.to_path_buf(),
            bundle_dir: stage.join("bundles"),
            bun_path: bun.to_path_buf(),
            entries: Vec::new(),
            bundle_keys: BTreeMap::new(),
            excluded: Vec::new(),
            force: false,
        }
    }

    fn reply(stage: &Path, prepare: bool) -> String {
        let cli = if prepare {
            format!("\"{}\"", stage.join("dist/bun/cli.js").display())
        } else {
            "null".to_string()
        };
        let workers = if prepare {
            format!(
                "[\"{}\",\"{}\"]",
                stage.join("src/utils/image-resize-worker.ts").display(),
                stage.join("src/extensions/codemode/worker.ts").display()
            )
        } else {
            "[]".to_string()
        };
        format!(
            "{{\"schema\":1,\"entries\":[],\"watchPaths\":[],\"cli\":{cli},\"workers\":{workers},\"assets\":[],\"failures\":[]}}"
        )
    }

    #[test]
    fn global_failure_precedes_missing_cli_without_disclosing_adapter_text() {
        let stage = tempdir().unwrap();
        let missing = "unsupported Pi layout: missing dist/core/export-html/vendor/marked.js";
        for (phase, reason, expected_phase, expected_reason) in [
            ("stage", missing, "stage", missing),
            (
                "stage",
                "unsupported Pi layout: missing quickjs.wasm dependency",
                "stage",
                "unsupported Pi layout: missing quickjs.wasm dependency",
            ),
            (
                "stage",
                "EPERM: operation not permitted, symlink '/private/path'",
                "stage",
                "permission denied while staging Pi",
            ),
            (
                "stage",
                "unsupported Pi layout: missing dist/core/export-html/vendor/marked.min.js",
                "stage",
                "unsupported Pi layout: missing dist/core/export-html/vendor/marked.min.js",
            ),
            (
                "patch",
                "/private/token\nsecret",
                "patch",
                "adapter failure; set PI_AOT_DEBUG=1 for details",
            ),
            (
                "secret",
                "secret",
                "compile",
                "adapter failure; set PI_AOT_DEBUG=1 for details",
            ),
        ] {
            let mut value: serde_json::Value =
                serde_json::from_str(&reply(stage.path(), false)).unwrap();
            value["failures"] =
                serde_json::json!([{ "entryId": null, "phase": phase, "reason": reason }]);
            let reply = decode_reply(&serde_json::to_vec(&value).unwrap()).unwrap();
            let err = verify_entrypoints(stage.path(), &reply).unwrap_err();
            assert_eq!(err, Error::new(expected_phase, expected_reason));
        }
    }

    fn calls(log: &Path) -> Vec<Call> {
        let text = fs::read_to_string(log).unwrap();
        let mut out = Vec::new();
        let mut current: Option<Call> = None;
        for line in text.lines() {
            if line == "INVOKE" {
                if let Some(call) = current.take() {
                    out.push(call);
                }
                current = Some(Call::default());
                continue;
            }
            let mut parts = line.split('\t');
            let Some(kind) = parts.next() else { continue };
            let Some(call) = current.as_mut() else {
                continue;
            };
            match kind {
                "A" => call.args = parts.map(str::to_string).collect(),
                "C" => call.cwd = parts.next().unwrap_or_default().to_string(),
                "E" => {
                    let name = parts.next().unwrap_or_default().to_string();
                    let value = parts.next().unwrap_or_default().to_string();
                    call.env.insert(name, value);
                }
                _ => {}
            }
        }
        if let Some(call) = current {
            out.push(call);
        }
        out
    }

    fn env(name: &str, value: &str) {
        std::env::set_var(name, value);
    }

    #[test]
    fn flags() {
        if std::env::var_os("PI_AOT_FLAGS_CHILD").is_none() {
            assert!(Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "compile::tests::flags"])
                .env("PI_AOT_FLAGS_CHILD", "1")
                .status()
                .unwrap()
                .success());
            return;
        }
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let stage = root.join("stage dir");
        for relative in std::iter::once(CLI_ENTRY).chain(WORKER_ENTRIES.iter().copied()) {
            write(&stage.join(relative), b"export {};\n");
        }
        fs::create_dir_all(stage.join("out")).unwrap();

        let bun = root.join("bun");
        executable(&bun, FAKE_BUN);
        let adapter = root.join("adapter/main.js");
        write(&adapter, b"export {};\n");
        let log = root.join("bun.log");

        let compiler = crate::model::Compiler {
            path: bun.clone(),
            revision: REVISION.to_string(),
            digest: format!("{:x}", Sha256::digest(FAKE_BUN.as_bytes())),
        };
        let snapshot = snapshot(root, compiler);
        let keys = Keys {
            bundle_keys: BTreeMap::new(),
            exclusions: BTreeMap::new(),
            native: "native".to_string(),
            probe: "probe".to_string(),
        };
        let inputs = Inputs {
            adapter: &adapter,
            snapshot: &snapshot,
            keys: &keys,
        };
        let request = request(&stage, &bun, Op::Prepare);

        env("PI_AOT_TEST_LOG", log.to_str().unwrap());
        env("PI_AOT_TEST_ADAPTER", adapter.to_str().unwrap());
        env("PI_AOT_TEST_REVISION", REVISION);
        env("NODE_OPTIONS", "--require /synthetic/preload.js");
        env("BUN_OPTIONS", "--preload /synthetic/preload.ts");
        env("NODE_PATH", "/synthetic/node_path");
        env("SystemRoot", r"C:\Windows");
        env("CUSTOM_BUILD_VAR", "inherited");
        env("HOME", root.to_str().unwrap());

        env("PI_AOT_TEST_REPLY", &reply(&stage, false));
        let inspect_request = Request {
            op: Op::Inspect,
            ..request.clone()
        };
        inputs.inspect(&inspect_request).unwrap();

        env("PI_AOT_TEST_REPLY", &reply(&stage, true));
        let prepared = inputs.prepare(&request).unwrap();
        assert_eq!(
            prepared.cli.as_deref(),
            Some(stage.join("dist/bun/cli.js").as_path())
        );

        let before = calls(&log);
        let adapter_calls: Vec<&Call> = before
            .iter()
            .filter(|call| call.args.first().map(String::as_str) == adapter.to_str())
            .collect();
        assert_eq!(adapter_calls.len(), 2, "inspect and prepare each run once");
        for call in &adapter_calls {
            assert_ne!(
                Path::new(&call.cwd),
                stage,
                "adapter must run from a neutral cwd"
            );
        }
        assert!(
            before
                .iter()
                .all(|call| call.args.first().map(String::as_str) != Some("build")),
            "inspect or prepare started a native build"
        );
        assert!(before.iter().any(|call| call.args == ["--revision"]));

        let candidate = inputs.compile(&request, &prepared).unwrap();
        assert_eq!(candidate.stage, stage.join("out"));
        assert_eq!(candidate.executable, stage.join(outfile()));
        assert!(candidate.executable.is_file());
        assert_eq!(candidate.profile, snapshot.profile);
        assert_eq!(candidate.snapshot, snapshot);
        assert_eq!(candidate.keys, keys);
        assert!(!candidate.validation.trusted_smoke);
        assert!(candidate.validation.permit.is_none());
        assert!(candidate.validation.verdict.is_none());

        let after = calls(&log);
        let builds: Vec<&Call> = after
            .iter()
            .filter(|call| call.args.first().map(String::as_str) == Some("build"))
            .collect();
        assert_eq!(builds.len(), 1, "exactly one native invocation");
        let build = builds[0];
        // Literal contract, not the constant under test, so a dropped flag fails.
        let mut expected = vec!["build".to_string()];
        expected.extend(
            [
                "--compile",
                "--aot",
                "--no-compile-function-source",
                "--aot-allow-code-from-disk",
                "--no-compile-autoload-bunfig",
                "--no-compile-autoload-dotenv",
                "--compile-autoload-package-json",
                "./dist/bun/cli.js",
                "./src/utils/image-resize-worker.ts",
                "./src/extensions/codemode/worker.ts",
                "--outfile",
            ]
            .map(str::to_string),
        );
        expected.push(outfile().to_string());
        assert_eq!(build.args, expected);
        assert_eq!(build.cwd, stage.to_string_lossy());
        for call in &after {
            for (name, value) in &call.env {
                assert_eq!(value, &std::env::var(name).unwrap(), "lost {name}");
            }
            assert_eq!(call.env.len(), 6);
        }

        fs::remove_file(&candidate.executable).unwrap();
        env("PI_AOT_TEST_FAIL", "1");
        let err = inputs.compile(&request, &prepared).unwrap_err();
        assert_eq!(err.phase, "compile");
        assert!(!err.cause.contains("synthetic native build failure"));
        assert!(err
            .to_string()
            .contains("native build failed (exit status: 77)"));
        assert!(
            !stage.join(outfile()).exists(),
            "nonzero exit published an output"
        );
        let builds = calls(&log)
            .iter()
            .filter(|call| call.args.first().map(String::as_str) == Some("build"))
            .count();
        assert_eq!(builds, 2);
        let count = calls(&log).len();
        executable(&bun, &format!("{FAKE_BUN}\n# tampered\n"));
        assert!(inputs.inspect(&inspect_request).is_err());
        assert_eq!(calls(&log).len(), count, "tampered compiler was executed");
    }
}
