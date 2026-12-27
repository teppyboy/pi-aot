import contextlib
import hashlib
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

from support import build_result, sandbox, stage_launcher

REVISION = "1.5.1-canary.1+bf1961009"

FAKE_BUN = r'''#!/usr/bin/python3
import json
import shlex
import sys
import time
from pathlib import Path

root = Path(__file__).resolve().parent.parent
home = root / "home"
fixture = home / ".pi-fixture"
fixture.mkdir(parents=True, exist_ok=True)
barriers = fixture / "barriers"
barriers.mkdir(parents=True, exist_ok=True)
control_path = fixture / "fault-control.json"


def control():
    try:
        return json.loads(control_path.read_text())
    except Exception:
        return {}


def log(name, payload):
    with (fixture / name).open("a") as handle:
        handle.write(json.dumps(payload, sort_keys=True) + "\n")


def barrier(step):
    settings = control()
    if settings.get("barrier") != step:
        return
    (barriers / f"entered-{step}").write_text("1\n")
    deadline = time.time() + float(settings.get("timeout", "30"))
    while not (barriers / f"release-{step}").exists() and time.time() < deadline:
        time.sleep(0.02)


args = sys.argv[1:]
if args and args[0] == "--revision":
    print("1.5.1-canary.1+bf1961009")
    sys.exit(0)
if args and args[0] == "build":
    out = None
    for index, arg in enumerate(args):
        if arg == "--outfile" and index + 1 < len(args):
            out = Path(args[index + 1])
    log("bun-calls.log", {"op": "build", "args": args})
    if out is None:
        sys.exit(2)
    out.parent.mkdir(parents=True, exist_ok=True)
    marker = str(fixture / "candidates.log")
    body = (
        "#!/bin/sh\n"
        'case " $* " in\n'
        '  *" --version "*) printf \'1.10.0\\n\'; exit 0;;\n'
        '  *" --help "*) printf \'%s\\n\' \'--aot-smoke\'; exit 0;;\n'
        "esac\n"
        "printf '%s\\t%s\\n' \"$0\" \"$*\" >> " + shlex.quote(marker) + "\n"
        "printf 'candidate %s\\n' \"$*\"\n"
        "exit 0\n"
    )
    out.write_text(body)
    out.chmod(0o755)
    barrier("build")
    sys.exit(0)
payload = json.load(sys.stdin)
op = payload.get("op")
log("bun-calls.log", {"op": op, "force": payload.get("force", False)})
reply = {
    "schema": 1,
    "entries": [],
    "watchPaths": [],
    "cli": None,
    "workers": [],
    "assets": [],
    "failures": [],
}
if op == "prepare":
    stage = Path(payload["stageDir"])
    files = [
        stage / "dist/bun/cli.js",
        stage / "src/utils/image-resize-worker.ts",
        stage / "src/extensions/codemode/worker.ts",
    ]
    for path in files:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("export {};\n")
    out_dir = stage / "out"
    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "pi").unlink(missing_ok=True)
    reply["cli"] = str(files[0])
    reply["workers"] = [str(files[1]), str(files[2])]
    barrier("prepare")
print(json.dumps(reply), flush=True)
'''

OFFICIAL_UPDATE = r'''#!/usr/bin/python3
import json
import sys
import time
from pathlib import Path

root = Path(__file__).resolve().parents[8]
fixture = root / "home" / ".pi-fixture"
fixture.mkdir(parents=True, exist_ok=True)
args = sys.argv[1:]
with (fixture / "official.log").open("a") as handle:
    handle.write(json.dumps(args) + "\n")
package = (
    root
    / "home"
    / ".local"
    / "share"
    / "pi-managed"
    / "releases"
    / "1.10.0"
    / "node_modules"
    / "@earendil-works"
    / "pi-coding-agent"
)
cli = package / "dist" / "bun" / "cli.js"
cli.write_text(cli.read_text() + f"// package write {len(args)}\n")
try:
    control = json.loads((fixture / "fault-control.json").read_text())
except Exception:
    control = {}
if control.get("official_barrier"):
    barriers = fixture / "barriers"
    barriers.mkdir(parents=True, exist_ok=True)
    (barriers / "entered-update").write_text("1\n")
    deadline = time.time() + float(control.get("timeout", "30"))
    while not (barriers / "release-update").exists() and time.time() < deadline:
        time.sleep(0.02)
sys.exit(0)
'''


@unittest.skipUnless(os.name == "posix", "requires POSIX process groups")
class FaultsContractTests(unittest.TestCase):
    def setUp(self):
        bundle = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.launcher = stage_launcher(bundle)

    def profile_root(self, s, agent="b"):
        install = os.path.realpath(s.install_root)
        agent_dir = os.path.realpath(s.agents[agent])
        digest = hashlib.sha256()
        digest.update(b"pi-aot-profile-v1")
        for part in (install.encode(), agent_dir.encode()):
            digest.update(len(part).to_bytes(8, "big"))
            digest.update(part)
        profile_id = digest.hexdigest()
        global_root = s.home / ".local" / "share" / "pi-aot"
        return global_root / "profiles" / profile_id, global_root, install

    def install_state_root(self, s, agent="b"):
        state, global_root, install = self.profile_root(s, agent)
        digest = hashlib.sha256()
        digest.update(b"pi-aot-install-v1")
        encoded = install.encode()
        digest.update(len(encoded).to_bytes(8, "big"))
        digest.update(encoded)
        return global_root / "installs" / digest.hexdigest()

    def select_compiler(self, s, compiler, agent="b"):
        state, _global, _install = self.profile_root(s, agent)
        state.mkdir(parents=True, exist_ok=True)
        state.chmod(0o700)
        payload = {
            "path": str(compiler),
            "revision": REVISION,
            "digest": hashlib.sha256(compiler.read_bytes()).hexdigest(),
        }
        (state / "compiler.json").write_text(json.dumps(payload))

    def prepare(self, s):
        systemctl = s.tools / "systemctl"
        systemctl.write_text("#!/bin/sh\nexit 1\n")
        systemctl.chmod(0o755)
        s.bun.write_text(FAKE_BUN)
        s.bun.chmod(0o755)
        self.select_compiler(s, s.bun)

    def control(self, s, payload):
        fixture = s.home / ".pi-fixture"
        fixture.mkdir(parents=True, exist_ok=True)
        (fixture / "fault-control.json").write_text(json.dumps(payload))

    def popen(self, s, args, agent="b"):
        return subprocess.Popen(
            [str(self.launcher), *args],
            cwd=str(s.work),
            env=s.env(agent),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
        )

    def wait_file(self, path, proc, timeout=15):
        deadline = time.monotonic() + timeout
        while not path.exists():
            if proc.poll() is not None:
                out, err = proc.communicate(timeout=5)
                self.fail(
                    f"process exited before barrier {path.name}: {out}{err}"
                )
            self.assertLess(
                time.monotonic(), deadline, f"timed out waiting for {path}"
            )
            time.sleep(0.02)
        self.assertTrue(path.exists(), f"barrier {path} was not entered")

    def kill_group(self, proc):
        if sys.platform == "win32":
            self.skipTest("needs Unix process groups")
        with contextlib.suppress(ProcessLookupError):
            os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
        try:
            proc.communicate(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(timeout=5)

    def active(self, s, agent="b"):
        state, _global, _install = self.profile_root(s, agent)
        path = state / "active.json"
        self.assertTrue(path.is_file(), f"missing active record {path}")
        return json.loads(path.read_text())

    def generations(self, s, agent="b"):
        state, _global, _install = self.profile_root(s, agent)
        directory = state / "generations"
        if not directory.is_dir():
            return []
        names = []
        for path in directory.iterdir():
            name = path.name
            if path.is_dir() and len(name) == 64:
                int(name, 16)
                names.append(name)
        return sorted(names)

    def candidates(self, s):
        path = s.home / ".pi-fixture" / "candidates.log"
        if not path.is_file():
            return []
        rows = []
        for line in path.read_text().splitlines():
            location, _, args = line.partition("\t")
            if location:
                rows.append((Path(location), args))
        return rows

    def setup_profile(self, s):
        result = s.run([str(self.launcher), "setup"], agent="b", timeout=30)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        record = self.active(s)
        self.assertIsNotNone(record.get("current"))
        return record["current"]

    def interrupt_before_pointer_swap(self):
        with sandbox() as s:
            self.prepare(s)
            first = self.setup_profile(s)
            before_generations = self.generations(s)
            before_calls = len(self.candidates(s))
            self.control(s, {"barrier": "build"})
            writer = self.popen(s, ["rebuild"])
            try:
                self.wait_file(
                    s.barrier_dir / "entered-build", writer
                )
                self.assertIsNone(writer.poll(), "rebuild finished across barrier")
                self.assertEqual(self.active(s)["current"], first)
                self.assertEqual(self.generations(s), before_generations)
                state, _global, _install = self.profile_root(s)
                self.assertTrue((state / "stage" / "out" / "pi").is_file())
            finally:
                self.kill_group(writer)
            self.control(s, {})
            result = s.run(
                [str(self.launcher), "run", "--", "after-interrupt"],
                agent="b",
                timeout=30,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual(self.active(s)["current"], first)
            self.assertEqual(self.generations(s), before_generations)
            calls = self.candidates(s)
            self.assertEqual(len(calls), before_calls + 1)
            self.assertEqual(calls[-1][0].parent.name, first)
            self.assertEqual(calls[-1][1], "after-interrupt")

    def interrupt_after_package_writes(self):
        with sandbox() as s:
            self.prepare(s)
            official = s.releases / "1.10.0" / "node_modules" / ".bin" / "pi"
            official.write_text(OFFICIAL_UPDATE)
            official.chmod(0o755)
            first = self.setup_profile(s)
            before_calls = len(self.candidates(s))
            self.control(s, {"official_barrier": "update"})
            writer = self.popen(s, ["run", "--", "update", "--all"])
            competitor = None
            try:
                self.wait_file(s.barrier_dir / "entered-update", writer)
                self.assertIsNone(writer.poll(), "writer passed package barrier")
                install_state = self.install_state_root(s)
                self.assertTrue(
                    (install_state / "dirty").is_file(),
                    "package mutation did not durably mark dirty",
                )
                self.assertEqual(
                    (install_state / "epoch").read_text().strip(), "1"
                )
                self.assertEqual(self.active(s)["current"], first)

                competitor = self.popen(s, ["run", "--", "competing"])
                deadline = time.monotonic() + 0.7
                while time.monotonic() < deadline:
                    if competitor.poll() is not None:
                        out, err = competitor.communicate(timeout=5)
                        self.fail(
                            "competing launch passed held install lock: "
                            + out
                            + err
                        )
                    time.sleep(0.05)
                self.kill_group(writer)

                out, err = competitor.communicate(timeout=30)
                self.assertEqual(
                    competitor.returncode, 0, out + err
                )
                self.assertFalse(
                    (install_state / "dirty").exists(),
                    "successful recovery did not clear dirty marker",
                )
                record = self.active(s)
                self.assertNotEqual(record["current"], first)
                self.assertEqual(record["previous"], first)
                self.assertEqual(
                    set(self.generations(s)),
                    {first, record["current"]},
                    "current and previous generations must be retained",
                )
                calls = self.candidates(s)[before_calls:]
                self.assertTrue(calls, "recovered launch ran no candidate")
                self.assertEqual(calls[-1][0].parent.name, record["current"])
                self.assertTrue(
                    all(path.parent.name != first for path, _args in calls),
                    "stale pre-update generation was activated",
                )
            finally:
                if writer.poll() is None:
                    self.kill_group(writer)
                if competitor is not None and competitor.poll() is None:
                    self.kill_group(competitor)

    def tampered_compiler_rejected(self):
        with sandbox() as s:
            self.prepare(s)
            first = self.setup_profile(s)
            before_calls = len(self.candidates(s))
            cli = s.package_root / "dist" / "bun" / "cli.js"
            cli.write_text(cli.read_text() + "// updated input\n")
            marker = s.home / ".pi-fixture" / "tampered-ran"
            s.bun.write_text(
                "#!/bin/sh\ntouch "
                + json.dumps(str(marker))
                + "\nexit 99\n"
            )
            s.bun.chmod(0o755)

            launch = s.run(
                [str(self.launcher), "run", "--", "tamper"],
                agent="b",
                timeout=30,
            )
            self.assertEqual(
                launch.returncode, 42, launch.stdout + launch.stderr
            )
            self.assertIn("digest mismatch", launch.stderr)
            self.assertFalse(
                marker.exists(), "tampered compiler was executed"
            )
            self.assertEqual(len(self.candidates(s)), before_calls)
            self.assertEqual(self.active(s)["current"], first)
            echo = (s.home / ".pi-fixture" / "echo.out").read_text()
            self.assertIn("echo tamper", echo)

            rebuild = s.run(
                [str(self.launcher), "rebuild"],
                agent="b",
                timeout=30,
            )
            self.assertNotEqual(rebuild.returncode, 0)
            outcome, detail = build_result(rebuild.stderr)
            self.assertEqual(outcome, "Failed")
            self.assertIn("does not match its checksum", detail)
            self.assertIn("pi-aot update-bun", detail)
            self.assertFalse(
                marker.exists(), "tampered compiler ran during rebuild"
            )
            self.assertEqual(len(self.candidates(s)), before_calls)
            self.assertEqual(self.active(s)["current"], first)

    def generations_and_rollback_hold(self):
        with sandbox() as s:
            self.prepare(s)
            first = self.setup_profile(s)
            second_compiler = s.tools / "bun-two"
            second_compiler.write_text(FAKE_BUN + "\n# second compiler\n")
            second_compiler.chmod(0o755)
            self.select_compiler(s, second_compiler)

            result = s.run(
                [str(self.launcher), "run", "--", "second"],
                agent="b",
                timeout=30,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            built = self.active(s)
            second = built["current"]
            self.assertNotEqual(second, first)
            self.assertEqual(built["previous"], first)
            self.assertEqual(set(self.generations(s)), {first, second})
            self.assertEqual(self.candidates(s)[-1][1], "second")
            self.assertEqual(self.candidates(s)[-1][0].parent.name, second)

            rollback = s.run(
                [str(self.launcher), "rollback"], agent="b", timeout=30
            )
            self.assertEqual(
                rollback.returncode, 0, rollback.stdout + rollback.stderr
            )
            self.assertIn("Previous build restored", rollback.stdout.splitlines())
            self.assertRegex(rollback.stdout, rf"(?m)^  Build +{first}$")
            rolled = self.active(s)
            self.assertEqual(rolled["current"], first)
            self.assertEqual(rolled["previous"], second)
            state, _global, _install = self.profile_root(s)
            selected = json.loads((state / "compiler.json").read_text())
            self.assertEqual(selected["path"], str(s.bun))

            self.select_compiler(s, second_compiler)
            before_calls = len(self.candidates(s))
            status = s.run(
                [str(self.launcher), "status", "--verbose"], agent="b", timeout=30
            )
            self.assertEqual(status.returncode, 0, status.stderr)
            self.assertRegex(status.stdout, r"(?m)^  Holds +build no, compiler yes$")
            self.assertIn("Compiled build on hold", status.stdout.splitlines())
            self.assertIn("pi-aot rebuild", status.stdout.splitlines()[-1])
            launch = s.run(
                [str(self.launcher), "run", "--", "held"],
                agent="b",
                timeout=30,
            )
            self.assertEqual(
                launch.returncode, 42, launch.stdout + launch.stderr
            )
            self.assertEqual(len(self.candidates(s)), before_calls)
            self.assertEqual(self.active(s)["current"], first)
            echo = (s.home / ".pi-fixture" / "echo.out").read_text()
            self.assertIn("echo held", echo)

            rebuild = s.run(
                [str(self.launcher), "rebuild"], agent="b", timeout=30
            )
            self.assertEqual(rebuild.returncode, 0, rebuild.stderr)
            recovered = self.active(s)
            self.assertEqual(recovered["current"], second)
            status = s.run(
                [str(self.launcher), "status", "--verbose"], agent="b", timeout=30
            )
            self.assertEqual(status.returncode, 0, status.stderr)
            self.assertRegex(status.stdout, r"(?m)^  Holds +build no, compiler no$")
            self.assertIn("Compiled build active", status.stdout.splitlines())
            self.assertTrue(status.stdout.splitlines()[-1].startswith("Nothing to do."))

    def test_kill(self):
        with self.subTest("interrupt before pointer swap"):
            self.interrupt_before_pointer_swap()
        with self.subTest("interrupt after package writes"):
            self.interrupt_after_package_writes()
        with self.subTest("tampered compiler"):
            self.tampered_compiler_rejected()
        with self.subTest("generation retention and rollback hold"):
            self.generations_and_rollback_hold()


if __name__ == "__main__":
    unittest.main()
