use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::model::{Candidate, Error, Permit, PermitScope, Result, Verdict};
use crate::observe;

const PHASE: &str = "probe";
const MAX_OUTPUT: usize = 4 * 1024 * 1024;
const MAX_LINE: usize = 1024 * 1024;
const MAX_RPC_LINES: usize = 2048;
const RPC_COMMANDS_ID: &str = "pi-aot-commands";
const RPC_STATE_ID: &str = "pi-aot-state";
const SMOKE_FIXTURE: &str = r#"import { dirname, join } from "node:path";
import { readFileSync } from "node:fs";
import { Worker } from "node:worker_threads";

async function runJob(path, workerData, request) {
  const worker = new Worker(path, { workerData });
  let timer;
  try {
    return await new Promise((resolve, reject) => {
      timer = setTimeout(() => reject(new Error("worker timeout")), 10000);
      worker.once("error", reject);
      worker.once("exit", () => reject(new Error("worker exited before reply")));
      worker.once("message", resolve);
      if (request) worker.postMessage(request);
    });
  } finally {
    clearTimeout(timer);
    await worker.terminate();
  }
}

async function workerJobs(imagePath, codePath, quickjs) {
  const png = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAC0lEQVR4nGNgQAYAAA4AAamRc7EAAAAASUVORK5CYII=";
  const image = await runJob(imagePath, undefined, {
    inputBytes: new Uint8Array(Buffer.from(png, "base64")), mimeType: "image/png",
    options: { maxWidth: 1, maxHeight: 1 },
  });
  const r = image.result;
  if (image.type !== "pi:image-resize-response" || image.error || !r?.wasResized ||
      r.originalWidth !== 2 || r.originalHeight !== 2 || r.width !== 1 || r.height !== 1 ||
      r.mimeType !== "image/png" || !r.data || r.data === png) throw new Error("resize failed");
  const bytes = Buffer.from(r.data, "base64");
  if (bytes.readUInt32BE(16) !== 1 || bytes.readUInt32BE(20) !== 1) throw new Error("wrong PNG size");
  const code = await runJob(codePath, {
    code: "return 6 * 7;", tools: [], globals: [], store: {}, pendingNamespaces: [],
    interrupt: new SharedArrayBuffer(4), wasm: await WebAssembly.compile(readFileSync(quickjs)),
  });
  if (code.type !== "done" || code.ok !== true || code.value !== "42") throw new Error("codemode failed");
  return { imageResize: { ok: true, output: r.data }, codemode: { ok: true, value: code.value } };
}
export default async function (pi) {
  const root = dirname(process.execPath);
  const wasm = readFileSync(join(root, "photon_rs_bg.wasm"));
  if (!WebAssembly.validate(wasm)) throw new Error("invalid photon worker asset");
  await workerJobs("./src/utils/image-resize-worker.ts", "./src/extensions/codemode/worker.ts",
    join(root, "quickjs.wasm"));
  pi.registerFlag("aot-smoke", { type: "boolean", description: "AOT smoke" });
}
"#;

#[cfg(test)]
const PROCESS_TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(not(test))]
const PROCESS_TIMEOUT: Duration = Duration::from_secs(30);

#[cfg(test)]
const RPC_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(not(test))]
const RPC_TIMEOUT: Duration = Duration::from_secs(45);

struct Neutral {
    home: PathBuf,
    work: PathBuf,
    agent: PathBuf,
    tmp: PathBuf,
}

fn probe_err(cause: impl Into<String>) -> Error {
    Error::new(PHASE, cause)
}

fn make_neutral(root: &Path) -> Result<Neutral> {
    let home = root.join("home");
    let work = root.join("work");
    let agent = root.join("agent");
    let tmp = root.join("tmp");
    for dir in [&home, &work, &agent, &tmp] {
        fs::create_dir_all(dir)
            .map_err(|err| probe_err(format!("create disposable probe directory: {err}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                .map_err(|err| probe_err(format!("set disposable probe permissions: {err}")))?;
        }
    }
    Ok(Neutral {
        home,
        work,
        agent,
        tmp,
    })
}

fn configure_environment(cmd: &mut Command, neutral: &Neutral) {
    cmd.env_clear();
    cmd.env("HOME", &neutral.home)
        .env("TMPDIR", &neutral.tmp)
        .env("TMP", &neutral.tmp)
        .env("TEMP", &neutral.tmp)
        .env("XDG_CONFIG_HOME", neutral.home.join(".config"))
        .env("XDG_DATA_HOME", neutral.home.join(".local/share"))
        .env("XDG_STATE_HOME", neutral.home.join(".local/state"))
        .env("XDG_CACHE_HOME", neutral.home.join(".cache"))
        .env("LANG", "C")
        .env("LC_ALL", "C")
        .env("NO_COLOR", "1")
        .env("PI_CODING_AGENT_DIR", &neutral.agent)
        .env("PI_SKIP_VERSION_CHECK", "1");
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    #[cfg(windows)]
    {
        cmd.env("USERPROFILE", &neutral.home);
        for key in ["SYSTEMROOT", "WINDIR", "PATHEXT"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
    }
}

fn command(
    exe: &Path,
    args: &[OsString],
    neutral: &Neutral,
    stdin: Stdio,
    stdout: Stdio,
    stderr: Stdio,
) -> Command {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .current_dir(&neutral.work)
        .stdin(stdin)
        .stdout(stdout)
        .stderr(stderr);
    configure_environment(&mut cmd, neutral);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd
}

#[cfg(unix)]
fn kill_tree(child: &mut Child) {
    let pid = child.id() as libc::pid_t;
    if pid > 0 {
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
}

#[cfg(not(unix))]
fn kill_tree(child: &mut Child) {
    let _ = child.kill();
}

fn read_limited<R: Read>(mut reader: R, limit: usize) -> io::Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        if output.len().saturating_add(count) > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "process output exceeds limit",
            ));
        }
        output.extend_from_slice(&buffer[..count]);
    }
    Ok(output)
}

fn read_line_limited<R: BufRead>(reader: &mut R, output: &mut Vec<u8>) -> io::Result<usize> {
    let mut total = 0;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(total);
        }
        if let Some(pos) = available.iter().position(|&byte| byte == b'\n') {
            let take = pos + 1;
            if output.len().saturating_add(take) > MAX_LINE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "RPC line exceeds limit",
                ));
            }
            output.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(total + take);
        }
        let take = available.len();
        if output.len().saturating_add(take) > MAX_LINE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "RPC line exceeds limit",
            ));
        }
        output.extend_from_slice(available);
        reader.consume(take);
        total += take;
    }
}

struct Captured {
    success: bool,
    timed_out: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    code: Option<i32>,
}

fn run_capture(
    exe: &Path,
    args: &[OsString],
    neutral: &Neutral,
    timeout: Duration,
) -> Result<Captured> {
    let mut child = command(
        exe,
        args,
        neutral,
        Stdio::null(),
        Stdio::piped(),
        Stdio::piped(),
    )
    .spawn()
    .map_err(|err| probe_err(format!("start probe process: {err}")))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| probe_err("probe stdout unavailable"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| probe_err("probe stderr unavailable"))?;
    let (out_tx, out_rx) = mpsc::channel();
    let out_thread = thread::spawn(move || {
        let _ = out_tx.send(read_limited(stdout, MAX_OUTPUT));
    });
    let (err_tx, err_rx) = mpsc::channel();
    let err_thread = thread::spawn(move || {
        let _ = err_tx.send(read_limited(stderr, MAX_OUTPUT));
    });

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    break None;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                kill_tree(&mut child);
                let _ = child.wait();
                let _ = out_thread.join();
                let _ = err_thread.join();
                return Err(probe_err(format!("wait for probe process: {err}")));
            }
        }
    };
    if timed_out {
        kill_tree(&mut child);
        let _ = child.wait();
    }

    let collect =
        |rx: &mpsc::Receiver<io::Result<Vec<u8>>>, left: Duration| match rx.recv_timeout(left) {
            Ok(Ok(bytes)) => (bytes, false, None),
            Ok(Err(err)) => (Vec::new(), false, Some(err)),
            Err(mpsc::RecvTimeoutError::Timeout) => (Vec::new(), true, None),
            Err(mpsc::RecvTimeoutError::Disconnected) => (Vec::new(), false, None),
        };
    let left = if timed_out {
        Duration::from_secs(1)
    } else {
        deadline.saturating_duration_since(Instant::now())
    };
    let (stdout_bytes, out_timed, out_err) = collect(&out_rx, left);
    let left = if timed_out || out_timed {
        Duration::from_secs(1)
    } else {
        deadline.saturating_duration_since(Instant::now())
    };
    let (stderr_bytes, err_timed, err_err) = collect(&err_rx, left);
    if out_timed || err_timed {
        timed_out = true;
        kill_tree(&mut child);
        let _ = child.wait();
    }
    let _ = out_thread.join();
    let _ = err_thread.join();
    if let Some(err) = out_err.or(err_err) {
        return Err(probe_err(format!("read probe output: {err}")));
    }
    Ok(Captured {
        success: !timed_out && status.is_some_and(|status| status.success()),
        timed_out,
        stdout: stdout_bytes,
        stderr: stderr_bytes,
        code: status.and_then(|status| status.code()),
    })
}

const REGISTRATION_FIXTURE: &str = r#"import { writeFileSync } from "node:fs";
export default function (pi) {
  pi.on("session_start", () => {
    const tools = pi.getAllTools().map(tool => tool.name);
    writeFileSync(process.env.PI_AOT_REGISTRATION_FILE, JSON.stringify({ tools }), { flag: "wx" });
  });
}
"#;

#[derive(serde::Deserialize)]
struct ToolReport {
    tools: Vec<String>,
}

struct Registration {
    defaults: Value,
    tools: Vec<String>,
    commands: Vec<Value>,
}

fn parse_registration(
    label: &str,
    commands_response: Value,
    state_response: Value,
    report: &[u8],
) -> std::result::Result<Registration, String> {
    let mut defaults = state_response
        .get("data")
        .cloned()
        .filter(Value::is_object)
        .ok_or_else(|| format!("{label} get_state response is incomplete"))?;
    let commands_data = commands_response
        .get("data")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{label} get_commands response is incomplete"))?;
    let commands = commands_data
        .get("commands")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| format!("{label} registration is incomplete: commands missing"))?;
    let ToolReport { tools } = serde_json::from_slice(report)
        .map_err(|_| format!("{label} malformed tool registration"))?;
    if tools.is_empty()
        || tools.iter().any(|name| name.trim().is_empty())
        || commands.iter().any(|command| {
            !matches!(command["name"].as_str(), Some(name) if !name.trim().is_empty())
                || !command["source"].is_string()
        })
        || !defaults["thinkingLevel"].is_string()
        || !defaults["steeringMode"].is_string()
        || !defaults["followUpMode"].is_string()
        || !defaults["autoCompactionEnabled"].is_boolean()
    {
        return Err(format!(
            "{label} incomplete registration or session defaults"
        ));
    }
    if let Some(object) = defaults.as_object_mut() {
        for key in [
            "sessionFile",
            "sessionId",
            "sessionName",
            "messageCount",
            "pendingMessageCount",
            "isStreaming",
            "isCompacting",
        ] {
            object.remove(key);
        }
    }
    Ok(Registration {
        defaults,
        tools,
        commands,
    })
}

fn capture_registration(
    label: &str,
    exe: &Path,
    approved: &[PathBuf],
    neutral: &Neutral,
) -> std::result::Result<Registration, String> {
    // Only the observer is explicit. Approved extensions must exercise global dispatch.
    let observer = neutral.work.join("registration.ts");
    let report = neutral.work.join("registration.json");
    fs::write(&observer, REGISTRATION_FIXTURE).map_err(|e| e.to_string())?;
    // Pi requires a selectable model even for prompt-free RPC startup.
    fs::write(
        neutral.agent.join("models.json"),
        include_bytes!("../benchmark/fixtures/tree/agent/models.json"),
    )
    .map_err(|e| e.to_string())?;
    let settings = serde_json::to_vec(&serde_json::json!({"extensions": approved}))
        .map_err(|e| e.to_string())?;
    fs::write(neutral.agent.join("settings.json"), settings).map_err(|e| e.to_string())?;
    let args: Vec<OsString> = vec![
        "--mode".into(),
        "rpc".into(),
        "--agent-dir".into(),
        neutral.agent.clone().into_os_string(),
        "--no-context-files".into(),
        "--no-skills".into(),
        "--offline".into(),
        "--model".into(),
        "local/deterministic".into(),
        "-e".into(),
        observer.into_os_string(),
    ];
    let mut cmd = command(
        exe,
        &args,
        neutral,
        Stdio::piped(),
        Stdio::piped(),
        Stdio::piped(),
    );
    // Cached candidates already live under generations; never re-enter the locked manager.
    if label == "candidate" {
        cmd.env(
            "PI_AOT_RECONCILED_EXECUTABLE",
            exe.canonicalize().map_err(|e| e.to_string())?,
        );
    }
    let mut child = cmd
        .env("PI_AOT_REGISTRATION_FILE", &report)
        .spawn()
        .map_err(|err| format!("{label} probe failed to start: {err}"))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| format!("{label} stdin unavailable"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("{label} stdout unavailable"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| format!("{label} stderr unavailable"))?;

    let (line_tx, line_rx) = mpsc::channel::<std::result::Result<String, String>>();
    let stdout_thread = thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut buffer = Vec::new();
        let mut lines = 0usize;
        loop {
            buffer.clear();
            match read_line_limited(&mut reader, &mut buffer) {
                Ok(0) => break,
                Ok(_) => {
                    lines += 1;
                    if lines > MAX_RPC_LINES {
                        let _ = line_tx.send(Err("too many RPC stdout lines".into()));
                        break;
                    }
                    let text = String::from_utf8_lossy(&buffer).trim().to_string();
                    if !text.is_empty() && line_tx.send(Ok(text)).is_err() {
                        break;
                    }
                }
                Err(err) => {
                    let _ = line_tx.send(Err(format!("read RPC stdout: {err}")));
                    break;
                }
            }
        }
    });
    let (err_tx, err_rx) = mpsc::channel();
    let stderr_thread = thread::spawn(move || {
        let _ = err_tx.send(read_limited(stderr, MAX_OUTPUT));
    });

    let payload = format!(
        "{{\"id\":\"{RPC_COMMANDS_ID}\",\"type\":\"get_commands\"}}\n{{\"id\":\"{RPC_STATE_ID}\",\"type\":\"get_state\"}}\n"
    );
    let _ = stdin.write_all(payload.as_bytes());
    let _ = stdin.flush();

    let deadline = Instant::now() + RPC_TIMEOUT;
    let mut commands_response: Option<Value> = None;
    let mut state_response: Option<Value> = None;
    let mut failure: Option<String> = None;
    while commands_response.is_none() || state_response.is_none() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            failure = Some(format!("{label} RPC timed out completing registration"));
            break;
        }
        match line_rx.recv_timeout(remaining.min(Duration::from_millis(100))) {
            Ok(Ok(line)) => {
                let value: Value = match serde_json::from_str(&line) {
                    Ok(value) => value,
                    Err(_) => {
                        failure = Some(format!("{label} RPC wrote malformed stdout"));
                        break;
                    }
                };
                if value["type"] == "extension_error" {
                    failure = Some(format!("{label} extension error during registration"));
                    break;
                }
                if value.get("type").and_then(Value::as_str) != Some("response") {
                    continue;
                }
                let Some(command) = value.get("command").and_then(Value::as_str) else {
                    continue;
                };
                if command != "get_commands" && command != "get_state" {
                    continue;
                }
                let expected = if command == "get_commands" {
                    RPC_COMMANDS_ID
                } else {
                    RPC_STATE_ID
                };
                if value["id"] != expected {
                    continue;
                }
                if value.get("success").and_then(Value::as_bool) != Some(true) {
                    let reason = value
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("unsuccessful RPC response");
                    failure = Some(format!("{label} {command} failed: {reason}"));
                    break;
                }
                if command == "get_commands" {
                    commands_response = Some(value);
                } else {
                    state_response = Some(value);
                }
            }
            Ok(Err(reason)) => {
                failure = Some(format!("{label} RPC protocol error: {reason}"));
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                failure = Some(format!(
                    "{label} RPC stream closed before complete registration"
                ));
                break;
            }
        }
    }
    drop(stdin);
    kill_tree(&mut child);
    let _ = child.wait();
    let _ = stdout_thread.join();
    let _ = stderr_thread.join();
    let stderr = err_rx
        .recv()
        .ok()
        .and_then(|result| result.ok())
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(|| format!("{label} incomplete startup diagnostics"))?;
    // Pi reports loader errors before entering RPC, not in get_state.
    if stderr.contains("Failed to load extension")
        || stderr.lines().any(|line| line.starts_with("Error:"))
    {
        return Err(format!("{label} startup diagnostics reported an error"));
    }

    if let Some(reason) = failure {
        return Err(reason);
    }
    let commands_response =
        commands_response.ok_or_else(|| format!("{label} get_commands response missing"))?;
    let state_response =
        state_response.ok_or_else(|| format!("{label} get_state response missing"))?;
    if !report.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
        return Err(format!("{label} missing tool registration"));
    }
    let bytes = fs::File::open(report)
        .and_then(|file| read_limited(file, MAX_OUTPUT))
        .map_err(|_| format!("{label} tool registration unavailable"))?;
    parse_registration(label, commands_response, state_response, &bytes)
}

fn expected_permit(c: &Candidate) -> Permit {
    let mut scope: Vec<String> = c.keys.bundle_keys.keys().cloned().collect();
    scope.sort();
    Permit {
        profile: c.profile.id.clone(),
        graph_digest: c.keys.probe.clone(),
        probe_key: c.keys.probe.clone(),
        scope: PermitScope::Approved(scope),
    }
}

fn check_permit(c: &Candidate, permit: &Permit) -> Result<()> {
    if c.profile != c.snapshot.profile {
        return Err(probe_err(
            "candidate profile does not match the recorded snapshot profile",
        ));
    }
    if c.keys.probe.is_empty() {
        return Err(probe_err("candidate probe key is empty"));
    }
    if permit != &expected_permit(c) {
        return Err(probe_err(
            "permit does not match profile, probe key, graph digest, or approved scope",
        ));
    }
    Ok(())
}

/// The path as a user writes it in settings. Pi finds no extension behind Windows' extended prefix,
/// and two probes without extensions would match.
fn as_configured(path: &Path) -> PathBuf {
    path.to_str()
        .and_then(|p| p.strip_prefix(r"\\?\"))
        .filter(|p| p.as_bytes().get(1) == Some(&b':'))
        .map_or_else(|| path.into(), PathBuf::from)
}

#[test]
fn extended_paths_are_probed_as_configured() {
    for (given, want) in [
        (r"\\?\C:\a\index.ts", r"C:\a\index.ts"),
        (r"\\?\UNC\host\a.ts", r"\\?\UNC\host\a.ts"),
        ("/a/index.ts", "/a/index.ts"),
    ] {
        assert_eq!(as_configured(Path::new(given)), Path::new(want));
    }
}

fn approved_sources(c: &Candidate, permit: &Permit) -> Result<Vec<PathBuf>> {
    let ids = match &permit.scope {
        PermitScope::Approved(ids) => ids,
        PermitScope::Fixture => {
            return Err(probe_err(
                "authorized probe requires an approved entry scope",
            ));
        }
    };
    let mut sources = Vec::with_capacity(ids.len());
    for id in ids {
        let entry = c
            .snapshot
            .entries
            .iter()
            .find(|entry| &entry.id == id)
            .ok_or_else(|| probe_err(format!("approved entry is missing from snapshot: {id}")))?;
        if !entry.enabled {
            return Err(probe_err(format!("approved entry is disabled: {id}")));
        }
        if !entry.source.is_absolute() {
            return Err(probe_err(format!(
                "approved entry source must be absolute: {id}"
            )));
        }
        sources.push(as_configured(&entry.source));
    }
    Ok(sources)
}

fn registration_mismatch(official: &Registration, candidate: &Registration) -> Option<String> {
    let mut fields = Vec::new();
    if official.defaults != candidate.defaults {
        fields.push("defaults");
    }
    if official.tools != candidate.tools {
        fields.push("tools");
    }
    if official.commands != candidate.commands {
        fields.push("commands");
    }
    if fields.is_empty() {
        None
    } else {
        Some(fields.join(", "))
    }
}

/// Trusted smoke validation: only executable version and a generated trusted fixture.
pub fn trusted_smoke(c: &Candidate) -> Result<()> {
    if c.profile != c.snapshot.profile {
        return Err(probe_err(
            "candidate profile does not match the recorded snapshot profile",
        ));
    }
    let expected_version = c.snapshot.profile.upstream.version.as_str();
    if expected_version.is_empty() {
        return Err(probe_err("candidate upstream version is empty"));
    }
    let tmp = tempfile::tempdir()
        .map_err(|err| probe_err(format!("create disposable smoke root: {err}")))?;
    let neutral = make_neutral(&tmp.path().join("smoke"))?;

    let version = run_capture(
        &c.executable,
        &[OsString::from("--version")],
        &neutral,
        PROCESS_TIMEOUT,
    )?;
    if version.timed_out {
        return Err(probe_err("trusted smoke version check timed out"));
    }
    if !version.success {
        return Err(probe_err(format!(
            "trusted smoke version check failed with status {:?}",
            version.code
        )));
    }
    let reported = String::from_utf8_lossy(&version.stdout).trim().to_string();
    if reported != expected_version {
        return Err(probe_err(format!(
            "trusted smoke version mismatch: expected {expected_version}, got {reported:?}"
        )));
    }

    let fixture = tmp.path().join("trusted-fixture.ts");
    fs::write(&fixture, SMOKE_FIXTURE)
        .map_err(|err| probe_err(format!("write trusted smoke fixture: {err}")))?;
    let help_args = vec![
        OsString::from("--agent-dir"),
        neutral.agent.clone().into_os_string(),
        OsString::from("--no-context-files"),
        OsString::from("--no-skills"),
        OsString::from("--no-extensions"),
        OsString::from("-e"),
        fixture.into_os_string(),
        OsString::from("--help"),
    ];
    let help = run_capture(&c.executable, &help_args, &neutral, PROCESS_TIMEOUT)?;
    if help.timed_out {
        return Err(probe_err("trusted smoke fixture check timed out"));
    }
    if !help.success {
        return Err(probe_err(format!(
            "trusted smoke fixture check failed with status {:?}",
            help.code
        )));
    }
    let help_text = String::from_utf8_lossy(&help.stdout);
    if !help_text.contains("--aot-smoke") {
        return Err(probe_err("trusted smoke fixture did not register its flag"));
    }
    let _ = help.stderr;
    Ok(())
}

/// Authorized probe: compare official and candidate registration and get_state.
pub fn validate(c: &Candidate, permit: &Permit) -> Result<Verdict> {
    check_permit(c, permit)?;
    let sources = approved_sources(c, permit)?;
    let check = observe::check(&c.profile, &c.snapshot)
        .map_err(|err| probe_err(format!("snapshot recheck failed: {err}")))?;
    if check.rediscover || !check.changes.is_empty() {
        return Err(probe_err("snapshot changed before authorized probe"));
    }

    let tmp = tempfile::tempdir()
        .map_err(|err| probe_err(format!("create disposable probe root: {err}")))?;
    let official_neutral = make_neutral(&tmp.path().join("official"))?;
    let candidate_neutral = make_neutral(&tmp.path().join("candidate"))?;

    crate::consent::recheck(&c.profile, &c.keys, permit)?;
    let official = match capture_registration(
        "official",
        &c.profile.upstream.executable,
        &sources,
        &official_neutral,
    ) {
        Ok(registration) => registration,
        Err(reason) => return Ok(Verdict::Unverified(reason)),
    };
    let check = observe::check(&c.profile, &c.snapshot)?;
    if check.rediscover || !check.changes.is_empty() {
        return Err(probe_err("snapshot changed during official probe"));
    }
    crate::consent::recheck(&c.profile, &c.keys, permit)?;
    let candidate =
        match capture_registration("candidate", &c.executable, &sources, &candidate_neutral) {
            Ok(registration) => registration,
            Err(reason) => return Ok(Verdict::Unverified(reason)),
        };
    if let Some(fields) = registration_mismatch(&official, &candidate) {
        return Ok(Verdict::Unverified(format!(
            "registration mismatch: {fields}"
        )));
    }
    Ok(Verdict::Verified)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::keys::keys;
    use crate::model::{
        Compiler, Entry, PermitScope, Profile, Snapshot, Upstream, ValidationRecord,
    };
    use crate::observe;
    use serde_json::Value;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    const SCRIPT: &str = r#"#!/usr/bin/env python3
import json, os, sys, time
MODE = '__MODE__'
MARKER = '__MARKER__'
args = sys.argv[1:]
def log(event):
    with open(MARKER + '.jsonl', 'a', encoding='utf-8') as f:
        f.write(json.dumps(event) + '\n')
env = {k: os.environ[k] for k in sorted(os.environ)}
sentinel_dirs = [os.getcwd(), os.environ.get('HOME', ''), os.environ.get('PI_CODING_AGENT_DIR', '')]
found = []
for d in sentinel_dirs:
    if d and os.path.exists(os.path.join(d, 'project-sentinel')):
        found.append(d)
def listing(d):
    try:
        return sorted(os.listdir(d))
    except OSError:
        return []
secret_present = 'PI_AOT_TEST_SECRET' in os.environ
if secret_present or found:
    with open(MARKER + '.leak', 'w', encoding='utf-8') as f:
        f.write('secret' if secret_present else 'sentinel')
log({
    'args': args,
    'models': json.load(open(os.path.join(os.environ['PI_CODING_AGENT_DIR'], 'models.json'))) if os.path.isfile(os.path.join(os.environ['PI_CODING_AGENT_DIR'], 'models.json')) else None,
    'settings': json.load(open(os.path.join(os.environ['PI_CODING_AGENT_DIR'], 'settings.json'))) if os.path.isfile(os.path.join(os.environ['PI_CODING_AGENT_DIR'], 'settings.json')) else None,
    'cwd': os.getcwd(),
    'home': os.environ.get('HOME'),
    'agent': os.environ.get('PI_CODING_AGENT_DIR'),
    'env': sorted(os.environ.keys()),
    'secret': os.environ.get('PI_AOT_TEST_SECRET'),
    'sentinel': found,
    'entries': {d: listing(d) for d in sentinel_dirs if d},
})
if args == ['--version']:
    if MODE == 'smoke-hang-version':
        time.sleep(5)
    print('9.9.9' if MODE == 'bad-version' else '1.10.0')
    sys.exit(0)
if '--help' in args:
    if MODE == 'smoke-hang':
        time.sleep(5)
    if MODE == 'smoke-fail':
        sys.exit(1)
    if MODE == 'smoke-bad':
        print('usage only')
        sys.exit(0)
    fixture = open(args[args.index('-e')+1]).read()
    assert 'image-resize-worker.ts' in fixture and 'codemode/worker.ts' in fixture and 'photon_rs_bg.wasm' in fixture
    print('  --aot-smoke  AOT smoke')
    sys.exit(0)
if '--mode' in args and 'rpc' in args:
    if MODE == 'rpc-hang':
        time.sleep(5)
    if MODE == 'mismatch-errors':
        print('Error: Failed to load extension "entry.ts": broken', file=sys.stderr, flush=True)
    if MODE == 'event-error':
        print(json.dumps({'type': 'extension_error'}), flush=True)
    if '-e' in args and MODE != 'missing-tools':
        tools = ['other_tool' if MODE == 'mismatch-tools' else 'demo_tool']
        with open(os.environ['PI_AOT_REGISTRATION_FILE'], 'x') as out:
            json.dump({'tools': [None] if MODE == 'bad-tools' else tools}, out)
    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except Exception:
            continue
        t = req.get('type')
        rid = req.get('id')
        if t == 'get_commands':
            if MODE == 'missing-commands':
                sys.exit(0)
            if MODE == 'commands-fail':
                print(json.dumps({'id': rid, 'type': 'response', 'command': 'get_commands', 'success': False, 'error': 'registration failed'}), flush=True)
                continue
            commands = [{'name': 'demo', 'description': 'Demo', 'source': 'extension'}]
            if MODE == 'mismatch-commands':
                commands = [{'name': 'other', 'description': 'Demo', 'source': 'extension'}]
            data = {'commands': commands}
            print(json.dumps({'id': rid, 'type': 'response', 'command': 'get_commands', 'success': True, 'data': data}, sort_keys=True), flush=True)
        elif t == 'get_state':
            if MODE == 'missing-state':
                sys.exit(0)
            if MODE == 'state-fail':
                print(json.dumps({'id': rid, 'type': 'response', 'command': 'get_state', 'success': False, 'error': 'state unavailable'}), flush=True)
                continue
            state = {
                'model': {'provider': 'fixture', 'id': 'local'},
                'thinkingLevel': 'medium',
                'isStreaming': False,
                'isCompacting': False,
                'steeringMode': 'all',
                'followUpMode': 'one-at-a-time',
                'sessionFile': MARKER + '.session',
                'sessionId': 'session-' + str(os.getpid()),
                'sessionName': 'probe session',
                'autoCompactionEnabled': True,
                'messageCount': 0,
                'pendingMessageCount': 0,
            }
            if MODE == 'mismatch-defaults':
                state['thinkingLevel'] = 'high'
            print(json.dumps({'id': rid, 'type': 'response', 'command': 'get_state', 'success': True, 'data': state}, sort_keys=True), flush=True)
    sys.exit(0)
sys.exit(2)
"#;

    fn write_script(path: &Path, mode: &str, marker: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let text = SCRIPT
            .replace("__MODE__", mode)
            .replace("__MARKER__", &marker.display().to_string());
        fs::write(path, text).unwrap();
        let mut perms = fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).unwrap();
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        candidate: Candidate,
        official_marker: PathBuf,
        candidate_marker: PathBuf,
        source: PathBuf,
        link_target: Option<PathBuf>,
    }

    fn fixture_with(official_mode: &str, candidate_mode: &str, symlink: bool) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let agent = root.join("agent");
        let extensions = agent.join("extensions");
        fs::create_dir_all(&extensions).unwrap();
        fs::write(agent.join("project-sentinel"), b"project sentinel").unwrap();
        fs::create_dir_all(agent.join("sessions")).unwrap();
        fs::write(agent.join("sessions/secret.jsonl"), b"secret session").unwrap();

        let source = extensions.join("entry.ts");
        let link_target = if symlink {
            let one = root.join("entry-target-one.ts");
            let two = root.join("entry-target-two.ts");
            fs::write(&one, b"export default 'one';\n").unwrap();
            fs::write(&two, b"export default 'two';\n").unwrap();
            std::os::unix::fs::symlink(&one, &source).unwrap();
            Some(two)
        } else {
            fs::write(&source, b"export default function() {}\n").unwrap();
            None
        };

        let install = root.join("pi");
        fs::create_dir_all(install.join("bin")).unwrap();
        let official_exe = install.join("bin").join("pi");
        let official_marker = root.join("official");
        write_script(&official_exe, official_mode, &official_marker);

        let state_root = root.join("state");
        fs::create_dir_all(&state_root).unwrap();
        let compiler = Compiler {
            path: root.join("bun"),
            revision: "1.5.1-canary.1+bf1961009".into(),
            digest: "a".repeat(64),
        };
        fs::write(
            state_root.join("compiler.json"),
            serde_json::to_vec(&compiler).unwrap(),
        )
        .unwrap();

        let profile = Profile {
            id: "profile-probe".into(),
            agent_dir: agent,
            upstream: Upstream {
                install_root: install.clone(),
                executable: official_exe,
                package_root: None,
                version: "1.10.0".into(),
            },
            state_root,
        };

        let stage = root.join("stage");
        fs::create_dir_all(&stage).unwrap();
        let candidate_exe = stage.join("pi");
        let candidate_marker = root.join("candidate");
        write_script(&candidate_exe, candidate_mode, &candidate_marker);

        let entry = Entry {
            id: "entry-a".into(),
            origin: "global".into(),
            source: source.clone(),
            enabled: true,
            dependencies: Vec::new(),
            assets: Vec::new(),
            bundle: None,
            chunks: Vec::new(),
        };
        let snapshot: Snapshot =
            observe::observe_graph(&profile, std::slice::from_ref(&entry), &[], &compiler, 0)
                .unwrap();
        let keys = keys(&snapshot, &snapshot.entries);
        let candidate = Candidate {
            profile: profile.clone(),
            stage,
            executable: candidate_exe,
            snapshot,
            keys,
            validation: ValidationRecord {
                trusted_smoke: false,
                permit: None,
                verdict: None,
            },
        };
        fs::write(
            candidate.profile.state_root.join("consent.json"),
            serde_json::to_vec(&serde_json::json!({"schema":1,"permit":permit_for(&candidate)}))
                .unwrap(),
        )
        .unwrap();
        Fixture {
            _tmp: tmp,
            candidate,
            official_marker,
            candidate_marker,
            source,
            link_target,
        }
    }

    fn fixture(official_mode: &str, candidate_mode: &str) -> Fixture {
        fixture_with(official_mode, candidate_mode, false)
    }

    fn permit_for(c: &Candidate) -> Permit {
        let mut scope: Vec<String> = c.keys.bundle_keys.keys().cloned().collect();
        scope.sort();
        Permit {
            profile: c.profile.id.clone(),
            graph_digest: c.keys.probe.clone(),
            probe_key: c.keys.probe.clone(),
            scope: PermitScope::Approved(scope),
        }
    }

    fn events(marker: &Path) -> Vec<Value> {
        let path = marker.with_extension("jsonl");
        match fs::read(&path) {
            Ok(bytes) => String::from_utf8(bytes)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    fn assert_no_leak(f: &Fixture) {
        assert!(!f.official_marker.with_extension("leak").exists());
        assert!(!f.candidate_marker.with_extension("leak").exists());
        for marker in [&f.official_marker, &f.candidate_marker] {
            for event in events(marker) {
                let names: Vec<&str> = event["env"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap())
                    .collect();
                assert!(
                    !names.contains(&"PI_AOT_TEST_SECRET"),
                    "secret env inherited"
                );
                assert!(event["secret"].is_null(), "secret value inherited");
                assert!(
                    event["sentinel"].as_array().unwrap().is_empty(),
                    "project sentinel visible in disposable home"
                );
                for list in event["entries"].as_object().unwrap().values() {
                    let names: Vec<&str> = list
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v.as_str().unwrap())
                        .collect();
                    assert!(!names.contains(&"project-sentinel"));
                    assert!(!names.contains(&"secret.jsonl"));
                }
            }
        }
    }

    #[test]
    fn incomplete_evidence() {
        let commands = serde_json::json!({"data":{"commands":[]}});
        for data in [
            serde_json::json!({"tools":[]}),
            serde_json::json!({"loadErrors":[]}),
        ] {
            assert!(parse_registration(
                "candidate",
                commands.clone(),
                serde_json::json!({"data":data}),
                br#"{"tools":["read"]}"#
            )
            .is_err());
        }
    }

    #[test]
    fn timeout() {
        std::env::set_var("PI_AOT_TEST_SECRET", "top-secret-value");
        let good = fixture("good", "good");
        let permit = permit_for(&good.candidate);
        let verdict = validate(&good.candidate, &permit).unwrap();
        assert_eq!(verdict, Verdict::Verified);
        assert_no_leak(&good);

        let official_events = events(&good.official_marker);
        let candidate_events = events(&good.candidate_marker);
        assert_eq!(official_events.len(), 1);
        assert_eq!(candidate_events.len(), 1);
        let official_args: Vec<&str> = official_events[0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        let candidate_args: Vec<&str> = candidate_events[0]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(official_args.contains(&"--mode"));
        assert!(official_args.contains(&"rpc"));
        assert!(official_args.contains(&"--no-context-files"));
        assert!(official_args.contains(&"--no-skills"));
        for event in [&official_events[0], &candidate_events[0]] {
            let provider = &event["models"]["providers"]["local"];
            assert_eq!(provider["models"][0]["id"], "deterministic");
            assert_eq!(provider["baseUrl"], "http://127.0.0.1:1/v1");
            assert_eq!(
                event["settings"],
                serde_json::json!({"extensions": [&good.source]})
            );
        }
        assert!(!official_args.contains(&"--no-extensions"));
        assert!(official_args.contains(&"-e"));
        fn without_agent_dir(args: &[&str]) -> Vec<String> {
            let mut filtered = Vec::new();
            let mut skip = false;
            for arg in args {
                if skip {
                    skip = false;
                    continue;
                }
                if matches!(*arg, "--agent-dir" | "-e") {
                    skip = true;
                    continue;
                }
                filtered.push((*arg).to_string());
            }
            filtered
        }
        assert_eq!(
            without_agent_dir(&candidate_args),
            without_agent_dir(&official_args),
            "same approved graph and flags"
        );
        for event in [&official_events[0], &candidate_events[0]] {
            let home = event["home"].as_str().unwrap();
            let cwd = event["cwd"].as_str().unwrap();
            let agent = event["agent"].as_str().unwrap();
            assert_ne!(home, good.candidate.profile.agent_dir.to_str().unwrap());
            assert_ne!(cwd, good.candidate.profile.agent_dir.to_str().unwrap());
            assert_ne!(agent, good.candidate.profile.agent_dir.to_str().unwrap());
        }

        let incomplete = fixture("good", "missing-commands");
        let permit = permit_for(&incomplete.candidate);
        let verdict = validate(&incomplete.candidate, &permit).unwrap();
        assert_ne!(
            verdict,
            Verdict::Verified,
            "incomplete registration is never verified"
        );
        assert!(matches!(verdict, Verdict::Unverified(_)));
        assert_no_leak(&incomplete);

        let hung = fixture("good", "rpc-hang");
        let permit = permit_for(&hung.candidate);
        let started = Instant::now();
        let verdict = validate(&hung.candidate, &permit).unwrap();
        assert_ne!(verdict, Verdict::Verified, "hung RPC is never verified");
        assert!(matches!(verdict, Verdict::Unverified(_)));
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "subprocess-tree timeout must bound hung RPC"
        );
        assert_no_leak(&hung);
        std::env::remove_var("PI_AOT_TEST_SECRET");
    }

    #[test]
    fn registration_parity() {
        let good = fixture("good", "good");
        assert_eq!(
            validate(&good.candidate, &permit_for(&good.candidate)).unwrap(),
            Verdict::Verified
        );
        for mode in [
            "commands-fail",
            "state-fail",
            "missing-state",
            "mismatch-defaults",
            "mismatch-tools",
            "mismatch-commands",
            "mismatch-errors",
            "event-error",
            "missing-tools",
            "bad-tools",
        ] {
            let f = fixture("good", mode);
            let verdict = validate(&f.candidate, &permit_for(&f.candidate)).unwrap();
            assert!(
                matches!(verdict, Verdict::Unverified(_)),
                "candidate mode {mode} must not verify, got {verdict:?}"
            );
        }
        let official_bad = fixture("state-fail", "good");
        let verdict = validate(
            &official_bad.candidate,
            &permit_for(&official_bad.candidate),
        )
        .unwrap();
        assert!(matches!(verdict, Verdict::Unverified(_)));
    }

    #[test]
    fn permit_and_snapshot_recheck() {
        let f = fixture("good", "good");
        let permit = permit_for(&f.candidate);
        fs::remove_file(f.candidate.profile.state_root.join("consent.json")).unwrap();
        assert!(validate(&f.candidate, &permit).is_err());
        let mut wrong_profile = permit.clone();
        wrong_profile.profile = "other-profile".into();
        assert!(validate(&f.candidate, &wrong_profile).is_err());
        let mut wrong_key = permit.clone();
        wrong_key.probe_key = "x".repeat(64);
        assert!(validate(&f.candidate, &wrong_key).is_err());
        let mut wrong_graph = permit.clone();
        wrong_graph.graph_digest = "y".repeat(64);
        assert!(validate(&f.candidate, &wrong_graph).is_err());
        let wrong_scope = Permit {
            scope: PermitScope::Approved(vec![]),
            ..permit.clone()
        };
        assert!(validate(&f.candidate, &wrong_scope).is_err());
        assert!(
            events(&f.official_marker).is_empty() && events(&f.candidate_marker).is_empty(),
            "rejected permit must run zero probes"
        );

        let swapped = fixture_with("good", "good", true);
        let permit = permit_for(&swapped.candidate);
        let target = swapped.link_target.clone().unwrap();
        fs::remove_file(&swapped.source).unwrap();
        std::os::unix::fs::symlink(&target, &swapped.source).unwrap();
        assert!(
            validate(&swapped.candidate, &permit).is_err(),
            "changed snapshot before probe is rejected"
        );
        assert!(
            events(&swapped.official_marker).is_empty()
                && events(&swapped.candidate_marker).is_empty(),
            "changed snapshot must run zero probes"
        );
    }

    #[test]
    fn smoke_is_separate_and_trusted() {
        let f = fixture("good", "good");
        trusted_smoke(&f.candidate).unwrap();
        let logged = events(&f.candidate_marker);
        assert!(logged
            .iter()
            .any(|e| e["args"] == serde_json::json!(["--version"])));
        let help = logged
            .iter()
            .find(|e| e["args"].as_array().unwrap().iter().any(|a| a == "--help"))
            .unwrap_or_else(|| panic!("help fixture invocation"));
        let args: Vec<&str> = help["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(args.contains(&"--no-extensions"));
        assert!(args.contains(&"--no-context-files"));
        assert!(args.contains(&"--no-skills"));
        assert!(args.contains(&"-e"));
        assert!(
            !args.contains(&f.source.to_str().unwrap()),
            "trusted smoke must not run user extensions"
        );
        assert!(
            events(&f.official_marker).is_empty(),
            "trusted smoke never invokes official upstream"
        );
        assert_no_leak(&f);

        let bad = fixture("bad-version", "bad-version");
        assert!(trusted_smoke(&bad.candidate).is_err());
        let failed = fixture("smoke-fail", "smoke-fail");
        assert!(trusted_smoke(&failed.candidate).is_err());
        let missing_flag = fixture("smoke-bad", "smoke-bad");
        assert!(trusted_smoke(&missing_flag.candidate).is_err());
    }
}
