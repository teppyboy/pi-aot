import json
import os
import sys
import tempfile
import time
import unittest
from pathlib import Path

from benchmark.gate import FIELDS
from benchmark.measure import sample

CLOCK_LAUNCHER = """#!/usr/bin/env python3
import json
import os
import sys
import time

time.sleep(float(os.environ.get("FAKE_START_DELAY", "0")))
request = json.loads(sys.stdin.readline())
reply = json.dumps(
    {
        "id": request.get("id"),
        "type": "response",
        "command": "get_state",
        "success": True,
        "data": {"ok": True},
    },
    sort_keys=True,
)
sys.stderr.write(reply + "\\n")
sys.stderr.flush()
time.sleep(float(os.environ.get("FAKE_REPLY_DELAY", "0")))
sys.stdout.write(reply + "\\n")
sys.stdout.flush()
for _ in sys.stdin:
    pass
"""

HANG = """#!/usr/bin/env python3
import os
import time

pidfile = os.environ.get("FAKE_PIDFILE")
if pidfile:
    with open(pidfile, "w") as stream:
        stream.write(str(os.getpid()))
import signal
if os.fork() == 0:
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    with open("grandchild", "w") as stream:
        stream.write(str(os.getpid()))
    time.sleep(2)
    os._exit(0)
time.sleep(60)
"""

STAGE = """#!/usr/bin/env python3
import os
import time

time.sleep(float(os.environ.get("FAKE_SLEEP", "0.1")))
"""


def metadata():
    return {
        "runId": "run-1",
        "seed": 7,
        "round": 1,
        "block": 0,
        "warmup": False,
        "target": "linux-x64",
        "pi": "1.10.0",
        "bun": "1.5.1-canary.1+bf1961009",
        "adapter": "v1",
        "artifact": "fake-artifact",
        "fixtureHash": "fixture-1",
        "profileHash": "profile-1",
        "registrationHash": "registration-1",
        "launcher": "/fake/launcher",
    }


def write_spec(root, spec):
    (root / "measure.json").write_text(json.dumps(spec))


class MeasureContractTests(unittest.TestCase):
    def test_observed_registration_and_selection(self):
        script = """
import json, os, sys
from pathlib import Path
case = os.environ['CASE']
if case == 'load-error':
    print('Error: Failed to load extension "fixture.ts": private detail', file=sys.stderr)
if case == 'event-error':
    print(json.dumps(dict(type='extension_error', event='session_start', error='private detail')))
if case != 'fallback' and 'PI_AOT_BENCH_LAUNCH_FILE' in os.environ:
    with open(os.environ['PI_AOT_BENCH_LAUNCH_FILE'], 'x') as f:
        json.dump(dict(mode='aot', artifact='a' * (63 if case == 'digest' else 64),
                       embedded=[] if case == 'empty' else ['/entry.ts']), f)
if 'PI_AOT_BENCH_DISPATCH_FILE' in os.environ and case not in ('runtime', 'empty'):
    Path(os.environ['PI_AOT_BENCH_DISPATCH_FILE']).write_text(json.dumps('/entry.ts'))
if 'PI_AOT_BENCH_REGISTRATION_FILE' in os.environ:
    Path(os.environ['PI_AOT_BENCH_REGISTRATION_FILE']).write_text(json.dumps(
        dict(tools=[] if case == 'missing' else ['echo', case if case == 'extra' else 'read'])))
for line in sys.stdin:
    req = json.loads(line)
    print(json.dumps(dict(type='response', command=req['type'], id=req['id'], success=True,
                          data=(dict(sessionId='synthetic') if req['type'] == 'get_state' else
                                dict(commands=[dict(name='bad' if case == 'command' else 'ping',
                                                    source='prompt' if case == 'prompt' else 'extension')])))), flush=True)
"""
        def run(case, variant='embedded-aot'):
            with tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                write_spec(root, {
                    'command': [sys.executable, '-c', script], 'env': {'CASE': case},
                    'metadata': metadata(), 'pssDelaySeconds': 0, 'timeoutMs': 1500,
                    'registration': {'tools': ['echo'], 'commands': ['ping']},
                    'embedded': ['/entry.ts'] if variant == 'embedded-aot' else [],
                })
                return sample(variant, 'warm', root)

        for case in ('fallback', 'runtime', 'empty', 'digest', 'missing', 'command'):
            with self.subTest(case=case):
                self.assertIsNotNone(run(case)['error'])
        for case in ('load-error', 'event-error', 'prompt'):
            with self.subTest(case=case):
                error = run(case)['error']
                self.assertIsNotNone(error)
                self.assertNotIn('private detail', error)
        self.assertIsNotNone(run('ok', 'core-aot')['error'])
        self.assertIsNone(run('empty', 'core-aot')['error'])
        observed = run('ok')
        self.assertIsNone(observed['error'])
        self.assertRegex(observed['registrationHash'], '^[0-9a-f]{64}$')
        self.assertEqual(observed['registrationHash'], run('ok', 'node')['registrationHash'])
        self.assertNotEqual(observed['registrationHash'], run('extra')['registrationHash'])

    def test_clock(self):
        with tempfile.TemporaryDirectory(prefix="pi-aot-measure-") as tmp:
            root = Path(tmp)
            (root / "home").mkdir()
            launcher = root / "fake_launcher.py"
            launcher.write_text(CLOCK_LAUNCHER)
            launcher.chmod(0o755)
            env = {
                "HOME": str(root / "home"),
                "PATH": os.defpath,
                "FAKE_START_DELAY": "0.2",
                "FAKE_REPLY_DELAY": "0.35",
            }
            write_spec(
                root,
                {
                    "command": [sys.executable, str(launcher)],
                    "env": env,
                    "cwd": str(root),
                    "binary": str(launcher),
                    "timeoutMs": 5000,
                    "pssDelaySeconds": 0.05,
                    "metadata": metadata(),
                },
            )
            row = sample("node", "warm", root)
            self.assertEqual(set(row), set(FIELDS))
            self.assertEqual(row["variant"], "node")
            self.assertEqual(row["phase"], "warm")
            self.assertIsNone(row["error"])
            self.assertGreaterEqual(row["rpcMs"], 450.0)
            self.assertEqual(row["phaseMs"], row["rpcMs"])
            self.assertEqual(row["binaryBytes"], launcher.stat().st_size)
            if sys.platform == "linux":
                self.assertIsNotNone(row["mainPssBytes"])
                self.assertIsNotNone(row["treePssBytes"])
                self.assertGreater(row["mainPssBytes"], 0)
                self.assertGreaterEqual(row["treePssBytes"], row["mainPssBytes"])
            for key, value in metadata().items():
                self.assertEqual(row[key], value)

    def test_timeout_cleanup(self):
        with tempfile.TemporaryDirectory(prefix="pi-aot-measure-") as tmp:
            root = Path(tmp)
            (root / "home").mkdir()
            launcher = root / "hang.py"
            launcher.write_text(HANG)
            launcher.chmod(0o755)
            pidfile = root / "launcher.pid"
            write_spec(
                root,
                {
                    "command": [sys.executable, str(launcher)],
                    "env": {
                        "HOME": str(root / "home"),
                        "PATH": os.defpath,
                        "FAKE_PIDFILE": str(pidfile),
                    },
                    "cwd": str(root),
                    "timeoutMs": 300,
                    "metadata": metadata(),
                },
            )
            started = time.monotonic()
            row = sample("node", "warm", root)
            self.assertLess(time.monotonic() - started, 5.0)
            self.assertEqual(set(row), set(FIELDS))
            self.assertIsNone(row["rpcMs"])
            self.assertIsInstance(row["error"], str)
            self.assertIn("timeout", row["error"].lower())
            self.assertTrue(pidfile.is_file(), "fake launcher never started")
            child = (root / "grandchild").read_text()
            status = Path("/proc") / child / "stat"
            for _ in range(30):
                try:
                    if status.read_text().split()[2] == "Z":
                        break
                except FileNotFoundError:
                    break
                time.sleep(0.01)
            else:
                self.fail("SIGTERM-resistant grandchild survived timeout")
            pid = int(pidfile.read_text())
            with self.assertRaises(ProcessLookupError):
                os.kill(pid, 0)
            self.assertTrue((root / "measure.json").is_file())

    def test_build_stages(self):
        with tempfile.TemporaryDirectory(prefix="pi-aot-measure-") as tmp:
            root = Path(tmp)
            (root / "home").mkdir()
            stage = root / "stage.py"
            stage.write_text(STAGE)
            stage.chmod(0o755)
            write_spec(
                root,
                {
                    "stages": [
                        {
                            "name": "compile",
                            "command": [sys.executable, str(stage)],
                        }
                    ],
                    "env": {
                        "HOME": str(root / "home"),
                        "PATH": os.defpath,
                        "FAKE_SLEEP": "0.15",
                    },
                    "cwd": str(root),
                    "binary": str(stage),
                    "timeoutMs": 5000,
                    "metadata": metadata(),
                },
            )
            row = sample("core-aot", "full-build", root)
            self.assertEqual(set(row), set(FIELDS))
            self.assertEqual(row["variant"], "core-aot")
            self.assertEqual(row["phase"], "full-build")
            self.assertIsNone(row["error"])
            self.assertIsNone(row["rpcMs"])
            self.assertGreaterEqual(row["phaseMs"], 120.0)
            self.assertEqual(row["binaryBytes"], stage.stat().st_size)
            self.assertIsNotNone(row["cpuMs"])
            if sys.platform == "linux":
                self.assertIsNotNone(row["peakRssBytes"])
                self.assertGreater(row["peakRssBytes"], 0)
                self.assertIsNone(row["mainPssBytes"])
                self.assertIsNone(row["treePssBytes"])


if __name__ == "__main__":
    unittest.main()
