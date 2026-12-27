import base64
import hashlib
import json
import os
import signal
import subprocess
import time
import unittest
from pathlib import Path

from support import PI_VERSION, sandbox

ROOT = Path(__file__).resolve().parents[1]
LAUNCHER = ROOT / "target" / "release" / "pi-aot"

OFFICIAL_SCRIPT = """#!/usr/bin/env python3
import base64
import json
import os
import signal
import sys
import time
from pathlib import Path

state = Path(os.environ["HOME"]) / ".pi-fixture"
state.mkdir(parents=True, exist_ok=True)
raw = [os.fsencode(arg) for arg in sys.argv[1:]]
mode = os.environ.get("PI_ROUTING_MODE", "")
stdin_data = b""
if mode == "rpc":
    stdin_data = sys.stdin.buffer.read()
record = {
    "argv": [base64.b64encode(arg).decode("ascii") for arg in raw],
    "cwd": os.getcwd(),
    "stdin": base64.b64encode(stdin_data).decode("ascii"),
    "managed_root": os.environ.get("PI_MANAGED_INSTALL_ROOT", ""),
}
with (state / "official.jsonl").open("a", encoding="utf-8") as stream:
    stream.write(json.dumps(record, sort_keys=True) + "\\n")
if mode == "signal-ready":
    def handle(signum, frame):
        (state / "signal.received").write_text(str(signum))
        os._exit(23)
    signal.signal(signal.SIGTERM, handle)
    signal.signal(signal.SIGINT, handle)
    signal.alarm(15)
    (state / "signal.ready").write_text(str(os.getpid()))
    signal.pause()
if mode == "self-signal":
    os.kill(os.getpid(), signal.SIGTERM)
    time.sleep(1)
if mode == "rpc":
    for line in stdin_data.splitlines():
        if not line.strip():
            continue
        request = json.loads(line)
        reply = {
            "jsonrpc": "2.0",
            "id": request.get("id"),
            "result": {"method": request.get("method"), "ok": True},
        }
        sys.stdout.write(json.dumps(reply, sort_keys=True) + "\\n")
    sys.stdout.flush()
    raise SystemExit(0)
if mode == "partial":
    version = os.environ.get("PI_ROUTING_PARTIAL_VERSION")
    if version:
        root = Path(os.environ["PI_MANAGED_INSTALL_ROOT"])
        (root / "current-version").write_text(version + "\\n")
    (state / "partial.effect").write_text("partial\\n")
    raise SystemExit(int(os.environ.get("PI_ROUTING_EXIT", "9")))
if mode == "local":
    (state / "local.effect").write_text("local\\n")
    raise SystemExit(int(os.environ.get("PI_ROUTING_EXIT", "5")))
sys.stdout.buffer.write(b"echo:" + b"\\x1f".join(raw) + b"\\n")
sys.stdout.buffer.flush()
sys.stderr.buffer.write(b"stderr:" + b"\\x1f".join(raw) + b"\\n")
sys.stderr.buffer.flush()
raise SystemExit(int(os.environ.get("PI_ROUTING_EXIT", "42")))
"""


def _write_official(s):
    target = s.releases / PI_VERSION / "node_modules" / ".bin" / "pi"
    target.write_text(OFFICIAL_SCRIPT, encoding="utf-8")
    target.chmod(0o755)


def _add_release(s, version):
    source = s.releases / PI_VERSION
    target = s.releases / version
    target.parent.mkdir(parents=True, exist_ok=True)
    import shutil

    shutil.copytree(source, target)
    manifest = (
        target
        / "node_modules"
        / "@earendil-works"
        / "pi-coding-agent"
        / "package.json"
    )
    data = json.loads(manifest.read_text(encoding="utf-8"))
    data["version"] = version
    manifest.write_text(json.dumps(data) + "\n", encoding="utf-8")


def _state_root(s):
    return s.home / ".local" / "share" / "pi-aot"


def _shim_dir(s):
    return _state_root(s) / "bin"


def _profile_id(install_root, agent_dir):
    def hash_parts(parts):
        digest = hashlib.sha256(b"pi-aot-profile-v1")
        for part in parts:
            digest.update(len(part).to_bytes(8, "big"))
            digest.update(part)
        return digest.hexdigest()

    install = os.fsencode(os.path.realpath(install_root))
    agent = os.fsencode(os.path.realpath(agent_dir))
    return hash_parts([install, agent])


def _enroll(s):
    agent_dir = s.agent("a")
    install_root = os.path.realpath(s.install_root)
    record = {
        "id": _profile_id(install_root, agent_dir),
        "agentDir": os.path.realpath(agent_dir),
        "upstream": {
            "install_root": install_root,
            "executable": os.path.realpath(s.wrapper),
            "package_root": os.path.realpath(s.package_root),
            "version": PI_VERSION,
        },
    }
    root = _state_root(s)
    root.mkdir(parents=True, exist_ok=True)
    (root / "registry.json").write_text(
        json.dumps([record], indent=2) + "\n", encoding="utf-8"
    )


def _records(s):
    path = s.home / ".pi-fixture" / "official.jsonl"
    if not path.exists():
        return []
    return [
        json.loads(line)
        for line in path.read_text(encoding="utf-8").splitlines()
        if line
    ]


def _encoded_args(args):
    return [
        base64.b64encode(os.fsencode(arg)).decode("ascii") for arg in args
    ]


def _env(s, extra=None, shim=False, agent=None):
    values = dict(extra or {})
    env = s.env(agent=agent, **values)
    if shim:
        env["PATH"] = str(_shim_dir(s)) + os.pathsep + env["PATH"]
    return env


def _run(s, args, extra=None, stdin=None, shim=False, agent=None, cwd=None):
    return subprocess.run(
        [os.fsencode(arg) for arg in args],
        cwd=str(cwd or s.work),
        env=_env(s, extra, shim=shim, agent=agent),
        input=stdin,
        capture_output=True,
        timeout=30,
    )


@unittest.skipUnless(os.name == "posix", "requires POSIX signals and byte argv")
class RoutingContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not LAUNCHER.is_file():
            raise RuntimeError(
                f"built launcher missing at {LAUNCHER}; "
                "run cargo build --release --locked"
            )

    def test_uninstall_operand_is_not_profile_removal(self):
        with sandbox() as s:
            _write_official(s)
            _enroll(s)
            registry = _state_root(s) / "registry.json"
            before = registry.read_bytes()
            args = ["uninstall", "npm:pkg"]
            result = _run(s, [LAUNCHER, *args], agent="a")
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn(b"npm:pkg", result.stderr)
            self.assertEqual(registry.read_bytes(), before)
            self.assertEqual(_records(s), [])
            _run(s, [LAUNCHER, "run", "--", *args], agent="a")
            self.assertEqual([r["argv"] for r in _records(s)], [_encoded_args(args)])

    def test_matrix(self):
        with sandbox() as s:
            _write_official(s)
            cases = [
                ["update"],
                ["update", "--self"],
                ["update", "self"],
                ["update", "pi"],
                ["update", "--extensions"],
                ["update", "--extension", "npm:@scope/pkg@1.2.3"],
                ["update", "--extension=npm:pkg"],
                ["update", "npm:pkg"],
                ["update", "--all"],
                ["update", "--all", "--approve"],
                ["update", "--self", "--extensions"],
                ["update", "--models"],
                ["update", "--models", "--approve"],
                ["update", "--force"],
                ["update", "--self", "-a"],
                ["update", "--extensions", "-na"],
                ["install", "npm:pkg", "--approve"],
                ["install", "--local", "./local-pkg"],
                ["install", "-l", "./local-pkg"],
                ["remove", "npm:pkg", "-a"],
                ["remove", "--local", "npm:pkg"],
                ["uninstall", "git:github.com/example/pkg@v1", "--no-approve"],
                ["uninstall", "-l", "npm:pkg"],
                ["list"],
                ["list", "-a"],
                ["--help"],
                ["-h"],
                ["help"],
                ["update", "--help"],
                ["install", "--help"],
                ["list", "--help"],
                [],
                ["--version"],
                ["-p", "hello world"],
                ["--self"],
                ["-e", "./ext.ts"],
                ["--extension", "npm:pkg"],
                ["--extension=./ext.ts"],
                ["--agent-dir", str(s.agent("a"))],
                ["", "two words", "alpha-α", b"\xff\xfe"],
            ]
            shim_dir = _shim_dir(s)
            install = _run(s, [str(LAUNCHER), "shim", "install"])
            self.assertEqual(install.returncode, 0, install.stderr)
            self.assertTrue((shim_dir / "pi").is_file())

            for case in cases:
                with self.subTest(args=case):
                    raw_args = [os.fsencode(arg) for arg in case]
                    expected_stdout = b"echo:" + b"\x1f".join(raw_args) + b"\n"
                    expected_stderr = b"stderr:" + b"\x1f".join(raw_args) + b"\n"
                    before = _records(s)
                    direct = _run(s, [str(s.wrapper)] + case)
                    direct_records = _records(s)
                    self.assertEqual(len(direct_records), len(before) + 1)
                    self.assertEqual(direct.returncode, 42)
                    self.assertEqual(direct.stdout, expected_stdout)
                    self.assertEqual(direct.stderr, expected_stderr)
                    self.assertEqual(
                        direct_records[-1]["argv"], _encoded_args(case)
                    )

                    for label, args, use_shim in (
                        ("launcher", [str(LAUNCHER), "run", "--"] + case, False),
                        ("shim", [str(shim_dir / "pi")] + case, True),
                    ):
                        with self.subTest(args=case, route=label):
                            before = _records(s)
                            proc = _run(s, args, shim=use_shim)
                            after = _records(s)
                            self.assertEqual(proc.returncode, direct.returncode)
                            self.assertEqual(proc.stdout, direct.stdout)
                            self.assertEqual(proc.stderr, direct.stderr)
                            self.assertEqual(len(after), len(before) + 1)
                            self.assertEqual(after[-1], direct_records[-1])

            rpc_input = (
                json.dumps({"jsonrpc": "2.0", "id": 1, "method": "get_state"})
                + "\n"
                + json.dumps({"jsonrpc": "2.0", "id": 2, "method": "list_tools"})
                + "\n"
            ).encode()
            with self.subTest(rpc="stream"):
                direct = _run(
                    s,
                    [str(s.wrapper), "--mode", "rpc"],
                    extra={"PI_ROUTING_MODE": "rpc"},
                    stdin=rpc_input,
                )
                expected = b"".join(
                    json.dumps(
                        {
                            "jsonrpc": "2.0",
                            "id": request_id,
                            "result": {"method": method, "ok": True},
                        },
                        sort_keys=True,
                    ).encode()
                    + b"\n"
                    for request_id, method in ((1, "get_state"), (2, "list_tools"))
                )
                self.assertEqual(direct.returncode, 0)
                self.assertEqual(direct.stdout, expected)
                for label, args, use_shim in (
                    (
                        "launcher",
                        [str(LAUNCHER), "run", "--", "--mode", "rpc"],
                        False,
                    ),
                    ("shim", [str(shim_dir / "pi"), "--mode", "rpc"], True),
                ):
                    proc = _run(
                        s,
                        args,
                        extra={"PI_ROUTING_MODE": "rpc"},
                        stdin=rpc_input,
                        shim=use_shim,
                    )
                    self.assertEqual(proc.returncode, 0)
                    self.assertEqual(proc.stdout, expected, label)
                    lines = proc.stdout.decode("utf-8").splitlines()
                    self.assertEqual([json.loads(line)["id"] for line in lines], [1, 2])
                    self.assertNotIn(b"pi-aot", proc.stdout)

            with self.subTest(rpc="diagnostics-stderr"):
                proc = _run(
                    s,
                    [str(LAUNCHER), "run", "--", "--agent-dir"],
                    extra={"PI_ROUTING_MODE": "rpc"},
                    stdin=rpc_input,
                )
                self.assertEqual(proc.returncode, 0)
                self.assertEqual(proc.stdout, expected)
                self.assertIn(b"pi-aot:", proc.stderr)

            with self.subTest(signal="forwarded"):
                marker = s.home / ".pi-fixture" / "signal.ready"
                received = s.home / ".pi-fixture" / "signal.received"
                before = _records(s)
                proc = subprocess.Popen(
                    [
                        os.fsencode(arg)
                        for arg in [
                            str(LAUNCHER),
                            "run",
                            "--",
                            "--wait",
                        ]
                    ],
                    cwd=str(s.work),
                    env=_env(s, {"PI_ROUTING_MODE": "signal-ready"}),
                    stdout=subprocess.PIPE,
                    stderr=subprocess.PIPE,
                )
                deadline = time.monotonic() + 10
                while not marker.exists() and time.monotonic() < deadline:
                    if proc.poll() is not None:
                        break
                    time.sleep(0.02)
                self.assertTrue(marker.exists(), "child never became ready")
                proc.send_signal(signal.SIGTERM)
                stdout, stderr = proc.communicate(timeout=10)
                self.assertEqual(proc.returncode, 23, (stdout, stderr))
                self.assertTrue(received.exists())
                self.assertEqual(received.read_text().strip(), str(signal.SIGTERM))
                self.assertEqual(len(_records(s)), len(before) + 1)

            with self.subTest(signal="child-terminated"):
                for label, args, use_shim in (
                    (
                        "launcher",
                        [str(LAUNCHER), "run", "--", "--self-signal"],
                        False,
                    ),
                    ("shim", [str(shim_dir / "pi"), "--self-signal"], True),
                ):
                    before = _records(s)
                    proc = _run(
                        s,
                        args,
                        extra={"PI_ROUTING_MODE": "self-signal"},
                        shim=use_shim,
                    )
                    self.assertEqual(proc.returncode, -signal.SIGTERM, label)
                    self.assertEqual(len(_records(s)), len(before) + 1)

            uninstall = _run(s, [str(LAUNCHER), "shim", "uninstall"])
            self.assertEqual(uninstall.returncode, 0, uninstall.stderr)
            self.assertFalse((shim_dir / "pi").exists())

    def test_routing(self):
        with sandbox() as s:
            _write_official(s)
            with self.subTest("unknown-profile"):
                before_files = {p for p in s.home.rglob("*") if p.is_file()}
                direct = _run(s, [str(s.wrapper), "update", "--extensions", "--approve"])
                launcher = _run(
                    s,
                    [str(LAUNCHER), "run", "--", "update", "--extensions", "--approve"],
                )
                self.assertEqual(launcher.returncode, direct.returncode)
                self.assertEqual(launcher.stdout, direct.stdout)
                self.assertEqual(launcher.stderr, direct.stderr)
                self.assertEqual(launcher.returncode, 42)
                self.assertFalse(_state_root(s).exists())
                after_files = {p for p in s.home.rglob("*") if p.is_file()}
                new_files = after_files - before_files
                self.assertTrue(new_files)
                for path in new_files:
                    self.assertTrue(
                        path.is_relative_to(s.home / ".pi-fixture"),
                        f"unexpected side effect {path}",
                    )
                self.assertEqual(len(_records(s)), 2)

            with self.subTest("shim-install-run-uninstall"):
                install = _run(s, [str(LAUNCHER), "shim", "install"])
                self.assertEqual(install.returncode, 0, install.stderr)
                self.assertEqual(install.stderr, b"")
                self.assertIn(b"Shim installed", install.stdout.splitlines())
                self.assertIn(b"PATH updated", install.stdout.splitlines())
                shim_dir = _shim_dir(s)
                shim = shim_dir / "pi"
                self.assertTrue(shim.is_file())
                self.assertIn("pi-aot shim", shim.read_text(encoding="utf-8"))
                (shim_dir / "keep.txt").write_text("foreign\n", encoding="utf-8")
                direct = _run(s, [str(s.wrapper), "install", "npm:pkg", "--approve"])
                via_shim = _run(
                    s,
                    [str(shim), "install", "npm:pkg", "--approve"],
                    shim=True,
                )
                self.assertEqual(via_shim.returncode, direct.returncode)
                self.assertEqual(via_shim.stdout, direct.stdout)
                self.assertEqual(via_shim.stderr, direct.stderr)
                uninstall = _run(s, [str(LAUNCHER), "shim", "uninstall"])
                self.assertEqual(uninstall.returncode, 0, uninstall.stderr)
                self.assertIn(b"Shim removed", uninstall.stdout.splitlines())
                self.assertIn(b"PATH entry removed", uninstall.stdout.splitlines())
                self.assertFalse(shim.exists())
                self.assertEqual(
                    (shim_dir / "keep.txt").read_text(encoding="utf-8"), "foreign\n"
                )

        with sandbox() as s:
            _write_official(s)
            _enroll(s)
            with self.subTest("local-only"):
                args = ["install", "--local", "./local-ext", "--approve"]
                extra = {"PI_ROUTING_MODE": "local", "PI_ROUTING_EXIT": "5"}
                before = _records(s)
                direct = _run(s, [str(s.wrapper)] + args, extra=extra, agent="a")
                effect = s.home / ".pi-fixture" / "local.effect"
                direct_effect = effect.read_bytes()
                before_launcher = len(_records(s))
                launcher = _run(
                    s,
                    [str(LAUNCHER), "run", "--"] + args,
                    extra=extra,
                    agent="a",
                )
                self.assertEqual(launcher.returncode, 5)
                self.assertEqual(launcher.stdout, direct.stdout)
                self.assertEqual(launcher.stderr, direct.stderr)
                self.assertEqual(effect.read_bytes(), direct_effect)
                self.assertEqual(len(_records(s)), before_launcher + 1)
                self.assertEqual(len(_records(s)), len(before) + 2)
                self.assertFalse(list(_state_root(s).rglob("dirty")))

        with sandbox() as s:
            _write_official(s)
            _add_release(s, "2.0.0")
            _enroll(s)
            with self.subTest("partial-failure"):
                args = ["update", "--all", "--approve"]
                extra = {
                    "PI_ROUTING_MODE": "partial",
                    "PI_ROUTING_EXIT": "9",
                    "PI_ROUTING_PARTIAL_VERSION": "2.0.0",
                }
                direct = _run(s, [str(s.wrapper)] + args, extra=extra, agent="a")
                effect = s.home / ".pi-fixture" / "partial.effect"
                direct_effect = effect.read_bytes()
                self.assertEqual(direct.returncode, 9)
                self.assertEqual(
                    s.current_version.read_text(encoding="utf-8").strip(), "2.0.0"
                )
                s.current_version.write_text(PI_VERSION + "\n", encoding="utf-8")
                effect.unlink()
                before = len(_records(s))
                launcher = _run(
                    s,
                    [str(LAUNCHER), "run", "--"] + args,
                    extra=extra,
                    agent="a",
                )
                self.assertEqual(launcher.returncode, 9)
                self.assertEqual(launcher.stdout, direct.stdout)
                self.assertIn(b"pi-aot:", launcher.stderr)
                self.assertIn(b"acceleration reconciliation failed", launcher.stderr)
                self.assertEqual(effect.read_bytes(), direct_effect)
                self.assertEqual(
                    s.current_version.read_text(encoding="utf-8").strip(), "2.0.0"
                )
                self.assertEqual(len(_records(s)), before + 1)
                self.assertTrue(list(_state_root(s).rglob("dirty")))


if __name__ == "__main__":
    unittest.main()
