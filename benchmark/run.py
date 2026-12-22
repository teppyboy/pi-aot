"""Two-round warm benchmark runner for the pi-aot release gate.

The runner materializes the synthetic corpus fixture once per independent
round, prepares isolated node, core-aot and embedded-aot variants, records one
discarded warmup per variant plus ten randomized blocks per seed, writes all
raw rows before evaluating the gate, and renders the offline report. It never
installs, downloads, probes live extensions or creates qualification records.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import random
import re
import secrets
import shutil
import subprocess
import sys
from pathlib import Path
from typing import Any

if __package__ in (None, ""):
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from benchmark import fixture, gate, measure, report
from benchmark.gate import FIELDS, PHASES, VARIANTS
from benchmark.measure import METADATA_FIELDS
from benchmark.native import valid_version

PHASE = "warm"
ROUNDS = 2
BLOCKS = 10
RAW_ROWS = "raw.jsonl"
DIAGNOSTICS = "diagnostics.jsonl"
REPORT = "charts.html"
CONFIG_ENV = "PI_AOT_BENCH_CONFIG"
DEFAULT_TIMEOUT_MS = 30000
DEFAULT_PSS_DELAY_SECONDS = 8.0
SHA256 = re.compile(r"^[0-9a-f]{64}$")
META_SPEC_KEYS = (
    "target",
    "pi",
    "bun",
    "adapter",
    "artifact",
    "profileHash",
    "launcher",
)


def materialize(root: Path) -> str:
    return fixture.materialize(root)


def sample(variant: str, phase: str, root: Path) -> dict:
    return measure.sample(variant, phase, root)


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _private_dir(path: Path) -> None:
    path.mkdir(parents=True, exist_ok=True)
    if os.name == "posix":
        os.chmod(path, 0o700)


def _validate_command(value: Any, label: str) -> list[str]:
    if (
        not isinstance(value, list)
        or not value
        or not all(isinstance(part, str) and part for part in value)
    ):
        raise RuntimeError(f"{label} must be a non-empty list of strings")
    return list(value)


def _validate_env(value: Any, label: str) -> dict[str, str]:
    if not isinstance(value, dict) or not all(
        isinstance(key, str) and isinstance(item, str)
        for key, item in value.items()
    ):
        raise RuntimeError(f"{label} must map strings to strings")
    return dict(value)


def _optional_number(value: Any, label: str, minimum: float) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)) or value < minimum:
        raise RuntimeError(f"{label} must be a number >= {minimum:g}")
    return float(value)


def _load_benchmark_config() -> dict:
    raw = os.environ.get(CONFIG_ENV)
    if not raw:
        raise RuntimeError(
            "benchmark prerequisites unavailable: set "
            f"{CONFIG_ENV} to a variant configuration file"
        )
    try:
        config = json.loads(Path(raw).read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise RuntimeError(f"cannot read benchmark configuration: {exc}") from None
    if not isinstance(config, dict):
        raise RuntimeError("benchmark configuration must be a JSON object")
    return config


def _native_config(inputs: dict, root: Path, fixture_root: Path) -> dict:
    install = Path(inputs["upstream"])
    version = inputs["pi"]
    if not valid_version(version) or (install / "current-version").read_text().strip() != version:
        raise ValueError("managed Pi version changed after preparation")
    package = install / "releases" / version / "node_modules/@earendil-works/pi-coding-agent"
    cli = package / "dist/bundle/cli.js"
    # Rust resolves run through PATH. Only expose these two tools to the child.
    tools = root / "tools"
    _private_dir(tools)
    (tools / "pi").symlink_to(cli)
    (tools / "node").symlink_to(inputs["node"])
    args = ["--mode", "rpc", "--no-session", "--no-context-files", "--no-skills",
            "--offline", "--model", "local/deterministic"]
    variants = {}
    for name in VARIANTS:
        prefix = [inputs["node"], str(cli)] if name == "node" else [
            str(root / "variants" / name / "state/bin/pi")
        ]
        variants[name] = {
            "command": prefix + args,
            "artifact": inputs["artifact"] if name != "node" else None,
            "cwd": str(root / "variants" / name / "work"),
            "env": {"PATH": str(tools)},
        }
    return {
        **inputs, "target": "linux-x64", "pi": version, "install": str(install.resolve()),
        "profileHash": fixture.content_digest(fixture_root / "agent"), "variants": variants,
        "runId": "native-" + secrets.token_hex(16),
        "nodeSha256": _sha256_file(Path(inputs["node"])),
        "launcherSha256": _sha256_file(Path(inputs["launcher"])),
    }


def _setup_native(config: dict, env: dict, embedded: list[str]) -> tuple[Path, str]:
    digest = hashlib.sha256(b"pi-aot-profile-v1")
    for path in (config["install"], env["PI_CODING_AGENT_DIR"]):
        part = os.fsencode(Path(path).resolve())
        digest.update(len(part).to_bytes(8, "big") + part)
    profile = Path(env["PI_AOT_HOME"]) / "profiles" / digest.hexdigest()
    _private_dir(profile)
    compiler = {"path": config["compiler"], "revision": config["bun"], "digest": config["compilerSha256"]}
    (profile / "compiler.json").write_text(json.dumps(compiler))
    # Prevent setup from writing scheduler units even in the disposable home.
    (Path(env["XDG_CONFIG_HOME"]) / "systemd").touch()
    subprocess.run(
        [config["launcher"], "setup", "--upstream", config["install"]],
        cwd=env["PI_AOT_BENCH_WORK"], env=env, check=True, timeout=600,
    )
    active = profile / "active.json"
    if not active.is_file():
        raise RuntimeError("setup did not activate a generation; check interactive consent")
    try:
        current = json.loads(active.read_bytes())["current"]
        if not isinstance(current, str) or not SHA256.fullmatch(current):
            raise ValueError("no active native generation")
        directory = profile / "generations" / current
        manifest = json.loads((directory / ".pi-aot-generation.json").read_bytes())
        generation = manifest["generation"]
        if generation["id"] != current:
            raise ValueError("wrong generation id")
        candidate = generation["candidate"]
        snapshot = candidate["snapshot"]
        adapter = snapshot["adapter_version"]
        if adapter != config["adapter"] + "-direct.1":
            raise ValueError("unexpected direct adapter version")
        bundled = [str(Path(entry["source"]).resolve(strict=True))
                   for entry in snapshot["entries"] if entry["bundle"] is not None]
        if sorted(bundled) != sorted(embedded):
            raise ValueError("wrong active bundle selection")
        if candidate["snapshot"]["compiler"] != compiler:
            raise ValueError("active compiler differs from verified input")
        binary = Path(candidate["executable"]).resolve(strict=True)
        key = binary.relative_to(directory.resolve()).as_posix()
        if _sha256_file(binary) != generation["checksums"][key]:
            raise ValueError("wrong active executable checksum")
    except (OSError, ValueError, KeyError, TypeError) as exc:
        raise RuntimeError(f"invalid active native generation: {exc}") from exc
    subprocess.run(
        [config["launcher"], "shim", "install"], cwd=env["PI_AOT_BENCH_WORK"],
        env=env, check=True, timeout=60,
    )
    shim = Path(env["PI_AOT_HOME"]) / "bin/pi"
    if not shim.is_symlink() or shim.resolve(strict=True) != binary:
        raise RuntimeError("managed pi does not link to active executable")
    return binary, adapter


def build_variants(
    root: Path, fixture_root: Path, seed: int, round_no: int, native: dict | None = None
) -> dict[str, dict]:
    """Prepare isolated variant file trees and measure specs for one round.

    The real prerequisite is a JSON configuration named by
    ``PI_AOT_BENCH_CONFIG``. Each variant gets private HOME/XDG/state/cache/tmp
    directories. Core-aot records runtime exclusions for every global fixture
    entry and shares the launcher and compiler identity with embedded-aot.
    """
    config = (_load_benchmark_config() if native is None
              else _native_config(native, root, fixture_root))
    variants_config = config.get("variants")
    if not isinstance(variants_config, dict) or set(variants_config) != set(VARIANTS):
        raise RuntimeError(
            "benchmark configuration must define node, core-aot and embedded-aot"
        )
    for key in ("target", "pi", "bun", "adapter", "launcher", "compiler", "profileHash"):
        if not isinstance(config.get(key), str) or not config[key]:
            raise RuntimeError(f"benchmark configuration field {key} is required")
    artifact = config.get("artifact")
    if not isinstance(artifact, str) or not SHA256.fullmatch(artifact):
        raise RuntimeError("benchmark configuration artifact must be a SHA-256 digest")
    try:
        registration = json.loads((fixture_root / "registration.json").read_bytes())
    except (OSError, ValueError) as exc:
        raise RuntimeError(f"cannot read fixture registration: {exc}") from None
    adapter = config["adapter"]
    common_launcher = config["launcher"]
    common_compiler = config["compiler"]

    result: dict[str, dict] = {}
    for variant in VARIANTS:
        spec = variants_config[variant]
        if not isinstance(spec, dict):
            raise RuntimeError(f"variant configuration must be an object: {variant}")
        command = _validate_command(spec.get("command"), f"{variant} command")
        env = _validate_env(spec.get("env", {}), f"{variant} env")
        cwd = spec.get("cwd", str(fixture_root))
        if not isinstance(cwd, str) or not cwd:
            raise RuntimeError(f"{variant} cwd must be a non-empty string")
        timeout_ms = _optional_number(
            spec.get("timeoutMs", DEFAULT_TIMEOUT_MS), f"{variant} timeoutMs", 1
        )
        pss_delay = _optional_number(
            spec.get("pssDelaySeconds", DEFAULT_PSS_DELAY_SECONDS),
            f"{variant} pssDelaySeconds",
            0,
        )
        prepare = spec.get("prepare", [])
        if not isinstance(prepare, list):
            raise RuntimeError(f"{variant} prepare must be a list of commands")
        prepare_commands = [
            _validate_command(item, f"{variant} prepare command") for item in prepare
        ]

        launcher = spec.get("launcher", common_launcher)
        if variant == "node":
            launcher = spec.get("launcher", command[0])
        elif launcher != common_launcher or (native is None and command[0] != common_launcher):
            raise RuntimeError(
                "core-aot and embedded-aot must use the same launcher"
            )
        if not isinstance(launcher, str) or not launcher:
            raise RuntimeError(f"{variant} launcher must be a non-empty string")
        compiler = spec.get("compiler", common_compiler)
        if variant in ("core-aot", "embedded-aot") and compiler != common_compiler:
            raise RuntimeError(
                "core-aot and embedded-aot must use the same compiler"
            )
        if not isinstance(compiler, str) or not compiler:
            raise RuntimeError(f"{variant} compiler must be a non-empty string")

        base = root / "variants" / variant
        if base.exists() and any(base.iterdir()):
            raise RuntimeError(f"variant directory is not empty: {base}")
        for name in ("home", "home/config", "home/data", "state", "cache", "tmp", "work"):
            _private_dir(base / name)

        agent = shutil.copytree(fixture_root / "agent", base / "agent").resolve()
        global_entries = []
        for entry in registration["entries"]:
            path = (base / entry["source"]).resolve(strict=True)
            if not path.is_relative_to(agent) or not path.is_file() or entry["origin"] != "global":
                raise RuntimeError("invalid global fixture entry")
            global_entries.append(str(path))
        if not global_entries or len(set(global_entries)) != len(global_entries):
            raise RuntimeError("missing or duplicate global fixture entries")
        exclusions_path = base / "runtime-exclusions.json"
        exclusions = global_entries if variant == "core-aot" else []
        if variant == "core-aot":
            exclusions_path.write_text(
                json.dumps(
                    {"variant": variant, "entries": exclusions}, indent=2, sort_keys=True
                )
                + "\n",
                encoding="utf-8",
            )

        full_env = {key: value for key, value in env.items() if not key.startswith("PI_AOT_BENCH_")}
        full_env.update(
            {
                "HOME": str(base / "home"),
                "PI_CODING_AGENT_DIR": str(base / "agent"),
                "PI_AOT_HOME": str(base / "state"),
                "PI_SKIP_VERSION_CHECK": "1",
                "XDG_CONFIG_HOME": str(base / "home" / "config"),
                "XDG_DATA_HOME": str(base / "home" / "data"),
                "XDG_STATE_HOME": str(base / "state"),
                "XDG_CACHE_HOME": str(base / "cache"),
                "TMPDIR": str(base / "tmp"),
                "PI_AOT_BENCH_VARIANT": variant,
                "PI_AOT_BENCH_HOME": str(base / "home"),
                "PI_AOT_BENCH_STATE": str(base / "state"),
                "PI_AOT_BENCH_CACHE": str(base / "cache"),
                "PI_AOT_BENCH_TMP": str(base / "tmp"),
                "PI_AOT_BENCH_WORK": str(base / "work"),
                "PI_AOT_BENCH_FIXTURE": str(fixture_root),
                "PI_AOT_BENCH_ROUND": str(round_no),
                "PI_AOT_BENCH_SEED": str(seed),
            }
        )
        if variant == "core-aot":
            full_env["PI_AOT_BENCH_RUNTIME_EXCLUSIONS_FILE"] = str(exclusions_path)

        for prepare_command in prepare_commands:
            completed = subprocess.run(
                prepare_command,
                cwd=str(base / "work"),
                env=full_env,
                stdin=subprocess.DEVNULL,
                timeout=timeout_ms / 1000,
                capture_output=True,
                text=True,
            )
            if completed.returncode != 0:
                raise RuntimeError(
                    f"{variant} prepare command exited with code "
                    f"{completed.returncode}"
                )

        binary = spec.get("binary", command[0])
        if binary is not None and (not isinstance(binary, str) or not binary):
            raise RuntimeError(f"{variant} binary must be a non-empty string or null")
        if native is not None and variant != "node":
            executable, adapter = _setup_native(
                config, full_env, global_entries if variant == "embedded-aot" else []
            )
            binary = str(executable)
        explicit_artifact = spec.get("artifact")
        if variant == "embedded-aot":
            if explicit_artifact is not None and explicit_artifact != artifact:
                raise RuntimeError(
                    "embedded-aot artifact must equal the standalone artifact SHA-256"
                )
            variant_artifact = artifact
        elif explicit_artifact is not None:
            if not isinstance(explicit_artifact, str) or not explicit_artifact:
                raise RuntimeError(f"{variant} artifact must be a non-empty string")
            variant_artifact = explicit_artifact
        elif binary is not None and Path(binary).is_file():
            variant_artifact = _sha256_file(Path(binary))
        else:
            raise RuntimeError(f"{variant} binary is unavailable for artifact digest")

        result[variant] = {
            "command": command,
            "env": full_env,
            "cwd": cwd,
            "binary": binary,
            "timeoutMs": timeout_ms,
            "pssDelaySeconds": pss_delay,
            "target": config["target"],
            "pi": config["pi"],
            "bun": config["bun"],
            "adapter": config["adapter"],
            "artifact": variant_artifact,
            "profileHash": spec.get("profileHash", config["profileHash"]),
            "registration": {key: registration[key] for key in ("tools", "commands")},
            "embedded": global_entries if variant == "embedded-aot" else [],
            "launcher": launcher,
            "compiler": compiler,
            "runtimeExclusions": exclusions,
        }
        if native is not None:
            if binary is None:
                raise RuntimeError("missing native binary")
            result[variant]["runId"] = config["runId"]
            result[variant]["native"] = {
                **{key: config[key] for key in ("nodeSha256", "launcherSha256", "compilerSha256")},
                "executableSha256": _sha256_file(Path(binary)),
            }
    if native is not None:
        for spec in result.values():
            spec["adapter"] = adapter
    return result


def _validate_variants(variants: Any) -> dict[str, dict]:
    if not isinstance(variants, dict) or set(variants) != set(VARIANTS):
        raise RuntimeError(
            "runner must receive node, core-aot and embedded-aot variants"
        )
    checked: dict[str, dict] = {}
    for variant in VARIANTS:
        spec = variants[variant]
        if not isinstance(spec, dict):
            raise RuntimeError(f"variant spec must be an object: {variant}")
        _validate_command(spec.get("command"), f"{variant} command")
        _validate_env(spec.get("env"), f"{variant} env")
        for key in META_SPEC_KEYS:
            value = spec.get(key)
            if not isinstance(value, str) or not value:
                raise RuntimeError(f"{variant} spec field {key} is required")
        if variant == "embedded-aot" and not SHA256.fullmatch(spec["artifact"]):
            raise RuntimeError(
                "embedded-aot artifact must be a standalone artifact SHA-256"
            )
        binary = spec.get("binary")
        if binary is not None and (not isinstance(binary, str) or not binary):
            raise RuntimeError(f"{variant} binary must be a string or null")
        if "cwd" in spec and (not isinstance(spec["cwd"], str) or not spec["cwd"]):
            raise RuntimeError(f"{variant} cwd must be a non-empty string")
        _optional_number(
            spec.get("timeoutMs", DEFAULT_TIMEOUT_MS), f"{variant} timeoutMs", 1
        )
        _optional_number(
            spec.get("pssDelaySeconds", DEFAULT_PSS_DELAY_SECONDS),
            f"{variant} pssDelaySeconds",
            0,
        )
        checked[variant] = spec
    if checked["core-aot"]["launcher"] != checked["embedded-aot"]["launcher"]:
        raise RuntimeError("core-aot and embedded-aot must share one launcher")
    for variant in ("core-aot", "embedded-aot"):
        compiler = checked[variant].get("compiler")
        if not isinstance(compiler, str) or not compiler:
            raise RuntimeError(f"{variant} spec field compiler is required")
    if checked["core-aot"]["compiler"] != checked["embedded-aot"]["compiler"]:
        raise RuntimeError("core-aot and embedded-aot must share one compiler")
    return checked


def _sample_request(
    fixture_root: Path,
    fixture_hash: str,
    seed: int,
    round_no: int,
    block: int,
    warmup: bool,
    variant: str,
    spec: dict,
) -> tuple[dict, dict]:
    run_id = spec.get("runId", f"contract-round-{round_no}-seed-{seed}")
    metadata = {
        "runId": run_id,
        "seed": seed,
        "round": round_no,
        "block": block,
        "warmup": warmup,
        "target": spec["target"],
        "pi": spec["pi"],
        "bun": spec["bun"],
        "adapter": spec["adapter"],
        "artifact": spec["artifact"],
        "fixtureHash": fixture_hash,
        "profileHash": spec["profileHash"],
        "registrationHash": "unobserved",
        "launcher": spec["launcher"],
    }
    if set(metadata) != set(METADATA_FIELDS):
        raise RuntimeError("measure metadata does not match gate metadata fields")
    request = {
        "command": list(spec["command"]),
        "env": dict(spec["env"]),
        "cwd": spec.get("cwd", str(fixture_root)),
        "binary": spec.get("binary"),
        "timeoutMs": spec.get("timeoutMs", DEFAULT_TIMEOUT_MS),
        "pssDelaySeconds": spec.get(
            "pssDelaySeconds", DEFAULT_PSS_DELAY_SECONDS
        ),
        "metadata": metadata,
        "registration": spec.get("registration"),
        "embedded": spec.get("embedded"),
    }
    if "native" in spec:
        request["native"] = spec["native"]
    return request, metadata


def _error_row(metadata: dict, variant: str, error: str) -> dict:
    row = dict(metadata)
    row.update(
        {
            "variant": variant,
            "phase": PHASE,
            "rpcMs": None,
            "cpuMs": None,
            "peakRssBytes": None,
            "mainPssBytes": None,
            "treePssBytes": None,
            "binaryBytes": None,
            "phaseMs": None,
            "error": error,
        }
    )
    return row


def _measure_launch(
    round_root: Path,
    fixture_root: Path,
    fixture_hash: str,
    seed: int,
    round_no: int,
    block: int,
    warmup: bool,
    variant: str,
    spec: dict,
) -> tuple[dict, float]:
    request, metadata = _sample_request(
        fixture_root, fixture_hash, seed, round_no, block, warmup, variant, spec
    )
    label = f"warmup-{variant}" if warmup else f"block-{block:02d}-{variant}"
    sample_root = round_root / "samples" / label
    if sample_root.exists() and any(sample_root.iterdir()):
        raise RuntimeError(f"sample root is not empty: {sample_root}")
    _private_dir(sample_root)
    (sample_root / "measure.json").write_text(
        json.dumps(request, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    try:
        row = sample(variant, PHASE, sample_root)
        if variant != "node" and row["error"] is None:
            selected = (row["native"]["executableSha256"] if "native" in spec else
                        json.loads((sample_root / "launch.json").read_bytes())["artifact"])
            if spec.setdefault("selectedArtifact", selected) != selected:
                raise ValueError("selected executable changed within prepared variant")
    except Exception as exc:
        row = _error_row(metadata, variant, f"sample failed: {exc}")
    expected = FIELDS | {"native"} if "native" in spec and row.get("error") is None else FIELDS
    if not isinstance(row, dict) or set(row) != expected:
        raise RuntimeError(f"sample returned an invalid row for {variant}")
    return row, request["pssDelaySeconds"]


def _write_rows(path: Path, rows: list[dict]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8") as stream:
        for row in rows:
            stream.write(json.dumps(row, sort_keys=True) + "\n")
        stream.flush()
        os.fsync(stream.fileno())


def _valid_row(row: Any) -> bool:
    if not isinstance(row, dict) or set(row) - {"native"} != set(FIELDS):
        return False
    for key in gate.TEXT_FIELDS:
        if not isinstance(row[key], str) or not row[key]:
            return False
    if not isinstance(row["phase"], str) or row["phase"] not in PHASES:
        return False
    if row["variant"] not in VARIANTS:
        return False
    for key in gate.METRIC_FIELDS:
        value = row[key]
        if value is not None and (
            isinstance(value, bool)
            or not isinstance(value, (int, float))
            or value < 0
            or value >= 2**63
        ):
            return False
    return row["error"] is None or isinstance(row["error"], str)


def _pss_diagnostics(
    observed: list[tuple[dict, float]],
) -> list[dict]:
    notes = []
    for row, delay_seconds in observed:
        missing = [
            metric
            for metric in ("mainPssBytes", "treePssBytes")
            if row.get(metric) is None
        ]
        if not missing:
            continue
        rpc_ms = row.get("rpcMs")
        if sys.platform != "linux":
            reason = "PSS unavailable on this platform"
        elif (
            isinstance(rpc_ms, (int, float))
            and not isinstance(rpc_ms, bool)
            and rpc_ms >= delay_seconds * 1000.0
        ):
            reason = "late PSS unavailable on slow RPC"
        else:
            reason = "PSS unavailable"
        note = {
            "runId": row["runId"],
            "seed": row["seed"],
            "round": row["round"],
            "variant": row["variant"],
            "block": row["block"],
            "warmup": row["warmup"],
            "phase": row["phase"],
            "missing": missing,
            "reason": reason,
        }
        notes.append(note)
        print(
            f"pi-aot benchmark: {note['reason']}: round {note['round']} "
            f"variant {note['variant']} block {note['block']} "
            f"warmup {note['warmup']} missing {', '.join(missing)}",
            file=sys.stderr,
        )
    return notes


def run(root: Path, seeds: tuple[int, int], native: Path | None = None) -> int:
    if native is not None and CONFIG_ENV in os.environ:
        print(f"--native cannot be combined with {CONFIG_ENV}", file=sys.stderr)
        return 2
    label = "native" if native is not None else "contract"
    root = Path(root)
    if (
        not isinstance(seeds, tuple)
        or len(seeds) != ROUNDS
        or any(isinstance(seed, bool) or not isinstance(seed, int) for seed in seeds)
        or seeds[0] == seeds[1]
    ):
        print(
            "benchmark seeds must be two distinct integers",
            file=sys.stderr,
        )
        return 2
    try:
        root = root.absolute()
        if root.is_symlink() or (root.exists() and any(root.iterdir())):
            print("benchmark root must be empty and not a symlink", file=sys.stderr)
            return 1
        _private_dir(root)
    except OSError as exc:
        print(f"cannot create benchmark root: {exc}", file=sys.stderr)
        return 1

    observed: list[tuple[dict, float]] = []
    try:
        options = {}
        if native is not None:
            from benchmark.native import prepare
            options["native"] = prepare(native, root)
        for round_no, seed in enumerate(seeds, start=1):
            round_root = root / f"round-{round_no}"
            if round_root.exists() and any(round_root.iterdir()):
                raise RuntimeError(f"round root is not empty: {round_root}")
            _private_dir(round_root)
            fixture_root = round_root / "fixture"
            fixture_hash = materialize(fixture_root)
            if not isinstance(fixture_hash, str) or not fixture_hash:
                raise RuntimeError("fixture materialize did not return a digest")
            variants = _validate_variants(
                build_variants(round_root, fixture_root, seed, round_no, **options)
            )
            random_order = random.Random(seed)
            warmup_order = list(VARIANTS)
            random_order.shuffle(warmup_order)
            for variant in warmup_order:
                row, delay = _measure_launch(
                    round_root,
                    fixture_root,
                    fixture_hash,
                    seed,
                    round_no,
                    0,
                    True,
                    variant,
                    variants[variant],
                )
                observed.append((row, delay))
            for block in range(1, BLOCKS + 1):
                order = list(VARIANTS)
                random_order.shuffle(order)
                for variant in order:
                    row, delay = _measure_launch(
                        round_root,
                        fixture_root,
                        fixture_hash,
                        seed,
                        round_no,
                        block,
                        False,
                        variant,
                        variants[variant],
                    )
                    observed.append((row, delay))
    except Exception as exc:
        _write_rows(root / RAW_ROWS, [row for row, _ in observed])
        print(f"benchmark runner failed: {exc}", file=sys.stderr)
        return 1

    rows = [row for row, _ in observed]
    _write_rows(root / RAW_ROWS, rows)
    notes = _pss_diagnostics(observed)
    if notes:
        diagnostics = root / DIAGNOSTICS
        with diagnostics.open("w", encoding="utf-8") as stream:
            for note in notes:
                stream.write(json.dumps(note, sort_keys=True) + "\n")

    if not all(_valid_row(row) for row in rows):
        print(
            "benchmark runner: raw rows failed schema validation; report not rendered",
            file=sys.stderr,
        )
        return 1
    try:
        passed = bool(gate.evaluate(rows) if native is not None else gate.evaluate_contract(rows))
    except Exception:
        passed = False
    try:
        report.render(rows, root / REPORT)
    except Exception as exc:
        print(f"benchmark report failed: {exc}", file=sys.stderr)
        return 1
    if not passed:
        print(
            f"benchmark {label} gate: FAIL (raw rows preserved at {root / RAW_ROWS})",
            file=sys.stderr,
        )
        return 1
    print(f"benchmark {label} gate: PASS ({root / REPORT})")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Run the pi-aot benchmark rounds")
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument(
        "--seeds",
        nargs=2,
        type=int,
        required=True,
        metavar=("ROUND1", "ROUND2"),
    )
    parser.add_argument("--native", type=Path, metavar="CONFIG")
    args = parser.parse_args(argv)
    return run(args.root, (args.seeds[0], args.seeds[1]), args.native)


if __name__ == "__main__":
    raise SystemExit(main())
