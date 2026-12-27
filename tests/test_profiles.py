import hashlib
import json
import shlex
import subprocess
import unittest

from support import (
    PI_VERSION, RISK, build_result, flat, profile_id, sandbox, stage_launcher,
)

BUN_REVISION = "1.5.1-canary.1+bf1961009"

COMPILER_TEMPLATE = r'''#!/usr/bin/python3
import hashlib
import json
import os
import pathlib
import shlex
import sys

FIXTURE = pathlib.Path(__FIXTURE__)
COMPILER_LOG = FIXTURE / "compiler.log"
RUNNER = FIXTURE / "pi_runner.py"
REVISION = __REVISION__

def log(event):
    FIXTURE.mkdir(parents=True, exist_ok=True)
    line = json.dumps(event, sort_keys=True) + "\n"
    fd = os.open(str(COMPILER_LOG), os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
    os.write(fd, line.encode())
    os.close(fd)

args = sys.argv[1:]
if args == ["--revision"]:
    print(REVISION)
    sys.exit(0)

if args and args[0].endswith("main.js"):
    req = json.load(sys.stdin)
    op = req["op"]
    agent = pathlib.Path(req["agentDir"])
    stage = pathlib.Path(req["stageDir"])
    package_root = pathlib.Path(req["packageRoot"])
    profile = req["profileId"]
    log({"kind": "adapter", "op": op, "profile": profile, "force": req.get("force", False)})
    extensions = agent / "extensions"
    entries = []
    watch = []
    if extensions.is_dir():
        watch.append(str(extensions))
        for child in sorted(extensions.iterdir()):
            if child.name.startswith("synthetic-") and child.name.endswith(".ts") and child.is_file():
                entries.append({
                    "id": child.name,
                    "origin": "global",
                    "source": str(child),
                    "enabled": True,
                    "dependencies": [],
                    "assets": [],
                    "bundle": None,
                    "chunks": [],
                })
                watch.append(str(child))
    cli = None
    workers = []
    if op == "prepare":
        for rel in [
            "dist/bun/cli.js",
            "src/utils/image-resize-worker.ts",
            "src/extensions/codemode/worker.ts",
        ]:
            path = stage / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("// synthetic stage entrypoint\n")
        out_dir = stage / "out"
        out_dir.mkdir(parents=True, exist_ok=True)
        (out_dir / "pi").unlink(missing_ok=True)
        cli = str(stage / "dist/bun/cli.js")
        workers = [
            str(stage / "src/utils/image-resize-worker.ts"),
            str(stage / "src/extensions/codemode/worker.ts"),
        ]
        pi_cli = package_root / "dist/bun/cli.js"
        pi_text = pi_cli.read_text(encoding="utf-8") if pi_cli.is_file() else "missing"
        token = hashlib.sha256(pi_text.encode()).hexdigest()[:12]
        (stage / ".pi-aot-stage").write_text("pi-aot-v1")
        (stage / "package.json").write_text(
            json.dumps({"profile": profile, "token": token}),
            encoding="utf-8",
        )
    print(json.dumps({
        "schema": 1,
        "entries": entries,
        "watchPaths": watch,
        "cli": cli,
        "workers": workers,
        "assets": [],
        "failures": [],
    }))
    sys.exit(0)

if args and args[0] == "build":
    state = json.loads(pathlib.Path("package.json").read_text(encoding="utf-8"))
    log({"kind": "build", "profile": state["profile"], "args": args, "cwd": os.getcwd()})
    out = None
    for index, arg in enumerate(args):
        if arg == "--outfile" and index + 1 < len(args):
            out = pathlib.Path(args[index + 1])
    if out is None:
        print("missing --outfile", file=sys.stderr)
        sys.exit(2)
    out.parent.mkdir(parents=True, exist_ok=True)
    script = (
        "#!/bin/sh\n"
        "exec /usr/bin/python3 " + shlex.quote(str(RUNNER))
        + " candidate " + shlex.quote(state["profile"])
        + " " + shlex.quote(state["token"]) + ' "$@"\n'
    )
    out.write_text(script, encoding="utf-8")
    out.chmod(0o755)
    print("synthetic build complete")
    sys.exit(0)

log({"kind": "unknown", "args": args})
print("unsupported synthetic compiler invocation", file=sys.stderr)
sys.exit(3)
'''

RUNNER_TEMPLATE = r'''#!/usr/bin/python3
import json
import os
import pathlib
import sys

FIXTURE = pathlib.Path(__FIXTURE__)
OFFICIAL_LOG = FIXTURE / "official.log"
CANDIDATE_LOG = FIXTURE / "candidate.log"
PACKAGE_CLI = pathlib.Path(__PACKAGE_CLI__)

role = sys.argv[1]
profile = sys.argv[2]
token = sys.argv[3]
args = sys.argv[4:]

def log(path, event):
    FIXTURE.mkdir(parents=True, exist_ok=True)
    line = json.dumps(event, sort_keys=True) + "\n"
    fd = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
    os.write(fd, line.encode())
    os.close(fd)

def kind_of(items):
    if items == ["--version"]:
        return "version"
    if "--help" in items:
        return "help"
    if "--mode" in items and "rpc" in items:
        return "probe"
    return "launch"

kind = kind_of(args)
log_path = OFFICIAL_LOG if role == "official" else CANDIDATE_LOG
if kind in ("probe", "launch"):
    log(log_path, {
        "role": role,
        "profile": profile,
        "token": token,
        "kind": kind,
        "args": args,
        "agent": os.environ.get("PI_CODING_AGENT_DIR"),
        "cwd": os.getcwd(),
    })

if kind == "version":
    print("1.10.0")
    sys.exit(0)
if kind == "help":
    print("  --aot-smoke  AOT smoke")
    sys.exit(0)
if kind == "probe":
    with open(os.environ["PI_AOT_REGISTRATION_FILE"], "x") as out:
        json.dump({"tools": ["read"]}, out)
    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        try:
            req = json.loads(line)
        except Exception:
            continue
        rid = req.get("id")
        kind = req.get("type")
        if kind == "get_commands":
            print(json.dumps({
                "id": rid,
                "type": "response",
                "command": "get_commands",
                "success": True,
                "data": {"commands": []},
            }, sort_keys=True), flush=True)
        elif kind == "get_state":
            data = {
                "model": {"provider": "fixture", "id": "local"},
                "thinkingLevel": "medium",
                "isStreaming": False,
                "isCompacting": False,
                "steeringMode": "all",
                "followUpMode": "one-at-a-time",
                "autoCompactionEnabled": True,
            }
            print(json.dumps({
                "id": rid,
                "type": "response",
                "command": "get_state",
                "success": True,
                "data": data,
            }, sort_keys=True), flush=True)
    sys.exit(0)

if role == "official":
    if args and args[0] == "update" and PACKAGE_CLI.is_file():
        with PACKAGE_CLI.open("a", encoding="utf-8") as handle:
            handle.write("// shared pi update\n")
        print("official-update")
        sys.exit(0)
    print("official:" + " ".join(args))
    sys.exit(0)

print("candidate:" + profile + ":" + token + ":" + " ".join(args))
sys.exit(0)
'''


def _write(path, text, executable=False):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    if executable:
        path.chmod(0o755)
    return path


def _events(path):
    if not path.is_file():
        return []
    return [
        json.loads(line)
        for line in path.read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]


class Harness:
    def __init__(self, s):
        self.s = s
        self.fixture = s.home / ".pi-fixture"
        self.fixture.mkdir(parents=True, exist_ok=True)
        self.launcher = stage_launcher(s.root / "launcher")

        self.runner = _write(
            self.fixture / "pi_runner.py",
            RUNNER_TEMPLATE.replace("__FIXTURE__", repr(str(self.fixture))).replace(
                "__PACKAGE_CLI__", repr(str(s.package_root / "dist/bun/cli.js"))
            ),
        )
        self.compiler = _write(
            s.tools / "synthetic-bun",
            COMPILER_TEMPLATE.replace("__FIXTURE__", repr(str(self.fixture))).replace(
                "__REVISION__", repr(BUN_REVISION)
            ),
            executable=True,
        )
        self.compiler_digest = hashlib.sha256(self.compiler.read_bytes()).hexdigest()

        self.systemctl_log = self.fixture / "systemctl.log"
        _write(
            s.tools / "systemctl",
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> "
            + shlex.quote(str(self.systemctl_log))
            + "\nexit 0\n",
            executable=True,
        )

        official = s.releases / PI_VERSION / "node_modules" / ".bin" / "pi"
        _write(
            official,
            "#!/bin/sh\nexec /usr/bin/python3 "
            + shlex.quote(str(self.runner))
            + ' official none none "$@"\n',
            executable=True,
        )
        self.official = official

    def status(self, agent, *args):
        return self.s.run([str(self.launcher), "status", *args], agent=agent)

    def profile_id(self, agent):
        return profile_id(self.s.install_root, self.s.agents[agent])

    def state_root(self):
        return self.s.home / ".local" / "share" / "pi-aot"

    def profile_state(self, agent):
        return self.state_root() / "profiles" / self.profile_id(agent)

    def seed_compiler(self, agent):
        state = self.profile_state(agent)
        state.mkdir(parents=True, exist_ok=True)
        state.chmod(0o700)
        (state / "compiler.json").write_text(
            json.dumps(
                {
                    "path": str(self.compiler),
                    "revision": BUN_REVISION,
                    "digest": self.compiler_digest,
                }
            ),
            encoding="utf-8",
        )

    def setup(self, agent, interactive=None):
        self.seed_compiler(agent)
        if interactive is None:
            return self.s.run([str(self.launcher), "setup"], agent=agent)
        return self.s.run(
            [
                str(self.s.mock_tty),
                "--input",
                interactive,
                "--",
                str(self.launcher),
                "setup",
            ],
            agent=agent,
        )

    def rebuild(self, agent, interactive):
        return self.s.run(
            [
                str(self.s.mock_tty),
                "--input",
                interactive,
                "--",
                str(self.launcher),
                "rebuild",
            ],
            agent=agent,
        )

    def launch(self, agent, *args):
        return self.s.run([str(self.launcher), "run", "--", *args], agent=agent)

    def official_events(self):
        return _events(self.fixture / "official.log")

    def candidate_events(self):
        return _events(self.fixture / "candidate.log")

    def compiler_events(self):
        return _events(self.fixture / "compiler.log")

    def systemctl_events(self):
        if not self.systemctl_log.is_file():
            return []
        return [
            line
            for line in self.systemctl_log.read_text(encoding="utf-8").splitlines()
            if line.strip()
        ]

    def make_entry(self, agent, name="synthetic-entry.ts", content="export default 'entry';\n"):
        extensions = self.s.agents[agent] / "extensions"
        extensions.mkdir(parents=True, exist_ok=True)
        return _write(extensions / name, content)

    def make_symlink_entry(self, agent, target, name="synthetic-entry.ts"):
        extensions = self.s.agents[agent] / "extensions"
        extensions.mkdir(parents=True, exist_ok=True)
        entry = extensions / name
        if entry.exists() or entry.is_symlink():
            entry.unlink()
        entry.symlink_to(target)
        return entry


class ProfilesContractTests(unittest.TestCase):
    def assert_prompt(self, text, entry):
        self.assertIn(entry, text)
        self.assertIn(RISK, flat(text))
        self.assertEqual(text.count("Run this test? [y/N] "), 1)

    def assert_attention(self, h, command):
        """Status needs an action, names it last and shows none of the recorded text."""
        status = h.status("a")
        self.assertEqual(status.returncode, 0, status.stdout + status.stderr)
        last = status.stdout.splitlines()[-1]
        self.assertFalse(last.startswith("Nothing to do."), status.stdout)
        self.assertIn(command, last)
        self.assertNotIn("private-marker", status.stdout + h.status("a", "--verbose").stdout)

    def test_empty_scope(self):
        with sandbox() as s:
            h = Harness(s)
            proc = h.setup("b")
            self.assertEqual(proc.returncode, 0, proc.stdout)
            self.assertNotIn("Run this test?", proc.stdout + proc.stderr)
            self.assertEqual(build_result(proc.stderr), ("Build active", "0 extensions compiled in"))
            verbose = h.status("b", "--verbose").stdout
            self.assertRegex(verbose, rf"(?m)^  Profile ID +{h.profile_id('b')}$")
            self.assertFalse((h.profile_state("b") / "consent.json").exists())

    def test_siblings(self):
        with sandbox() as s:
            h = Harness(s)
            entry_a = h.make_entry("a", "synthetic-a.ts")
            entry_b = h.make_entry("b", "synthetic-b.ts")
            setup_a = h.setup("a", interactive="y")
            self.assertEqual(setup_a.returncode, 0, setup_a.stdout + setup_a.stderr)
            self.assert_prompt(setup_a.stdout, entry_a.stem)
            setup_b = h.setup("b", interactive="y")
            self.assertEqual(setup_b.returncode, 0, setup_b.stdout + setup_b.stderr)
            self.assert_prompt(setup_b.stdout, entry_b.stem)

            before = h.launch("b", "--print", "b-before")
            self.assertEqual(before.returncode, 0, before.stdout + before.stderr)
            self.assertIn("candidate:", before.stdout)
            initial = [
                event
                for event in h.candidate_events()
                if event["kind"] == "launch" and event["args"] == ["--print", "b-before"]
            ]
            self.assertEqual(len(initial), 1, h.candidate_events())
            old_token = initial[0]["token"]

            pi_cli = s.package_root / "dist" / "bun" / "cli.js"
            pi_before = pi_cli.read_text(encoding="utf-8")
            updated = h.s.run(
                [str(h.launcher), "run", "--", "update", "--self"], agent="a"
            )
            self.assertEqual(updated.returncode, 0, updated.stdout + updated.stderr)
            self.assertIn("official-update", updated.stdout)
            self.assertNotEqual(pi_cli.read_text(encoding="utf-8"), pi_before)
            update_events = [
                event
                for event in h.official_events()
                if event["kind"] == "launch" and event["args"] == ["update", "--self"]
            ]
            self.assertEqual(
                len(update_events), 1, "official update invoked exactly once"
            )

            before_events = len(h.candidate_events())
            after = h.launch("b", "--print", "b-after")
            self.assertEqual(after.returncode, 0, after.stdout + after.stderr)
            self.assertIn("official:", after.stdout)
            self.assertNotIn("candidate:", after.stdout)
            self.assertNotIn(old_token, after.stdout)
            official_after = [
                event
                for event in h.official_events()
                if event["kind"] == "launch"
                and event["args"] == ["--print", "b-after"]
            ]
            self.assertEqual(len(official_after), 1)
            self.assertEqual(
                official_after[0]["agent"], str(s.agent("b"))
            )
            new_candidate = h.candidate_events()[before_events:]
            self.assertFalse(
                any(
                    event["kind"] == "launch"
                    and event["args"] == ["--print", "b-after"]
                    for event in new_candidate
                ),
                "stale generation launched after shared Pi update",
            )

            c_dir = s.home / ".pi" / "agent-c"
            c_dir.mkdir(parents=True)
            _write(c_dir / "settings.json", '{"model": "fixture/local-c"}\n')
            s.agents["c"] = c_dir
            registry = h.state_root() / "registry.json"
            registry_before = registry.read_bytes()
            profiles_before = sorted(
                path.name
                for path in (h.state_root() / "profiles").iterdir()
                if path.is_dir()
            )
            builds_before = len(
                [e for e in h.compiler_events() if e["kind"] == "build"]
            )
            unknown = h.launch("c", "--print", "c-unknown")
            self.assertEqual(unknown.returncode, 0, unknown.stdout + unknown.stderr)
            self.assertIn("official:", unknown.stdout)
            self.assertEqual(registry.read_bytes(), registry_before)
            self.assertEqual(
                sorted(
                    path.name
                    for path in (h.state_root() / "profiles").iterdir()
                    if path.is_dir()
                ),
                profiles_before,
            )
            c_state = h.profile_state("c")
            self.assertFalse(c_state.exists(), "unknown profile enrolled implicitly")
            self.assertEqual(
                len([e for e in h.compiler_events() if e["kind"] == "build"]),
                builds_before,
                "unknown profile must not compile",
            )
            c_events = [
                event
                for event in h.official_events()
                if event["kind"] == "launch" and event["args"] == ["--print", "c-unknown"]
            ]
            self.assertEqual(len(c_events), 1)

    def _check_concurrent_scheduler_and_uninstall(self, s):
        h = Harness(s)
        task_files = [
            s.home / ".config" / "systemd" / "user" / "pi-aot-daily.service",
            s.home / ".config" / "systemd" / "user" / "pi-aot-daily.timer",
        ]
        ownership = h.state_root() / "scheduler" / "ownership.json"
        foreign_files = {
            "systemd": _write(
                s.home / ".config" / "systemd" / "user" / "foreign.service",
                "foreign scheduler file\n",
            ),
            "global": _write(h.state_root() / "foreign.txt", "foreign state file\n"),
            "shim": _write(h.state_root() / "bin" / "foreign.txt", "foreign shim file\n"),
            "agent": _write(s.agent("a") / "foreign-user-file.txt", "foreign agent file\n"),
            "pi": _write(s.package_root / "foreign-asset.txt", "foreign pi file\n"),
        }
        registry = h.state_root() / "registry.json"

        def snapshot_foreign():
            return {name: path.read_text(encoding="utf-8") for name, path in foreign_files.items()}

        before_foreign = snapshot_foreign()
        h.make_entry("a", "synthetic-entry-a.ts")
        h.make_entry("b", "synthetic-entry-b.ts")
        setup_a = h.setup("a", interactive="y")
        self.assertEqual(setup_a.returncode, 0, setup_a.stdout + setup_a.stderr)
        self.assert_prompt(setup_a.stdout, "synthetic-entry-a")
        self.assertTrue(all(path.is_file() for path in task_files))
        self.assertTrue(ownership.is_file())
        self.assertEqual(
            len([line for line in h.systemctl_events() if "enable" in line]),
            1,
            "first profile installs one shared task",
        )

        setup_b = h.setup("b", interactive="y")
        self.assertEqual(setup_b.returncode, 0, setup_b.stdout + setup_b.stderr)
        self.assert_prompt(setup_b.stdout, "synthetic-entry-b")
        self.assertTrue(all(path.is_file() for path in task_files))
        self.assertEqual(
            len([line for line in h.systemctl_events() if "enable" in line]),
            1,
            "second profile reuses the user-wide task",
        )
        self.assertEqual(len(json.loads(registry.read_text(encoding="utf-8"))), 2)

        shim = h.s.run([str(h.launcher), "shim", "install"], agent="a")
        self.assertEqual(shim.returncode, 0, shim.stdout + shim.stderr)
        shim_file = h.state_root() / "bin" / "pi"
        self.assertTrue(shim_file.is_file())
        self.assertIn("pi-aot shim", shim_file.read_text(encoding="utf-8"))

        pids = {name: h.profile_id(name) for name in ("a", "b")}
        self.assertNotEqual(pids["a"], pids["b"])
        self.assertEqual(
            (h.state_root() / "profiles" / pids["a"]).is_dir(),
            True,
        )
        self.assertEqual(
            (h.state_root() / "profiles" / pids["b"]).is_dir(),
            True,
        )
        env_a = s.env("a")
        env_b = s.env("b")
        proc_a = subprocess.Popen(
            [str(h.launcher), "run", "--", "--print", "parallel-a"],
            cwd=s.work,
            env=env_a,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        proc_b = subprocess.Popen(
            [str(h.launcher), "run", "--", "--print", "parallel-b"],
            cwd=s.work,
            env=env_b,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        out_a, err_a = proc_a.communicate(timeout=30)
        out_b, err_b = proc_b.communicate(timeout=30)
        self.assertEqual(proc_a.returncode, 0, out_a + err_a)
        self.assertEqual(proc_b.returncode, 0, out_b + err_b)
        self.assertIn(f"candidate:{pids['a']}:", out_a)
        self.assertIn(f"candidate:{pids['b']}:", out_b)
        launches = [
            event
            for event in h.candidate_events()
            if event["kind"] == "launch"
            and event["args"] in (["--print", "parallel-a"], ["--print", "parallel-b"])
        ]
        self.assertEqual(len(launches), 2)
        self.assertEqual(
            {(event["profile"], tuple(event["args"])) for event in launches},
            {
                (pids["a"], ("--print", "parallel-a")),
                (pids["b"], ("--print", "parallel-b")),
            },
        )

        task_before = [path.read_bytes() for path in task_files]
        removed_a = h.s.run([str(h.launcher), "uninstall"], agent="a")
        self.assertEqual(removed_a.returncode, 0, removed_a.stdout + removed_a.stderr)
        self.assertFalse((h.state_root() / "profiles" / pids["a"]).exists())
        self.assertTrue((h.state_root() / "profiles" / pids["b"]).is_dir())
        self.assertTrue(all(path.is_file() for path in task_files))
        self.assertEqual([path.read_bytes() for path in task_files], task_before)
        self.assertTrue(ownership.is_file())
        self.assertTrue(shim_file.is_file())
        self.assertFalse(
            any("disable" in line for line in h.systemctl_events()),
            "shared task stays until the last profile is removed",
        )
        self.assertEqual(len(json.loads(registry.read_text(encoding="utf-8"))), 1)
        still_b = h.launch("b", "--print", "b-still-active")
        self.assertEqual(still_b.returncode, 0, still_b.stdout + still_b.stderr)
        self.assertIn(f"candidate:{pids['b']}:", still_b.stdout)

        removed_b = h.s.run([str(h.launcher), "uninstall"], agent="b")
        self.assertEqual(removed_b.returncode, 0, removed_b.stdout + removed_b.stderr)
        self.assertFalse((h.state_root() / "profiles" / pids["b"]).exists())
        self.assertFalse(any(path.exists() for path in task_files))
        self.assertFalse(ownership.exists())
        self.assertTrue(
            any("disable" in line for line in h.systemctl_events()),
            "last uninstall removes the shared daily task",
        )
        self.assertFalse(shim_file.exists(), "last uninstall removes the owned shim")
        for title in ("Profile removed", "Shim removed", "PATH entry removed"):
            self.assertNotIn(title, removed_a.stdout.splitlines()[1:])
            self.assertIn(title, removed_b.stdout.splitlines())
        self.assertEqual(snapshot_foreign(), before_foreign)

    def test_profiles(self):
        with sandbox() as s:
            self._check_concurrent_scheduler_and_uninstall(s)
        with self.subTest("pending_consent_after_retarget"):
            self._check_pending_consent_after_retarget()
        with self.subTest("denied_probe"):
            self._check_denied_probe()

    def test_concurrent_profiles_scheduler_uninstall_foreign(self):
        with sandbox() as s:
            self._check_concurrent_scheduler_and_uninstall(s)

    def _check_pending_consent_after_retarget(self):
        with sandbox() as s:
            h = Harness(s)
            target_one = _write(s.home / "targets" / "entry-one.ts", "export default 'one';\n")
            target_two = _write(s.home / "targets" / "entry-two.ts", "export default 'two';\n")
            entry = h.make_symlink_entry("a", target_one)
            setup = h.setup("a", interactive="y")
            self.assertEqual(setup.returncode, 0, setup.stdout + setup.stderr)
            self.assert_prompt(setup.stdout, entry.stem)
            state = h.profile_state("a")
            consent = state / "consent.json"
            self.assertTrue(consent.is_file())
            consent_before = consent.read_bytes()
            probe_before = (
                len([e for e in h.official_events() if e["kind"] == "probe"]),
                len([e for e in h.candidate_events() if e["kind"] == "probe"]),
            )
            self.assertGreaterEqual(probe_before[0], 1)
            self.assertGreaterEqual(probe_before[1], 1)

            h.make_symlink_entry("a", target_two)
            retargeted = h.launch("a", "--print", "after-retarget")
            self.assertEqual(
                retargeted.returncode, 0, retargeted.stdout + retargeted.stderr
            )
            self.assertIn("official:", retargeted.stdout)
            self.assertNotIn("candidate:", retargeted.stdout)
            self.assertIn("run pi-aot rebuild", retargeted.stderr)
            self.assertEqual(consent.read_bytes(), consent_before, "stale consent rewritten")
            probe_after = (
                len([e for e in h.official_events() if e["kind"] == "probe"]),
                len([e for e in h.candidate_events() if e["kind"] == "probe"]),
            )
            self.assertEqual(
                probe_after,
                probe_before,
                "retargeted symlink ran a probe under stale consent",
            )
            self.assertFalse(
                any(
                    e["kind"] == "launch" and e["args"] == ["--print", "after-retarget"]
                    for e in h.candidate_events()
                )
            )
            self.assert_attention(h, "pi-aot rebuild")

            rebuilt = h.rebuild("a", "y")
            self.assertEqual(rebuilt.returncode, 0, rebuilt.stdout + rebuilt.stderr)
            self.assert_prompt(rebuilt.stdout, entry.stem)
            self.assertFalse((state / "pending.json").exists())
            self.assertNotEqual(consent.read_bytes(), consent_before)
            cleared = h.launch("a", "--print", "after-rebuild")
            self.assertEqual(cleared.returncode, 0, cleared.stdout + cleared.stderr)
            self.assertIn("candidate:", cleared.stdout)

    def test_pending_compiler_retry(self):
        with sandbox() as s:
            h = Harness(s)
            h.make_entry("a", "synthetic-pending.ts")
            setup = h.setup("a", interactive="y")
            self.assertEqual(setup.returncode, 0, setup.stdout + setup.stderr)
            state = h.profile_state("a")
            selected = state / "compiler.json"
            original = json.loads(selected.read_text())
            revision = BUN_REVISION + "-next"
            source = h.compiler.read_text().replace(BUN_REVISION, revision)
            digest = hashlib.sha256(source.encode()).hexdigest()
            path = _write(h.state_root() / "compilers" / digest / "bun", source, True)
            target = dict(path=str(path), revision=revision, digest=digest)
            pending = state / "pending-compiler.json"
            pending.write_text("{}")
            self.assert_attention(h, "pi-aot update-bun")
            pending.write_text(json.dumps(target))
            self.assert_attention(h, "pi-aot rebuild")
            h.make_entry("a", "synthetic-changed.ts")
            denied = h.setup("a", interactive="n")
            self.assertEqual(denied.returncode, 0, denied.stdout + denied.stderr)
            self.assertEqual(json.loads(selected.read_text()), original)
            self.assertEqual(json.loads(pending.read_text()), target)
            self.assertEqual(build_result(denied.stdout)[0], "Not activated")
            self.assert_attention(h, "pi-aot rebuild")
            record = state / "pending.json"
            data = json.loads(record.read_text())
            data["reason"] = "private-marker\x1b[31m"
            record.write_text(json.dumps(data))
            self.assert_attention(h, "pi-aot rebuild")
            record.write_text("{}")
            self.assert_attention(h, "pi-aot rebuild")
            retry = h.rebuild("a", "y")
            self.assertEqual(retry.returncode, 0, retry.stdout + retry.stderr)
            self.assertEqual(json.loads(selected.read_text()), target)
            self.assertFalse(pending.exists())
            self.assertFalse(record.exists())

    def test_pending_consent_after_retarget(self):
        self._check_pending_consent_after_retarget()

    def _check_denied_probe(self):
        with sandbox() as s:
            h = Harness(s)
            entry = h.make_entry("a", "synthetic-denied.ts")
            setup = h.setup("a", interactive="n")
            self.assertEqual(setup.returncode, 0, setup.stdout + setup.stderr)
            self.assert_prompt(setup.stdout, entry.stem)
            state = h.profile_state("a")
            self.assertFalse((state / "consent.json").exists())
            self.assertTrue((state / "pending.json").is_file())
            self.assertFalse(
                [e for e in h.official_events() if e["kind"] == "probe"],
                "denied probe ran official probe",
            )
            self.assertFalse(
                [e for e in h.candidate_events() if e["kind"] == "probe"],
                "denied probe ran candidate probe",
            )

            self.assert_attention(h, "pi-aot rebuild")
            denied = h.launch("a", "--print", "denied")
            self.assertEqual(denied.returncode, 0, denied.stdout + denied.stderr)
            self.assertIn("official:", denied.stdout)
            self.assertNotIn("candidate:", denied.stdout)
            self.assertFalse(
                any(
                    e["kind"] == "launch" and e["args"] == ["--print", "denied"]
                    for e in h.candidate_events()
                )
            )
            self.assertTrue(
                any(
                    e["kind"] == "launch" and e["args"] == ["--print", "denied"]
                    for e in h.official_events()
                )
            )
            self.assertFalse([e for e in h.official_events() if e["kind"] == "probe"])
            self.assertFalse([e for e in h.candidate_events() if e["kind"] == "probe"])

    def test_denied_probe(self):
        self._check_denied_probe()


if __name__ == "__main__":
    unittest.main()
