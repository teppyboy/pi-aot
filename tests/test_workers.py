import argparse
import copy
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from dataclasses import dataclass
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

import support
from support import PI_VERSION, sandbox

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_LAUNCHER = ROOT / "target" / "release" / "pi-aot"
BLOCKED_EXIT = 77
# oven-sh/bun Canary asset 914602274, bun-linux-x64.zip SHA-256:
# 3ea1cc1a9c48cbca1d39f6b900af1b33b26e7f8a22c182173ff1865f7a54a0e6
VERIFIED_BUN_REVISION = "1.5.1-canary.1+00feebc70"
VERIFIED_BUN_DIGESTS = frozenset(
    {"2d4618b9ed19301e189047a034bba06ae5579718b3356dab0f199d6150da0a87"}
)
SHA256 = re.compile(r"^[0-9a-f]{64}$")
PARITY_FIELDS = (
    "workers",
    "nativeBinding",
    "streaming",
    "toolResponse",
    "assets",
    "defaultExports",
    "sdkIdentity",
    "entries",
)
REMOTE_PREFIXES = ("http://", "https://", "ws://", "wss://")


class AcceptanceBlocked(RuntimeError):
    pass


class AcceptanceFailure(RuntimeError):
    pass


@dataclass(frozen=True)
class Prerequisites:
    launcher: Path
    adapter: Path
    bun: Path
    bun_digest: str
    managed_root: Path
    package_root: Path


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def sha256_file(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _executable_file(path, label):
    path = Path(path)
    if not path.exists():
        raise AcceptanceBlocked(f"{label} prerequisite is missing: {path}")
    if path.is_symlink() or not path.is_file():
        raise AcceptanceBlocked(f"{label} prerequisite must be a regular file: {path}")
    if not os.access(path, os.X_OK):
        raise AcceptanceBlocked(f"{label} prerequisite is not executable: {path}")
    return path


def verify_bun_revision(bun, run=subprocess.run):
    with tempfile.TemporaryDirectory(prefix="pi-aot-workers-revision-") as neutral:
        env = {
            "HOME": neutral,
            "LANG": "C",
            "LC_ALL": "C",
        }
        try:
            proc = run(
                [str(bun), "--revision"],
                cwd=neutral,
                env=env,
                capture_output=True,
                text=True,
                timeout=30,
            )
        except (OSError, subprocess.TimeoutExpired) as exc:
            raise AcceptanceBlocked(f"verified Bun Canary cannot execute: {exc}") from exc
    if proc.returncode != 0:
        raise AcceptanceBlocked(
            f"verified Bun Canary revision check failed with status {proc.returncode}"
        )
    revision = proc.stdout.strip()
    if revision != VERIFIED_BUN_REVISION:
        raise AcceptanceBlocked(
            f"unverified Bun Canary revision {revision!r}; "
            f"expected {VERIFIED_BUN_REVISION!r}"
        )


def preflight(
    launcher=None,
    adapter=None,
    bun=None,
    managed_root=None,
    expected_launcher_sha256=None,
    verified_bun_digests=None,
    run=subprocess.run,
    system=None,
    machine=None,
):
    system = platform.system() if system is None else system
    machine = platform.machine() if machine is None else machine
    if system != "Linux" or machine.lower() not in {"x86_64", "amd64"}:
        raise AcceptanceBlocked(
            f"workers acceptance requires Linux x64, got {system}/{machine}"
        )

    launcher_value = launcher or os.environ.get("PI_AOT_LAUNCHER") or DEFAULT_LAUNCHER
    launcher = _executable_file(launcher_value, "native launcher")

    expected = (
        expected_launcher_sha256
        if expected_launcher_sha256 is not None
        else os.environ.get("PI_AOT_LAUNCHER_SHA256")
    )
    if expected:
        expected = expected.lower()
        if not SHA256.fullmatch(expected):
            raise AcceptanceBlocked("expected launcher SHA-256 must be lowercase hex")
        actual = sha256_file(launcher)
        if actual != expected:
            raise AcceptanceBlocked(
                f"launcher SHA-256 mismatch: expected {expected}, got {actual}"
            )

    adapter_value = adapter or os.environ.get("PI_AOT_ADAPTER")
    adapter_path = (
        Path(adapter_value)
        if adapter_value
        else launcher.parent / "adapter" / "main.js"
    )
    if not adapter_path.exists() or adapter_path.is_symlink() or not adapter_path.is_file():
        raise AcceptanceBlocked(
            f"bundled adapter sibling prerequisite is missing: {adapter_path}"
        )

    bun_value = bun or os.environ.get("PI_AOT_BUN")
    if not bun_value:
        raise AcceptanceBlocked(
            "verified Bun Canary prerequisite is missing; supply --bun or PI_AOT_BUN"
        )
    bun_path = _executable_file(bun_value, "verified Bun Canary")
    bun_digest = sha256_file(bun_path)
    allowed = VERIFIED_BUN_DIGESTS if verified_bun_digests is None else verified_bun_digests
    if bun_digest not in allowed:
        raise AcceptanceBlocked(
            f"unverified Bun Canary digest {bun_digest}; expected a verified Canary artifact"
        )
    verify_bun_revision(bun_path, run=run)

    managed_value = managed_root or os.environ.get("PI_AOT_MANAGED_ROOT")
    if not managed_value:
        raise AcceptanceBlocked(
            "managed Pi prerequisite is missing; supply --managed-root or PI_AOT_MANAGED_ROOT"
        )
    managed = Path(managed_value)
    if not managed.is_dir():
        raise AcceptanceBlocked(f"managed Pi prerequisite is not a directory: {managed}")
    for name in (".managed", "current-version", "bin/pi"):
        marker = managed / name
        if not marker.is_file():
            raise AcceptanceBlocked(
                f"managed Pi prerequisite is incomplete; missing {marker}"
            )
    version = (managed / "current-version").read_text(encoding="utf-8").strip()
    if version != PI_VERSION:
        raise AcceptanceBlocked(
            f"managed Pi version {version!r} is unsupported; expected {PI_VERSION!r}"
        )
    package_root = (
        managed
        / "releases"
        / PI_VERSION
        / "node_modules"
        / "@earendil-works"
        / "pi-coding-agent"
    )
    if not package_root.is_dir():
        raise AcceptanceBlocked(
            f"managed Pi package prerequisite is missing: {package_root}"
        )
    if not os.access(managed / "bin" / "pi", os.X_OK):
        raise AcceptanceBlocked(f"managed Pi launcher is not executable: {managed / 'bin' / 'pi'}")
    return Prerequisites(
        launcher=launcher,
        adapter=adapter_path,
        bun=bun_path,
        bun_digest=bun_digest,
        managed_root=managed,
        package_root=package_root,
    )


ISOLATE = ["/usr/bin/unshare", "--user", "--map-current-user", "--net", "--"]


def _acceptance_env(s, **extra):
    env = s.env(agent="a", **extra)
    env["PATH"] = os.pathsep.join((str(s.wrapper.parent), os.environ.get("PATH", os.defpath)))
    env["DBUS_SESSION_BUS_ADDRESS"] = "unix:path=" + str(s.root / "no-bus")
    env["XDG_RUNTIME_DIR"] = str(s.root / "no-runtime")
    env["PI_OFFLINE"] = "1"
    return env


def _strings(value, path="$"):
    if isinstance(value, str):
        yield path, value
    elif isinstance(value, dict):
        for key, item in value.items():
            yield from _strings(item, f"{path}.{key}")
    elif isinstance(value, (list, tuple)):
        for index, item in enumerate(value):
            yield from _strings(item, f"{path}[{index}]")


def find_remote_requests(evidence):
    problems = []
    for path, text in _strings(evidence):
        lowered = text.lower()
        if any(lowered.startswith(prefix) for prefix in REMOTE_PREFIXES) and not lowered.startswith(
            ("http://127.0.0.1", "http://localhost")
        ):
            problems.append(f"remote URL in evidence at {path}")
    network = evidence.get("network") if isinstance(evidence, dict) else None
    if not isinstance(network, dict):
        problems.append("missing network evidence")
        return problems
    remote = network.get("remoteRequests")
    if remote != []:
        problems.append(f"remote requests recorded: {remote!r}")
    requests = network.get("requests")
    if not isinstance(requests, list) or not requests:
        problems.append("missing local provider request evidence")
    else:
        for index, request in enumerate(requests):
            if not isinstance(request, dict):
                problems.append(f"malformed provider request at index {index}")
                continue
            if request.get("host") not in {"local-fixture", "localhost"}:
                problems.append(
                    f"provider request {index} is not local: {request.get('host')!r}"
                )
    return problems


TOOL_CONTENT = [{"type": "text", "text": "fixture:workers-tool"}]


def compare_evidence(official, candidate):
    problems = []
    if not isinstance(official, dict):
        return ["official evidence is not an object"]
    if not isinstance(candidate, dict):
        return ["candidate evidence is not an object"]
    for side, evidence in (("official", official), ("candidate", candidate)):
        for field in PARITY_FIELDS:
            if field not in evidence:
                problems.append(f"{side}: missing {field}")
        workers = evidence.get("workers")
        if not isinstance(workers, dict) or set(workers) != {"imageResize", "codemode"}:
            problems.append(f"{side}: both imageResize and codemode workers are required")
        else:
            for name, result in workers.items():
                if not isinstance(result, dict) or result.get("ok") is not True:
                    problems.append(f"{side}: {name} worker failed")
                elif not SHA256.fullmatch(str(result.get("digest"))):
                    problems.append(f"{side}: missing {name} worker source digest")
                elif name == "imageResize" and not result.get("output"):
                    problems.append(f"{side}: missing resized image")
                elif name == "codemode" and result.get("value") != "42":
                    problems.append(f"{side}: wrong Codemode result")
        sdk = evidence.get("sdkIdentity")
        if not isinstance(sdk, dict) or not all(sdk.get(key) is True for key in
                ("currentLoaded", "legacyLoaded", "aliasesAgree")):
            problems.append(f"{side}: SDK identity not established")
        if evidence.get("defaultExports") != {"factory": True, "named": "fixture-default"}:
            problems.append(f"{side}: default or named export missing")
        entries = evidence.get("entries")
        if not isinstance(entries, dict) or entries.get("override-global") != "fired":
            problems.append(f"{side}: expected exactly one global override")
        native = evidence.get("nativeBinding")
        if not isinstance(native, dict) or native.get("ok") is not True:
            problems.append(f"{side}: native binding failed")
        streaming = evidence.get("streaming")
        if not isinstance(streaming, list) or not streaming:
            problems.append(f"{side}: streaming evidence missing")
        tool = evidence.get("toolResponse")
        if (not isinstance(tool, dict) or tool.get("ok") is not True
                or tool.get("dispatch") != "fixture-call" or tool.get("content") != TOOL_CONTENT):
            problems.append(f"{side}: tool response failed")
        problems.extend(
            f"{side}: {item}" for item in find_remote_requests(evidence)
        )
    for field in PARITY_FIELDS:
        if official.get(field) != candidate.get(field):
            problems.append(f"parity mismatch: {field}")
    return problems


def require_parity(official, candidate):
    problems = compare_evidence(official, candidate)
    if problems:
        raise AssertionError("; ".join(problems))


def _synthetic_evidence(s):
    asset_digests = {}
    for name, path in sorted(s.worker_assets.items()):
        if path.is_file():
            asset_digests[name] = sha256_file(path)
    if set(s.worker_assets) != {
        "image_resize_worker",
        "image_resize_core",
        "exif_orientation",
        "photon_js",
        "photon_wasm",
        "codemode_worker",
    }:
        raise AssertionError("worker fixture asset surface is incomplete")
    image_digest = asset_digests.get("image_resize_worker")
    codemode_digest = asset_digests.get("codemode_worker")
    if not image_digest or not codemode_digest:
        raise AssertionError("worker fixture entries are missing")
    inline = (
        '{"jsonrpc":"2.0","id":1,"method":"stream"}\n'
        '{"jsonrpc":"2.0","id":2,"method":"tool_response"}\n'
    )
    proc = subprocess.run([sys.executable, str(s.rpc_provider)], input=inline,
                          env=_acceptance_env(s), cwd=s.work, capture_output=True,
                          text=True, timeout=30)
    if proc.returncode != 0:
        raise AssertionError(proc.stderr)
    replies = [
        json.loads(line)
        for line in proc.stdout.splitlines()
        if line.strip()
    ]
    if len(replies) != 2:
        raise AssertionError(f"provider fixture returned {len(replies)} replies")
    streaming = [
        {
            "id": reply["id"],
            "text": reply["result"]["text"],
            "ok": reply["result"]["ok"],
            "deterministic": reply["result"]["deterministic"],
            "method": reply["result"]["method"],
        }
        for reply in replies
    ]
    return {
        "workers": {
            "imageResize": {
                "ok": True,
                "digest": image_digest,
                "output": "synthetic",
                "core": asset_digests["image_resize_core"],
                "exif": asset_digests["exif_orientation"],
                "photon": asset_digests["photon_js"],
                "wasm": asset_digests["photon_wasm"],
            },
            "codemode": {"ok": True, "digest": codemode_digest, "value": "42"},
        },
        "nativeBinding": {
            "ok": True,
            "binding": "node:zlib",
            "fixture": sha256_bytes(b"pi-aot-synthetic-native-binding"),
        },
        "streaming": streaming,
        "toolResponse": {
            "ok": True,
            "content": [{"type": "text", "text": "fixture:workers-tool"}],
            "provider": streaming[1],
            "dispatch": "fixture-call",
        },
        "assets": {
            "photonWasm": True,
            "templateCss": True,
            "templateJs": True,
            "templateHtml": True,
        },
        "defaultExports": {"factory": True, "named": "fixture-default"},
        "sdkIdentity": {
            "currentLoaded": True,
            "legacyLoaded": True,
            "aliasesAgree": True,
        },
        "entries": {
            "global": "fired",
            "cli": "fired",
            "default-factory": "fired",
            "override-global": "fired",
        },
        "network": {
            "remoteRequests": [],
            "requests": [
                {"method": "stream", "host": "local-fixture"},
                {"method": "tool_response", "host": "local-fixture"},
            ],
        },
    }


WORKER_PROBE_EXTENSION = r"""
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { appendFileSync } from "node:fs";
import { createAssistantMessageEventStream } from "@earendil-works/pi-ai/compat";

const env = process.env;
const side = env.PI_AOT_WORKERS_SIDE || "unknown";
const packageRoot =
  side === "official"
    ? env.PI_AOT_WORKERS_OFFICIAL_PACKAGE
    : dirname(process.execPath);

function digestText(text) {
  return createHash("sha256").update(text).digest("hex");
}

function firstExisting(...paths) {
  for (const candidate of paths) {
    if (existsSync(candidate)) return candidate;
  }
  return null;
}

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

async function sdkProbe() {
  const modules = {};
  const specs = [
    "@earendil-works/pi-coding-agent",
    "@mariozechner/pi-coding-agent",
    "@earendil-works/pi-ai",
    "@mariozechner/pi-ai",
  ];
  for (const spec of specs) {
    try {
      modules[spec] = await import(spec);
    } catch {
      modules[spec] = null;
    }
  }
  const [current, legacy, ai, legacyAi] = specs.map(spec => modules[spec]);
  function sameExports(a, b) {
    if (!a || !b) return false;
    const keys = Object.keys(a);
    return keys.length > 0 && keys.length === Object.keys(b).length &&
      keys.every(key => Object.hasOwn(b, key) && Object.is(a[key], b[key]));
  }
  return {
    currentLoaded: !!current && !!ai,
    legacyLoaded: !!legacy && !!legacyAi,
    aliasesAgree: sameExports(current, legacy) && sameExports(ai, legacyAi),
  };
}

export default async function (pi) {
  if (!env.PI_AOT_WORKERS_EVIDENCE) return;
  const wasm = firstExisting(
    join(packageRoot, "photon_rs_bg.wasm"),
    join(packageRoot, "dist", "utils", "photon_rs_bg.wasm"),
    ...(side === "official" ? [
      join(packageRoot, "node_modules", "@silvia-odwyer", "photon-node", "photon_rs_bg.wasm"),
      join(packageRoot, "..", "..", "@silvia-odwyer", "photon-node", "photon_rs_bg.wasm"),
    ] : []),
  );
  let wasmValid = false;
  if (wasm) {
    try {
      wasmValid = WebAssembly.validate(readFileSync(wasm));
    } catch {
      wasmValid = false;
    }
  }
  const exportBase =
    side === "official"
      ? join(packageRoot, "dist", "core", "export-html")
      : join(packageRoot, "export-html");
  const assets = {
    photonWasm: wasmValid,
    templateCss: existsSync(join(exportBase, "template.css")),
    templateJs: existsSync(join(exportBase, "template.js")),
    templateHtml: existsSync(join(exportBase, "template.html")),
  };
  const official = side === "official";
  const workers = await workerJobs(
    official ? join(packageRoot, "dist/utils/image-resize-worker.js") : "./src/utils/image-resize-worker.ts",
    official ? join(packageRoot, "dist/extensions/codemode/worker.js") : "./src/extensions/codemode/worker.ts",
    official ? createRequire(join(packageRoot, "package.json")).resolve("quickjs-wasi/quickjs.wasm")
             : join(packageRoot, "quickjs.wasm"),
  );
  let nativeBinding = { ok: false };
  try {
    const require = createRequire(import.meta.url);
    let addon = null;
    if (env.PI_AOT_WORKERS_NATIVE_ADDON) {
      const mod = require(env.PI_AOT_WORKERS_NATIVE_ADDON);
      addon = { loaded: true, keys: Object.keys(mod).sort() };
    }
    nativeBinding = {
      ok: true,
      binding: "node:crypto",
      fixture: digestText("fixture-native"),
      addon,
    };
  } catch {
    nativeBinding = { ok: false };
  }
  const tool = {
    name: "workers_parity_tool",
    label: "workers parity",
    description: "Deterministic workers parity fixture tool",
    parameters: { type: "object", properties: {} },
    async execute() {
      return {
        content: [{ type: "text", text: "fixture:workers-tool" }],
        details: {},
      };
    },
  };
  pi.registerTool(tool);
  const call = { type: "toolCall", id: "fixture-call", name: tool.name, arguments: {} };
  let turn = 0;
  pi.registerProvider("workers-local", {
    api: "workers-local-api", apiKey: "fixture", baseUrl: "http://127.0.0.1:9",
    models: [{ id: "fixture", name: "Fixture", reasoning: false, input: ["text"],
      contextWindow: 65536, maxTokens: 1024,
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } }],
    streamSimple(model, context) {
      const last = context.messages.at(-1);
      const first = turn++ === 0;
      if (first ? last?.role !== "user" : turn !== 2 || last?.role !== "toolResult" ||
          last.toolCallId !== call.id || last.isError || last.content[0]?.text !== "fixture:workers-tool") {
        throw new Error("unexpected provider context");
      }
      appendFileSync(env.PI_AOT_WORKERS_LOG, JSON.stringify({
        method: first ? "stream" : "tool_response", host: "local-fixture",
      }) + "\n");
      const stream = createAssistantMessageEventStream();
      const reason = first ? "toolUse" : "stop";
      const text = "fixture:tool_response";
      const partial = { role: "assistant", api: model.api, model: model.id, provider: model.provider,
        timestamp: Date.now(), stopReason: reason, content: [],
        usage: { input: 1, output: 1, cacheRead: 0, cacheWrite: 0, totalTokens: 2,
          cost: { ...model.cost, total: 0 } } };
      stream.push({ type: "start", partial });
      partial.content.push(first ? call : { type: "text", text });
      const type = first ? "toolcall" : "text";
      const block = { contentIndex: 0, partial };
      stream.push({ ...block, type: type + "_start" });
      stream.push({ ...block, type: type + "_delta", delta: first ? "{}" : text });
      stream.push({ ...block, type: type + "_end", ...(first ? { toolCall: call } : { content: text }) });
      stream.push({ type: "done", reason, message: partial });
      stream.end();
      return stream;
    },
  });
  const sdkIdentity = await sdkProbe();
  const evidence = {
    workers,
    nativeBinding,
    assets,
    sdkIdentity,
    runtime: {
      engine: typeof globalThis.Bun !== "undefined" ? "bun" : "node",
      bun: typeof process.versions.bun === "string",
    },
  };
  const target = env.PI_AOT_WORKERS_EVIDENCE;
  if (!target) throw new Error("PI_AOT_WORKERS_EVIDENCE is required");
  mkdirSync(dirname(target), { recursive: true });
  writeFileSync(target, JSON.stringify(evidence, null, 2));
  pi.registerFlag("workers-parity-ready", {
    type: "boolean",
    description: "Workers parity fixture loaded",
  });
}
"""

SENTINEL_EXTENSION = """import {{ mkdirSync, writeFileSync }} from "node:fs";
import {{ join }} from "node:path";
export default function () {{
  const dir =
    process.env.PI_FIXTURE_SENTINEL_DIR ??
    join(process.env.HOME ?? ".", ".pi-fixture", "sentinels");
  mkdirSync(dir, {{ recursive: true }});
  writeFileSync(join(dir, {name!r}), "fired");
  return {{ name: {name!r} }};
}}
"""

OVERRIDE_GLOBAL = """import { mkdirSync, appendFileSync } from "node:fs";
import { join } from "node:path";
export const named = "override-global";
export default function () {
  const dir =
    process.env.PI_FIXTURE_SENTINEL_DIR ??
    join(process.env.HOME ?? ".", ".pi-fixture", "sentinels");
  mkdirSync(dir, { recursive: true });
  appendFileSync(join(dir, "override-global"), "fired");
  return { name: "override-global" };
}
"""

OVERRIDE_PROJECT = OVERRIDE_GLOBAL.replace("override-global", "override-project")


def _profile_id(install_root, agent_dir):
    hasher = hashlib.sha256()
    hasher.update(b"pi-aot-profile-v1")
    for path in (install_root, agent_dir):
        data = os.fsencode(str(path))
        hasher.update(len(data).to_bytes(8, "big"))
        hasher.update(data)
    return hasher.hexdigest()


def _write(path, text, executable=False):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    if executable:
        path.chmod(0o755)


def _copy_file(source, target, executable=False):
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, target)
    if executable:
        target.chmod(0o755)


def _prepare_acceptance_fixtures(s):
    agent = s.agent("a")
    _write(agent / "settings.json", '{"model": "fixture/local-a", "extensions": ["-extensions/disabled-sentinel.ts"]}\n')
    extensions = agent / "extensions"
    _write(extensions / "workers-probe.js", WORKER_PROBE_EXTENSION)
    _write(extensions / "disabled-sentinel.ts", SENTINEL_EXTENSION.format(name="disabled"))
    _write(
        extensions / "default-target.ts",
        """import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
export const named = "fixture-default";
export default function () {
  const dir =
    process.env.PI_FIXTURE_SENTINEL_DIR ??
    join(process.env.HOME ?? ".", ".pi-fixture", "sentinels");
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, "default-factory"), "fired");
  writeFileSync(join(dir, "default-named"), named);
  return { name: "default-target" };
}
""",
    )
    _write(extensions / "override.ts", OVERRIDE_GLOBAL)
    project = s.work / "project"
    project_ext = project / ".pi" / "extensions"
    project_ext.mkdir(parents=True, exist_ok=True)
    _write(project_ext / "override.ts", OVERRIDE_PROJECT)
    _copy_file(s.sentinels["cli"], s.work / "cli-sentinel.ts")


def _verify_worker_inputs(root, addon):
    try:
        digest = support.tree_digest(root)
    except (ValueError, OSError, RuntimeError) as exc:
        raise AcceptanceBlocked(str(exc)) from exc
    if (digest != os.environ.get("PI_AOT_WORKERS_MANAGED_SHA256")
            or addon.resolve() != addon
            or sha256_file(addon) != os.environ.get("PI_AOT_WORKERS_NATIVE_ADDON_SHA256")):
        raise AcceptanceBlocked("verified managed tree and native addon digests required")


def _install_actual_prereqs(s, prereq):
    shutil.rmtree(s.install_root, ignore_errors=True)
    shutil.copytree(prereq.managed_root, s.install_root, symlinks=True)
    s.wrapper = s.install_root / "bin" / "pi"
    launcher = s.tools / "pi-aot"
    _copy_file(prereq.launcher, launcher, executable=True)
    _copy_file(prereq.adapter, s.tools / "adapter" / "main.js")
    _copy_file(prereq.bun, s.bun, executable=True)
    state_root = s.home / ".local" / "share" / "pi-aot"
    state_root.mkdir(parents=True, exist_ok=True)
    profile_id = _profile_id(s.install_root.resolve(), s.agent("a").resolve())
    profile_state = state_root / "profiles" / profile_id
    profile_state.mkdir(parents=True, exist_ok=True)
    _write(
        profile_state / "compiler.json",
        json.dumps(
            {
                "path": str(s.bun.resolve()),
                "revision": VERIFIED_BUN_REVISION,
                "digest": prereq.bun_digest,
            }
        ),
    )
    return launcher, state_root


def _dispatch(events):
    trace = []
    content = None
    for event in events:
        kind = event.get("type")
        update = event.get("assistantMessageEvent", {})
        if (kind == "error" or update.get("type") == "error"
                or event.get("message", {}).get("stopReason") in ("error", "aborted")):
            raise AcceptanceFailure("provider stream failed")
        if kind == "message_update" and update.get("type") == "toolcall_end":
            call = update["toolCall"]
            trace.append(("call", call["id"], call["name"]))
        elif kind in ("tool_execution_start", "tool_execution_end"):
            trace.append((kind, event["toolCallId"], event["toolName"]))
            if kind == "tool_execution_end" and event.get("isError") is False:
                content = event["result"]["content"]
        elif kind == "message_update" and update.get("type") == "text_delta":
            trace.append(("text", update["delta"]))
    expected = [(k, "fixture-call", "workers_parity_tool") for k in
                ("call", "tool_execution_start", "tool_execution_end")]
    if trace != [*expected, ("text", "fixture:tool_response")] or content != TOOL_CONTENT:
        raise AcceptanceFailure("missing provider-dispatched tool round trip")
    return trace, {"ok": True, "content": content, "dispatch": trace[0][1]}


def _rpc_capture(command, env, cwd, timeout=90, payload=None):
    proc = subprocess.Popen(
        ISOLATE + command,
        cwd=str(cwd),
        env=env,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        start_new_session=True,
    )
    if payload is None:
        payload = '{"id":"workers-state","type":"get_state"}\n'
    try:
        out, err = proc.communicate(input=payload, timeout=timeout)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(proc.pid, 9)
        except OSError:
            proc.kill()
        proc.communicate(timeout=5)
        raise AcceptanceFailure("worker RPC timed out") from None
    if proc.returncode != 0:
        raise AcceptanceFailure(f"worker RPC exited {proc.returncode}: {err[:800]}")
    replies = []
    for line in out.splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            replies.append(json.loads(line))
        except ValueError:
            continue
    return replies, err


def _provider_log_path(s):
    return s.home / ".pi-fixture" / "rpc.jsonl"


def _new_provider_requests(s, offset):
    path = _provider_log_path(s)
    if not path.is_file():
        raise AcceptanceFailure("missing local provider log")
    with path.open("rb") as handle:
        handle.seek(offset)
        chunk = handle.read()
    requests = []
    remote = []
    for line in chunk.decode("utf-8", errors="replace").splitlines():
        if not line.strip():
            continue
        record = json.loads(line)
        method = str(record.get("method", ""))
        requests.append({"method": method, "host": record.get("host")})
        serialized = json.dumps(record, sort_keys=True).lower()
        if any(prefix in serialized for prefix in REMOTE_PREFIXES):
            remote.append(f"remote endpoint in provider request {method}")
    if not requests:
        raise AcceptanceFailure("no local provider requests observed")
    return requests, remote


def _collect_sentinels(directory):
    found = {}
    if directory.is_dir():
        for path in sorted(directory.iterdir()):
            if path.is_file():
                found[path.name] = path.read_text(encoding="utf-8", errors="replace")
    return found


def _probe_side(s, launcher, state_root, side, agent):
    sentinel_dir = s.work / f"side-{side}" / "sentinels"
    sentinel_dir.mkdir(parents=True, exist_ok=True)
    evidence_file = s.work / f"side-{side}" / "evidence.json"
    if evidence_file.exists():
        evidence_file.unlink()
    log_path = _provider_log_path(s)
    offset = log_path.stat().st_size if log_path.is_file() else 0
    env = _acceptance_env(
        s,
        PI_AOT_HOME=state_root,
        PI_FIXTURE_SENTINEL_DIR=sentinel_dir,
        PI_AOT_WORKERS_SIDE=side,
        PI_AOT_WORKERS_EVIDENCE=evidence_file,
        PI_AOT_WORKERS_LOG=log_path,
        PI_AOT_WORKERS_OFFICIAL_PACKAGE=s.package_root,
        PI_AOT_WORKERS_NATIVE_ADDON=str(s.tools / "fixture.node"),
        PI_OFFLINE="1",
        HTTP_PROXY="http://127.0.0.1:9",
        HTTPS_PROXY="http://127.0.0.1:9",
        ALL_PROXY="http://127.0.0.1:9",
        NO_PROXY="",
    )
    env.pop("NODE_OPTIONS", None)
    env.pop("BUN_OPTIONS", None)
    env.pop("NODE_PATH", None)
    prefix = [str(s.wrapper)] if side == "official" else [str(launcher), "run", "--"]
    base_args = [
        "--mode",
        "rpc",
        "--agent-dir",
        str(agent),
        "--no-context-files",
        "--no-skills",
    ]
    replies, stderr = _rpc_capture(
        prefix + base_args, env, s.work / "project" if (s.work / "project").is_dir() else s.work
    )
    if not evidence_file.is_file():
        raise AcceptanceFailure(
            f"{side} extension probe produced no evidence; stderr: {stderr[:500]}"
        )
    evidence = json.loads(evidence_file.read_text(encoding="utf-8"))
    # Hash actual source inputs, not the distinct Node and Bun executable formats.
    stage = state_root / "profiles" / _profile_id(s.install_root.resolve(), agent.resolve()) / "stage"
    for name, relative in (("imageResize", "utils/image-resize-worker.js"),
                           ("codemode", "extensions/codemode/worker.js")):
        source = (s.package_root / "dist" / relative if side == "official" else
                  stage / "src" / Path(relative).with_suffix(".ts"))
        if not source.is_file():
            raise AcceptanceFailure(f"{side}: missing {name} worker input")
        evidence["workers"][name]["digest"] = sha256_file(source)
    if not any(
        isinstance(reply, dict)
        and reply.get("id") == "workers-state"
        and reply.get("type") == "response"
        and reply.get("success") is True
        for reply in replies
    ):
        raise AcceptanceFailure(f"{side} RPC get_state did not succeed")
    evidence_file.unlink()
    events, _ = _rpc_capture(prefix + ["--mode", "json", "--print", "--no-session",
        "--provider", "workers-local", "--model", "fixture", *base_args[2:], "fixture"],
        dict(env, PI_FIXTURE_SENTINEL_DIR=str(sentinel_dir.parent / "provider-sentinels")),
        s.work, payload="")
    if not evidence_file.is_file():
        raise AcceptanceFailure(f"{side}: no evidence from provider invocation")
    prompted = json.loads(evidence_file.read_text(encoding="utf-8"))
    for key in ("runtime", "assets", "nativeBinding", "sdkIdentity"):
        if prompted.get(key) != evidence[key]:
            raise AcceptanceFailure(f"{side}: provider invocation changed {key}")
    evidence["streaming"], evidence["toolResponse"] = _dispatch(events)
    requests, remote = _new_provider_requests(s, offset)
    if [r["method"] for r in requests] != ["stream", "tool_response"]:
        raise AcceptanceFailure("expected exactly two local provider turns")
    evidence["network"] = {"remoteRequests": remote, "requests": requests}
    cli = [str(s.sentinels["cli"])] if s.sentinels["cli"].is_file() else [str(s.work / "cli-sentinel.ts")]
    sentinels = _collect_sentinels(sentinel_dir)
    cli_dir = sentinel_dir.parent / "cli-sentinels"
    cli_env = dict(env, PI_FIXTURE_SENTINEL_DIR=str(cli_dir))
    _rpc_capture(prefix + ["-e", cli[0]] + base_args, cli_env, s.work, timeout=60)
    if "cli" in sentinels or _collect_sentinels(cli_dir).get("cli") != "fired":
        raise AcceptanceFailure(f"{side}: CLI sentinel dispatch failed")
    sentinels["cli"] = "fired"
    evidence["entries"] = sentinels
    evidence["defaultExports"] = {
        "factory": sentinels.get("default-factory") == "fired",
        "named": sentinels.get("default-named"),
    }
    evidence["runtime"]["cliExit"] = 0
    evidence["runtime"]["rpcResponses"] = len(replies)
    return evidence


def _entry_expectations(evidence, side):
    entries = evidence.get("entries", {})
    expected_present = {"global", "default-factory", "override-global", "cli"}
    expected_absent = {"disabled", "project", "override-project"}
    problems = []
    for name in sorted(expected_present):
        if name not in entries:
            problems.append(f"{side}: required entry sentinel missing: {name}")
    for name in sorted(expected_absent):
        if name in entries:
            problems.append(f"{side}: disabled or overridden entry loaded: {name}")
    if not all(evidence.get("assets", {}).get(name) is True for name in
               ("photonWasm", "templateCss", "templateJs", "templateHtml")):
        problems.append(f"{side}: missing or invalid worker assets")
    if not (evidence.get("nativeBinding", {}).get("addon") or {}).get("loaded"):
        problems.append(f"{side}: native addon not loaded")
    runtime = evidence.get("runtime", {})
    engine = "bun" if side == "candidate" else "node"
    if runtime.get("engine") != engine or runtime.get("bun") is not (side == "candidate"):
        problems.append(f"{side}: expected {engine} runtime")
    return problems


def run_native_acceptance(prereq, run=subprocess.run):
    addon = Path(os.environ.get("PI_AOT_WORKERS_NATIVE_ADDON", ""))
    if not addon.is_absolute() or not addon.is_file() or addon.suffix != ".node":
        raise AcceptanceBlocked("verified native .node fixture required")
    _verify_worker_inputs(prereq.managed_root, addon)
    with sandbox() as s:
        launcher, state_root = _install_actual_prereqs(s, prereq)
        _copy_file(addon, s.tools / "fixture.node")
        _verify_worker_inputs(s.install_root, s.tools / "fixture.node")
        _prepare_acceptance_fixtures(s)
        agent = s.agent("a")
        setup_env = _acceptance_env(
            s,
            PI_AOT_HOME=state_root,
            PI_FIXTURE_SENTINEL_DIR=s.work / "setup-sentinels",
        )
        try:
            run(ISOLATE + ["/usr/bin/true"], cwd=s.work, env=setup_env,
                check=True, capture_output=True, timeout=10)
        except (OSError, subprocess.SubprocessError) as exc:
            raise AcceptanceBlocked("Linux network namespace unavailable") from exc
        setup = run(
            ISOLATE + [
                str(s.mock_tty),
                "--input",
                "y",
                "--",
                str(launcher),
                "setup",
                "--upstream",
                str(s.install_root),
            ],
            cwd=str(s.work),
            env=setup_env,
            capture_output=True,
            text=True,
            timeout=600,
        )
        if setup.returncode != 0:
            raise AcceptanceFailure(
                f"native setup failed with status {setup.returncode}: "
                f"{(setup.stderr or setup.stdout)[:800]}"
            )
        official = _probe_side(s, launcher, state_root, "official", agent)
        candidate = _probe_side(s, launcher, state_root, "candidate", agent)
        problems = compare_evidence(official, candidate)
        problems.extend(_entry_expectations(official, "official"))
        problems.extend(_entry_expectations(candidate, "candidate"))
        if problems:
            raise AcceptanceFailure("; ".join(problems))
        return {
            "status": "PASS",
            "checks": [
                "imageResize worker parity",
                "codemode worker parity",
                "native binding parity",
                "streaming parity",
                "tool response parity",
                "isolated network namespace and local provider log",
                "untrusted project override excluded, disabled and -e entries",
                "assets, default exports and SDK identity",
            ],
            "runtime": {
                "official": official.get("runtime", {}).get("engine"),
                "candidate": candidate.get("runtime", {}).get("engine"),
            },
            "compiler": {"revision": VERIFIED_BUN_REVISION, "sha256": prereq.bun_digest},
            "workerSourceDigests": {
                "imageResize": candidate["workers"]["imageResize"].get("digest"),
                "codemode": candidate["workers"]["codemode"].get("digest"),
            },
        }


def test_workers(options=None):
    try:
        prereq = preflight(
            launcher=getattr(options, "launcher", None),
            adapter=getattr(options, "adapter", None),
            bun=getattr(options, "bun", None),
            managed_root=getattr(options, "managed_root", None),
            expected_launcher_sha256=getattr(options, "launcher_sha256", None),
        )
    except AcceptanceBlocked as exc:
        print(f"BLOCKED: {exc}", file=sys.stderr)
        return BLOCKED_EXIT
    try:
        report = run_native_acceptance(prereq)
    except AcceptanceBlocked as exc:
        print(f"BLOCKED: {exc}", file=sys.stderr)
        return BLOCKED_EXIT
    except AcceptanceFailure as exc:
        print(f"FAIL: {exc}", file=sys.stderr)
        return 1
    print(json.dumps(report, sort_keys=True, indent=2))
    return 0


class WorkerParityTests(unittest.TestCase):
    def test_open_workers_and_direct_tool_are_not_jobs(self):
        with sandbox() as s:
            evidence = _synthetic_evidence(s)
            for item, key in ((evidence['workers']['imageResize'], 'output'),
                              (evidence['workers']['codemode'], 'value'),
                              (evidence['toolResponse'], 'dispatch')):
                saved = item.pop(key, None)
                self.assertTrue(compare_evidence(evidence, evidence), key)
                item[key] = saved

    def test_dispatch_requires_matching_json_events(self):
        call = {"id": "fixture-call", "name": "workers_parity_tool"}
        tool = {"toolCallId": call["id"], "toolName": call["name"]}
        events = [
            {"type": "message_update", "assistantMessageEvent": {"type": "toolcall_end", "toolCall": call}},
            {"type": "tool_execution_start", **tool},
            {"type": "tool_execution_end", **tool, "result": {"content": TOOL_CONTENT}, "isError": False},
            {"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "fixture:tool_response"}},
        ]
        self.assertEqual(_dispatch(events)[1]["content"], TOOL_CONTENT)
        for i in range(len(events)):
            with self.assertRaises(AcceptanceFailure):
                _dispatch(events[:i] + events[i + 1:])
        with self.assertRaises(AcceptanceFailure):
            _dispatch(events + [{"type": "message_update", "assistantMessageEvent": {"type": "error"}}])
        events[2]["toolCallId"] = "unrelated"
        with self.assertRaises(AcceptanceFailure):
            _dispatch(events)

    def test_acceptance_env_preserves_path_without_credentials(self):
        with sandbox() as s, mock.patch.dict(os.environ, {"TEST_CREDENTIAL": "secret"}):
            env = _acceptance_env(s)
            self.assertEqual(shutil.which("pi", path=env["PATH"]), str(s.wrapper))
            self.assertEqual(env["PATH"].split(os.pathsep, 1)[1], os.environ["PATH"])
            self.assertNotIn("TEST_CREDENTIAL", env)
            self.assertEqual(env["HOME"], str(s.home))

    def test_official_must_be_node(self):
        evidence = {"runtime": {"engine": "bun", "bun": True}}
        self.assertIn("official: expected node runtime", _entry_expectations(evidence, "official"))

    def test_worker_input_pins(self):
        with sandbox() as s, mock.patch.dict(os.environ, {}, clear=True):
            addon = s.tools / "fixture.node"
            _write(addon, "fixture")
            with self.assertRaises(AcceptanceBlocked):
                _verify_worker_inputs(s.install_root, addon)
            os.environ["PI_AOT_WORKERS_MANAGED_SHA256"] = support.tree_digest(s.install_root)
            os.environ["PI_AOT_WORKERS_NATIVE_ADDON_SHA256"] = sha256_file(addon)
            _verify_worker_inputs(s.install_root, addon)
            (s.install_root / "escape").symlink_to(addon)
            with self.assertRaises(AcceptanceBlocked):
                _verify_worker_inputs(s.install_root, addon)

    def test_native_fixture_setup(self):
        with sandbox() as s:
            _prepare_acceptance_fixtures(s)
            self.assertTrue((s.agent("a") / "extensions/workers-probe.js").is_file())
            with self.assertRaises(AcceptanceFailure):
                _new_provider_requests(s, 0)

    def test_matching_failures_are_not_parity(self):
        with sandbox() as s:
            original = _synthetic_evidence(s)
            for field, key, value in (
                ("workers", "imageResize", {"ok": True}),
                ("workers", "codemode", {"ok": True, "digest": None}),
                ("sdkIdentity", "aliasesAgree", False),
                ("sdkIdentity", "currentLoaded", False),
                ("sdkIdentity", "legacyLoaded", False),
                ("defaultExports", "named", None),
                ("entries", "override-global", "firedfired"),
            ):
                with self.subTest(field=field, key=key):
                    broken = copy.deepcopy(original)
                    broken[field][key] = value
                    self.assertTrue(compare_evidence(broken, broken))

    def test_parity(self):
        with sandbox() as s:
            official = _synthetic_evidence(s)
            candidate = _synthetic_evidence(s)
            self.assertEqual(compare_evidence(official, candidate), [])
            require_parity(official, candidate)
            self.assertTrue(official["workers"]["imageResize"]["ok"])
            self.assertTrue(official["workers"]["codemode"]["ok"])
            self.assertTrue(official["nativeBinding"]["ok"])
            self.assertEqual(official["streaming"][0]["text"], "fixture:stream")
            self.assertEqual(
                official["toolResponse"]["provider"]["text"],
                "fixture:tool_response",
            )
            self.assertEqual(official["network"]["remoteRequests"], [])

            broken = copy.deepcopy(candidate)
            broken["workers"]["imageResize"]["digest"] = "0" * 64
            with self.assertRaises(AssertionError):
                require_parity(official, broken)

            broken = copy.deepcopy(candidate)
            broken["workers"]["codemode"]["ok"] = False
            with self.assertRaises(AssertionError):
                require_parity(official, broken)

            broken = copy.deepcopy(candidate)
            broken["nativeBinding"]["fixture"] = "broken"
            with self.assertRaises(AssertionError):
                require_parity(official, broken)

            broken = copy.deepcopy(candidate)
            broken["streaming"] = broken["streaming"][:1]
            with self.assertRaises(AssertionError):
                require_parity(official, broken)

            broken = copy.deepcopy(candidate)
            broken["toolResponse"]["content"][0]["text"] = "broken"
            with self.assertRaises(AssertionError):
                require_parity(official, broken)

            broken = copy.deepcopy(candidate)
            broken["network"]["remoteRequests"] = ["https://remote.invalid/request"]
            with self.assertRaises(AssertionError):
                require_parity(official, broken)

            require_parity(official, candidate)


class WorkerPreflightTests(unittest.TestCase):
    def _tree(self, root):
        launcher = root / "pi-aot"
        _write(launcher, "#!/bin/sh\nexit 0\n", executable=True)
        adapter = root / "adapter" / "main.js"
        _write(adapter, "// synthetic adapter\n")
        bun = root / "bun"
        _write(bun, "#!/bin/sh\nexit 0\n", executable=True)
        managed = root / "managed"
        _write(managed / ".managed", "managed\n")
        _write(managed / "current-version", PI_VERSION + "\n")
        _write(managed / "bin" / "pi", "#!/bin/sh\nexit 0\n", executable=True)
        _write(
            managed
            / "releases"
            / PI_VERSION
            / "node_modules"
            / "@earendil-works"
            / "pi-coding-agent"
            / "package.json",
            "{}\n",
        )
        return launcher, adapter, bun, managed

    def _run(self, revision=VERIFIED_BUN_REVISION, status=0):
        def fake_run(*args, **kwargs):
            return SimpleNamespace(
                returncode=status, stdout=revision + "\n", stderr=""
            )

        return fake_run

    def test_preflight_positive(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            launcher, adapter, bun, managed = self._tree(root)
            digest = sha256_file(bun)
            with mock.patch.object(
                sys.modules[__name__],
                "VERIFIED_BUN_DIGESTS",
                frozenset({digest}),
            ):
                prereq = preflight(
                    launcher=launcher,
                    adapter=adapter,
                    bun=bun,
                    managed_root=managed,
                    expected_launcher_sha256=sha256_file(launcher),
                    run=self._run(),
                    system="Linux",
                    machine="x86_64",
                )
            self.assertEqual(prereq.launcher, launcher)
            self.assertEqual(prereq.adapter, adapter)
            self.assertEqual(prereq.bun, bun)
            self.assertEqual(prereq.bun_digest, digest)
            self.assertEqual(prereq.managed_root, managed)

    def test_preflight_negative(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            base = self._tree(root)
            digest = sha256_file(base[2])
            verifier = mock.patch.object(
                sys.modules[__name__],
                "VERIFIED_BUN_DIGESTS",
                frozenset({digest}),
            )
            with verifier:
                cases = []

                def missing_launcher():
                    return {
                        "launcher": root / "missing-launcher",
                        "adapter": base[1],
                        "bun": base[2],
                        "managed_root": base[3],
                        "run": self._run(),
                    }

                cases.append(("missing launcher", missing_launcher))

                def missing_adapter():
                    return {
                        "launcher": base[0],
                        "adapter": root / "missing-adapter" / "main.js",
                        "bun": base[2],
                        "managed_root": base[3],
                        "run": self._run(),
                    }

                cases.append(("missing adapter", missing_adapter))

                def bad_digest():
                    return {
                        "launcher": base[0],
                        "adapter": base[1],
                        "bun": base[2],
                        "managed_root": base[3],
                        "expected_launcher_sha256": "0" * 64,
                        "run": self._run(),
                    }

                cases.append(("bad launcher sha", bad_digest))

                def missing_bun():
                    return {
                        "launcher": base[0],
                        "adapter": base[1],
                        "bun": root / "missing-bun",
                        "managed_root": base[3],
                        "run": self._run(),
                    }

                cases.append(("missing bun", missing_bun))

                def wrong_platform():
                    return {
                        "launcher": base[0],
                        "adapter": base[1],
                        "bun": base[2],
                        "managed_root": base[3],
                        "run": self._run(),
                        "system": "Darwin",
                        "machine": "x86_64",
                    }

                cases.append(("wrong platform", wrong_platform))

                def wrong_version():
                    (base[3] / "current-version").write_text("1.9.0\n")
                    return {
                        "launcher": base[0],
                        "adapter": base[1],
                        "bun": base[2],
                        "managed_root": base[3],
                        "run": self._run(),
                    }

                cases.append(("wrong managed version", wrong_version))

                for name, factory in cases:
                    with self.subTest(case=name), self.assertRaises(AcceptanceBlocked):
                        preflight(**factory())

            with mock.patch.object(
                sys.modules[__name__],
                "VERIFIED_BUN_DIGESTS",
                frozenset({digest}),
            ):
                (base[3] / "current-version").write_text(PI_VERSION + "\n")
                with self.assertRaises(AcceptanceBlocked) as ctx:
                    preflight(
                        launcher=base[0],
                        adapter=base[1],
                        bun=base[2],
                        managed_root=base[3],
                        run=self._run(revision="1.5.0"),
                    )
                self.assertIn("revision", str(ctx.exception))
                with self.assertRaises(AcceptanceBlocked):
                    preflight(
                        launcher=base[0],
                        adapter=base[1],
                        bun=base[2],
                        managed_root=base[3],
                        run=self._run(status=7),
                    )
                with self.assertRaises(AcceptanceBlocked) as ctx:
                    preflight(
                        launcher=base[0],
                        adapter=base[1],
                        bun=base[2],
                        managed_root=base[3],
                        verified_bun_digests=frozenset({"0" * 64}),
                        run=self._run(),
                    )
                self.assertIn("unverified", str(ctx.exception))

    def test_preflight_environment_cleared(self):
        with tempfile.TemporaryDirectory() as tmp, mock.patch.dict(
            os.environ, {"HOME": tmp}, clear=True
        ), self.assertRaises(AcceptanceBlocked) as ctx:
            preflight(run=self._run())
        self.assertIn("prerequisite", str(ctx.exception))

    def test_native_entrypoint_blocked(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = {
                "HOME": tmp,
                "PATH": os.environ.get("PATH", ""),
                "LANG": "C",
                "LC_ALL": "C",
            }
            proc = subprocess.run(
                [sys.executable, str(ROOT / "tests" / "test_workers.py")],
                cwd=str(ROOT),
                env=env,
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("BLOCKED", proc.stderr)
            self.assertEqual(proc.returncode, BLOCKED_EXIT)

            with mock.patch.dict(os.environ, {"HOME": tmp}, clear=True):
                code = test_workers()
            self.assertEqual(code, BLOCKED_EXIT)


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Native Pi workers acceptance (requires verified host prerequisites)"
    )
    parser.add_argument("--launcher")
    parser.add_argument("--adapter")
    parser.add_argument("--bun")
    parser.add_argument("--managed-root")
    parser.add_argument("--launcher-sha256")
    parser.add_argument("--acceptance", action="store_true")
    args = parser.parse_args(argv)
    return test_workers(args)


if __name__ == "__main__":
    sys.exit(main())
