"""Isolated single-sample measurement for the benchmark runner.

Runner contract:
- For each sample the runner creates a fresh private root and writes
  ``root/measure.json`` containing ``command`` (or ``stages``), a complete
  ``env`` mapping (never merged with the parent environment), optional
  ``cwd``, ``binary``, ``timeoutMs``, ``pssDelaySeconds`` and ``metadata``.
- ``metadata`` must contain exactly the non-measured gate row fields:
  runId, seed, round, block, warmup, target, pi, bun, adapter, artifact,
  fixtureHash, profileHash, registrationHash and launcher.
- ``sample(variant, phase, root)`` reads that spec, measures the sample and
  returns a complete row matching ``benchmark.gate.FIELDS`` exactly. The
  runner merges the sample into the row with ``row = sample(variant, phase,
  root)`` (the returned dict already combines the spec metadata with the
  measured metrics and variant/phase); it must not add or drop keys.
- Metrics that cannot be collected on the current platform are present with
  the value ``None`` and are defined in ``PLATFORM_DEFINITIONS``. Measurement
  failures and timeouts are reported in ``error`` and always leave no
  surviving child process tree.
"""

from __future__ import annotations

import contextlib
import hashlib
import json
import os
import queue
import re
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Any

from benchmark.gate import FIELDS, METRIC_FIELDS, PHASES, VARIANTS

SPEC_NAME = "measure.json"
GET_STATE_ID = "measure-get-state"
DEFAULT_TIMEOUT_MS = 30000
PSS_DELAY_SECONDS = 8.0
POLL_SECONDS = 0.02

METADATA_FIELDS = frozenset(FIELDS) - frozenset(METRIC_FIELDS) - {
    "variant",
    "phase",
    "error",
}

PLATFORM_DEFINITIONS = {
    "rpcMs": (
        "monotonic milliseconds from spawn of the variant command to the "
        "first stdout JSON line matching the get_state request id, response "
        "type, command and success=true; stderr is never read as a response"
    ),
    "cpuMs": (
        "sum of user and system CPU time from wait4 rusage for the measured "
        "stage and launch process trees in milliseconds"
    ),
    "peakRssBytes": (
        "maximum of polled sum of process-tree VmRSS and Linux wait4 "
        "ru_maxrss (KiB converted to bytes) for the measured trees"
    ),
    "mainPssBytes": (
        "main process Pss from /proc/<pid>/smaps_rollup at spawn+8 s "
        "(pssDelaySeconds) on Linux; null when the process has already exited "
        "or PSS is unavailable"
    ),
    "treePssBytes": (
        "sum of Pss over the live process tree at spawn+8 s "
        "(pssDelaySeconds) on Linux; null when no tree process is alive or "
        "PSS is unavailable"
    ),
    "binaryBytes": (
        "st_size of the spec binary path in bytes; null when no readable "
        "binary path was supplied"
    ),
    "phaseMs": (
        "total monotonic wall milliseconds of the spec build stages, or "
        "rpcMs when only a launch command is supplied"
    ),
}


def _load_spec(root: Path) -> dict:
    request = json.loads((root / SPEC_NAME).read_text(encoding="utf-8"))
    if not isinstance(request, dict):
        raise ValueError("measure spec must be a JSON object")

    metadata = request.get("metadata")
    if not isinstance(metadata, dict) or set(metadata) != set(METADATA_FIELDS):
        raise ValueError(
            "measure metadata must contain exactly the non-measured gate fields"
        )

    env = request.get("env")
    if not isinstance(env, dict) or not all(
        isinstance(key, str) and isinstance(value, str) for key, value in env.items()
    ):
        raise ValueError("measure env must map strings to strings")

    command = request.get("command")
    if command is not None:
        _validate_command(command, "command")

    stages = request.get("stages", [])
    if not isinstance(stages, list):
        raise ValueError("measure stages must be a list")
    parsed_stages = []
    for stage in stages:
        if not isinstance(stage, dict):
            raise ValueError("each measure stage must be an object")
        _validate_command(stage.get("command"), "stage command")
        stage_env = stage.get("env", env)
        if not isinstance(stage_env, dict) or not all(
            isinstance(key, str) and isinstance(value, str)
            for key, value in stage_env.items()
        ):
            raise ValueError("stage env must map strings to strings")
        name = stage.get("name", "stage")
        if not isinstance(name, str) or not name:
            raise ValueError("stage name must be a non-empty string")
        parsed_stages.append(
            {"name": name, "command": list(stage["command"]), "env": stage_env}
        )
    if command is None and not parsed_stages:
        raise ValueError("measure spec needs a command or at least one stage")

    timeout_ms = request.get("timeoutMs", DEFAULT_TIMEOUT_MS)
    if (
        isinstance(timeout_ms, bool)
        or not isinstance(timeout_ms, (int, float))
        or timeout_ms <= 0
    ):
        raise ValueError("timeoutMs must be a positive number")
    pss_delay = request.get("pssDelaySeconds", PSS_DELAY_SECONDS)
    if (
        isinstance(pss_delay, bool)
        or not isinstance(pss_delay, (int, float))
        or pss_delay < 0
    ):
        raise ValueError("pssDelaySeconds must be a non-negative number")

    cwd = request.get("cwd", str(root))
    if not isinstance(cwd, str) or not cwd:
        raise ValueError("cwd must be a non-empty string")
    binary = request.get("binary")
    if binary is not None and (not isinstance(binary, str) or not binary):
        raise ValueError("binary must be a non-empty string")

    return {
        "command": list(command) if command is not None else None,
        "env": env,
        "stages": parsed_stages,
        "timeoutMs": float(timeout_ms),
        "pssDelaySeconds": float(pss_delay),
        "cwd": cwd,
        "binary": binary,
        "metadata": metadata,
        "registration": request.get("registration"),
        "embedded": request.get("embedded"),
        "native": request.get("native"),
    }


def _validate_command(command: object, label: str) -> None:
    if (
        not isinstance(command, list)
        or not command
        or not all(isinstance(part, str) and part for part in command)
    ):
        raise ValueError(f"{label} must be a non-empty list of strings")


def _spawn(command: list[str], env: dict[str, str], cwd: str, rpc: bool):
    return subprocess.Popen(
        command,
        cwd=cwd,
        env=env,
        stdin=subprocess.PIPE if rpc else subprocess.DEVNULL,
        stdout=subprocess.PIPE if rpc else subprocess.DEVNULL,
        stderr=subprocess.PIPE if rpc and 'PI_AOT_BENCH_REGISTRATION_FILE' in env else subprocess.DEVNULL,
        start_new_session=(os.name == "posix"),
        close_fds=True,
        bufsize=0,
    )


def _read_output(stream, lines: queue.Queue | None, failed: threading.Event) -> None:
    try:
        while True:
            raw = stream.readline()
            if not raw:
                break
            if lines is None:
                if b'Failed to load extension' in raw:
                    failed.set()
                continue
            timestamp = time.monotonic()
            if b'extension_error' in raw:
                with contextlib.suppress(ValueError):
                    event = json.loads(raw)
                    if isinstance(event, dict) and event.get('type') == 'extension_error':
                        failed.set()
            lines.put((timestamp, raw))
    except (OSError, ValueError):
        pass


def _match_reply(raw: bytes) -> bool:
    try:
        value = json.loads(raw)
    except (ValueError, UnicodeDecodeError):
        return False
    return (
        isinstance(value, dict)
        and value.get("type") == "response"
        and value.get("command") == "get_state"
        and value.get("id") == GET_STATE_ID
        and value.get("success") is True
    )


def _poll_wait(proc):
    try:
        wpid, status, rusage = os.wait4(proc.pid, os.WNOHANG)
    except ChildProcessError:
        if proc.returncode is None:
            proc.returncode = -1
        return True, None
    if wpid == proc.pid:
        proc.returncode = os.waitstatus_to_exitcode(status)
        return True, rusage
    return False, None


def _kill_group(proc, sig: int) -> None:
    if os.name == "posix":
        with contextlib.suppress(ProcessLookupError, PermissionError, OSError):
            os.killpg(proc.pid, sig)
    else:
        with contextlib.suppress(OSError):
            proc.kill()


def _reap(proc, rusage):
    _kill_group(proc, signal.SIGTERM)
    deadline = time.monotonic() + 1.0
    while time.monotonic() < deadline:
        waited, got = _poll_wait(proc)
        if waited:
            # The launcher may exit while descendants ignore SIGTERM.
            _kill_group(proc, signal.SIGKILL)
            return got if got is not None else rusage
        time.sleep(0.01)
    _kill_group(proc, signal.SIGKILL)
    try:
        _, status, reason = os.wait4(proc.pid, 0)
    except ChildProcessError:
        return rusage
    proc.returncode = os.waitstatus_to_exitcode(status)
    return reason


def _finalize_process_metrics(
    result: dict[str, Any], rusage: Any, polled_peak: int | None
) -> None:
    if rusage is not None:
        result["cpuMs"] = max(
            0.0, (rusage.ru_utime + rusage.ru_stime) * 1000.0
        )
        if sys.platform == "linux":
            wait_peak = int(rusage.ru_maxrss) * 1024
            polled_peak = (
                wait_peak if polled_peak is None else max(polled_peak, wait_peak)
            )
    if polled_peak is not None:
        result["peakRssBytes"] = int(polled_peak)


def _tree_pids(root_pid: int) -> set[int]:
    seen = {root_pid}
    stack = [root_pid]
    while stack:
        pid = stack.pop()
        task_dir = f"/proc/{pid}/task"
        try:
            tids = os.listdir(task_dir)
        except OSError:
            continue
        for tid in tids:
            try:
                with open(
                    f"{task_dir}/{tid}/children", encoding="ascii"
                ) as stream:
                    text = stream.read()
            except OSError:
                continue
            for token in text.split():
                if token.isdigit():
                    child = int(token)
                    if child not in seen:
                        seen.add(child)
                        stack.append(child)
    return seen


def _read_status_bytes(pid: int, field: str) -> int | None:
    try:
        with open(f"/proc/{pid}/status", encoding="ascii") as stream:
            for line in stream:
                if line.startswith(field + ":"):
                    return int(line.split()[1]) * 1024
    except (OSError, ValueError, IndexError):
        return None
    return None


def _tree_rss(pid: int) -> int | None:
    total = 0
    found = False
    for entry in _tree_pids(pid):
        value = _read_status_bytes(entry, "VmRSS")
        if value is not None:
            total += value
            found = True
    return total if found else None


def _read_pss(pid: int) -> int | None:
    try:
        with open(f"/proc/{pid}/smaps_rollup", encoding="ascii") as stream:
            for line in stream:
                if line.startswith("Pss:"):
                    return int(line.split()[1]) * 1024
    except (OSError, ValueError, IndexError):
        return None
    return None


def _sample_pss(pid: int) -> tuple[int | None, int | None]:
    main = _read_pss(pid)
    total = None
    for entry in _tree_pids(pid):
        value = main if entry == pid else _read_pss(entry)
        if value is not None:
            total = value if total is None else total + value
    return main, total


def _native_digest(pid, writer, binary, env):
    for key in ("PI_AOT_BENCH_FALLBACK_FILE", "PI_AOT_BENCH_LAUNCH_FILE"):
        if key in env and os.path.lexists(env[key]):
            raise ValueError("native launch used manager fallback")
    exe = Path(f"/proc/{pid}/exe")
    if writer != pid or not exe.samefile(binary):
        raise ValueError("registration did not come from the prepared root process")
    with exe.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def _observe_registration(stdin, lines, deadline, env, expected, embedded, pid, native_binary):
    launch = {"embedded": []}
    loaded = []
    registration = json.loads(Path(env["PI_AOT_BENCH_REGISTRATION_FILE"]).read_bytes())
    if native_binary is not None:
        launch = {"artifact": _native_digest(pid, registration["pid"], native_binary, env),
                  "embedded": embedded}
    elif "PI_AOT_BENCH_LAUNCH_FILE" in env:
        launch = json.loads(Path(env["PI_AOT_BENCH_LAUNCH_FILE"]).read_bytes())
        if (not isinstance(launch, dict) or launch.get("mode") != "aot"
                or not isinstance(launch.get("artifact"), str)
                or not re.fullmatch(r"[a-f0-9]{64}", launch["artifact"])
                or not isinstance(launch.get("embedded"), list)
                or sorted(launch["embedded"]) != sorted(embedded)):
            raise ValueError("wrong accelerated launch selection")
    if "PI_AOT_BENCH_DISPATCH_FILE" in env:
        dispatch = Path(env["PI_AOT_BENCH_DISPATCH_FILE"])
        try:
            loaded = [json.loads(line) for line in dispatch.read_text().splitlines()]
        except FileNotFoundError:
            loaded = []
        if sorted(loaded) != sorted(embedded):
            raise ValueError("wrong embedded factory dispatch")
    tools = registration["tools"]
    stdin.write(b'{"id":"measure-commands","type":"get_commands"}\n')
    stdin.flush()
    while time.monotonic() < deadline:
        try:
            _, raw = lines.get(timeout=max(0, deadline - time.monotonic()))
        except queue.Empty:
            break
        try:
            reply = json.loads(raw)
        except ValueError:
            continue
        if not isinstance(reply, dict) or reply.get("id") != "measure-commands":
            continue
        if (reply.get("type") != "response" or reply.get("command") != "get_commands"
                or reply.get("success") is not True):
            raise ValueError("invalid get_commands reply")
        data = reply.get("data")
        commands = data.get("commands") if isinstance(data, dict) else None
        if not isinstance(commands, list) or not all(isinstance(item, dict) for item in commands):
            raise ValueError("invalid commands")
        extensions = {item["name"] for item in commands if item.get("source") == "extension"}
        if not set(expected["commands"]).issubset(extensions):
            raise ValueError("missing fixture extension commands")
        observed = {"tools": tools, "commands": [item["name"] for item in commands]}
        for key, names in observed.items():
            if (not isinstance(names, list) or not all(isinstance(n, str) and n for n in names)
                    or len(set(names)) != len(names) or not set(expected[key]).issubset(names)):
                raise ValueError(f"invalid or missing fixture {key}")
        digest = hashlib.sha256(json.dumps(observed, sort_keys=True).encode()).hexdigest()
        return digest, {**observed, "embedded": launch["embedded"], "dispatched": loaded}, launch.get("artifact")
    raise ValueError("get_commands timeout")


def _run_launch(
    command: list[str],
    env: dict[str, str],
    cwd: str,
    deadline: float,
    timeout_seconds: float,
    pss_delay: float,
    registration: dict | None,
    embedded: list[str] | None,
    native_binary: str | None,
) -> dict:
    result: dict[str, Any] = {
        "rpcMs": None,
        "cpuMs": None,
        "peakRssBytes": None,
        "mainPssBytes": None,
        "treePssBytes": None,
        "error": None,
    }
    start = time.monotonic()
    pss_target = start + pss_delay
    try:
        proc = _spawn(command, env, cwd, rpc=True)
    except OSError as exc:
        result["error"] = f"spawn failed: {exc}"
        return result
    stdin = proc.stdin
    stdout = proc.stdout
    assert stdin is not None and stdout is not None
    lines: queue.Queue = queue.Queue()
    failed = threading.Event()
    thread = threading.Thread(target=_read_output, args=(stdout, lines, failed), daemon=True)
    thread.start()
    diagnostics = None
    if proc.stderr is not None:
        diagnostics = threading.Thread(target=_read_output, args=(proc.stderr, None, failed), daemon=True)
        diagnostics.start()
    waited = False
    rusage = None
    reply_at = None
    polled_peak = None
    pss_sampled = False
    try:
        payload = (
            json.dumps({"id": GET_STATE_ID, "type": "get_state"}) + "\n"
        ).encode("utf-8")
        try:
            stdin.write(payload)
            stdin.flush()
        except (BrokenPipeError, OSError):
            pass
        while True:
            now = time.monotonic()
            while True:
                try:
                    timestamp, raw = lines.get_nowait()
                except queue.Empty:
                    break
                if reply_at is None and _match_reply(raw):
                    reply_at = timestamp
            rss = _tree_rss(proc.pid)
            if rss is not None:
                polled_peak = rss if polled_peak is None else max(polled_peak, rss)
            if not waited:
                waited, rusage = _poll_wait(proc)
            if waited:
                thread.join(timeout=0.2)
                while True:
                    try:
                        timestamp, raw = lines.get_nowait()
                    except queue.Empty:
                        break
                    if reply_at is None and _match_reply(raw):
                        reply_at = timestamp
                break
            if now >= deadline:
                result["error"] = f"timeout after {timeout_seconds:g}s"
                break
            if reply_at is not None and not pss_sampled and now >= pss_target:
                pss_sampled = True
                result["mainPssBytes"], result["treePssBytes"] = _sample_pss(proc.pid)
                break
            if reply_at is None:
                try:
                    timestamp, raw = lines.get(
                        timeout=min(0.01, max(0.0, deadline - now))
                    )
                    if _match_reply(raw):
                        reply_at = timestamp
                except queue.Empty:
                    pass
            else:
                time.sleep(
                    min(
                        POLL_SECONDS,
                        max(0.0, pss_target - now),
                        max(0.0, deadline - now),
                    )
                )
        if reply_at is not None:
            result["rpcMs"] = max(0.0, (reply_at - start) * 1000.0)
            if registration is not None and result["error"] is None:
                try:
                    result["registrationHash"], result["observed"], result["selected"] = _observe_registration(
                        stdin, lines, deadline, env, registration, embedded, proc.pid, native_binary
                    )
                except (OSError, ValueError, TypeError, KeyError) as exc:
                    result["error"] = f"launch or registration evidence failed: {exc}"
        elif result["error"] is None:
            result["error"] = "no matching get_state reply"
    finally:
        with contextlib.suppress(OSError):
            stdin.close()
        if not waited:
            rusage = _reap(proc, rusage)
        else:
            _kill_group(proc, signal.SIGKILL)
        thread.join(timeout=0.5)
        with contextlib.suppress(OSError):
            stdout.close()
        if diagnostics is not None and proc.stderr is not None:
            diagnostics.join(timeout=0.5)
            proc.stderr.close()
            if failed.is_set() or diagnostics.is_alive() or thread.is_alive():
                result["error"] = "extension startup failed or diagnostics incomplete"
    _finalize_process_metrics(result, rusage, polled_peak)
    return result


def _run_stage(
    command: list[str],
    env: dict[str, str],
    cwd: str,
    deadline: float,
    timeout_seconds: float,
    pss_delay: float,
) -> dict:
    result: dict[str, Any] = {
        "wallMs": None,
        "cpuMs": None,
        "peakRssBytes": None,
        "mainPssBytes": None,
        "treePssBytes": None,
        "error": None,
    }
    start = time.monotonic()
    pss_target = start + pss_delay
    try:
        proc = _spawn(command, env, cwd, rpc=False)
    except OSError as exc:
        result["wallMs"] = 0.0
        result["error"] = f"spawn failed: {exc}"
        return result
    waited = False
    rusage = None
    polled_peak = None
    pss_sampled = False
    end = None
    try:
        while True:
            now = time.monotonic()
            rss = _tree_rss(proc.pid)
            if rss is not None:
                polled_peak = rss if polled_peak is None else max(polled_peak, rss)
            if not waited:
                waited, rusage = _poll_wait(proc)
            if waited:
                end = time.monotonic()
                if proc.returncode not in (0, None):
                    result["error"] = f"stage exited with code {proc.returncode}"
                break
            if not pss_sampled and now >= pss_target:
                pss_sampled = True
                result["mainPssBytes"], result["treePssBytes"] = _sample_pss(proc.pid)
            if now >= deadline:
                end = now
                result["error"] = f"timeout after {timeout_seconds:g}s"
                break
            time.sleep(POLL_SECONDS)
        result["wallMs"] = max(0.0, (end - start) * 1000.0)
    finally:
        if not waited:
            rusage = _reap(proc, rusage)
        else:
            _kill_group(proc, signal.SIGKILL)
    _finalize_process_metrics(result, rusage, polled_peak)
    return result


def sample(variant: str, phase: str, root: Path) -> dict:
    if variant not in VARIANTS:
        raise ValueError(f"unknown measure variant: {variant!r}")
    if phase not in PHASES:
        raise ValueError(f"unknown measure phase: {phase!r}")
    root = Path(root)
    spec = _load_spec(root)
    timeout_seconds = spec["timeoutMs"] / 1000.0
    deadline = time.monotonic() + timeout_seconds
    pss_delay = spec["pssDelaySeconds"]

    binary_bytes = None
    if spec["binary"] is not None:
        path = Path(spec["binary"])
        if not path.is_absolute():
            path = root / path
        with contextlib.suppress(OSError):
            if path.is_file():
                binary_bytes = path.stat().st_size

    error: str | None = None
    cpu_values: list[float] = []
    peaks: list[int] = []
    stage_main_pss: int | None = None
    stage_tree_pss: int | None = None
    phase_ms: float | None = None

    if spec["stages"]:
        total_wall = 0.0
        for stage in spec["stages"]:
            outcome = _run_stage(
                stage["command"],
                stage["env"],
                spec["cwd"],
                deadline,
                timeout_seconds,
                pss_delay,
            )
            total_wall += outcome["wallMs"] or 0.0
            if outcome["cpuMs"] is not None:
                cpu_values.append(outcome["cpuMs"])
            if outcome["peakRssBytes"] is not None:
                peaks.append(outcome["peakRssBytes"])
            if outcome["mainPssBytes"] is not None:
                stage_main_pss = (
                    outcome["mainPssBytes"]
                    if stage_main_pss is None
                    else max(stage_main_pss, outcome["mainPssBytes"])
                )
            if outcome["treePssBytes"] is not None:
                stage_tree_pss = (
                    outcome["treePssBytes"]
                    if stage_tree_pss is None
                    else max(stage_tree_pss, outcome["treePssBytes"])
                )
            if outcome["error"] is not None:
                error = outcome["error"]
                break
        phase_ms = total_wall

    launch = None
    if spec["command"] is not None and not (spec["stages"] and error is not None):
        if spec["registration"] is not None or variant != "node":
            if not isinstance(spec["registration"], dict):
                raise ValueError("missing expected registrations")
            files = {"PI_AOT_BENCH_REGISTRATION_FILE": "registration.json"}
            if spec["native"] is not None:
                spec["env"]["PI_AOT_BENCH_NATIVE"] = "1"
                if not spec["binary"]:
                    raise ValueError("missing prepared executable")
                if variant != "node":
                    files["PI_AOT_BENCH_FALLBACK_FILE"] = "fallback"
                    shim = Path(spec["env"]["PI_AOT_HOME"]) / "bin/pi"
                    if (spec["command"][0] != str(shim) or not shim.is_symlink()
                            or shim.resolve(strict=True) != Path(spec["binary"])):
                        raise ValueError("wrong managed pi link")
            if variant != "node":
                entries = spec["embedded"]
                if not isinstance(entries, list) or bool(entries) != (variant == "embedded-aot"):
                    raise ValueError("invalid expected embedded set")
                files["PI_AOT_BENCH_LAUNCH_FILE"] = "launch.json"
                files["PI_AOT_BENCH_DISPATCH_FILE"] = "dispatch.jsonl"
            for key, name in files.items():
                evidence = root.resolve() / name
                if evidence.exists() or evidence.is_symlink():
                    raise ValueError("stale benchmark evidence")
                spec["env"][key] = str(evidence)
        launch = _run_launch(
            spec["command"],
            spec["env"],
            spec["cwd"],
            deadline,
            timeout_seconds,
            pss_delay,
            spec["registration"],
            spec["embedded"],
            spec["binary"] if spec["native"] is not None else None,
        )
        if "registrationHash" in launch:
            spec["metadata"]["registrationHash"] = launch["registrationHash"]
        if launch["cpuMs"] is not None:
            cpu_values.append(launch["cpuMs"])
        if launch["peakRssBytes"] is not None:
            peaks.append(launch["peakRssBytes"])
        if error is None and launch["error"] is not None:
            error = launch["error"]

    rpc_ms = launch["rpcMs"] if launch is not None else None
    if phase_ms is None:
        phase_ms = rpc_ms
    if spec["command"] is not None:
        main_pss = launch["mainPssBytes"] if launch is not None else None
        tree_pss = launch["treePssBytes"] if launch is not None else None
    else:
        main_pss = stage_main_pss
        tree_pss = stage_tree_pss

    row = dict(spec["metadata"])
    row.update(
        {
            "variant": variant,
            "phase": phase,
            "rpcMs": rpc_ms,
            "cpuMs": sum(cpu_values) if cpu_values else None,
            "peakRssBytes": max(peaks) if peaks else None,
            "mainPssBytes": main_pss,
            "treePssBytes": tree_pss,
            "binaryBytes": binary_bytes,
            "phaseMs": phase_ms,
            "error": error,
        }
    )
    if set(row) != set(FIELDS):
        raise ValueError("measure row does not match gate fields")
    if spec["native"] is not None and error is None:
        if launch is None or "observed" not in launch:
            raise ValueError("missing native launch observations")
        identity = spec["native"]
        selected = launch["selected"]
        if selected != identity["executableSha256"]:
            raise ValueError("launcher did not select the prepared executable")
        row["native"] = {**identity, **launch["observed"]}
    return row
