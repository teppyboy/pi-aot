import hashlib
import json
import os
import re
import subprocess
import sys
import unittest
from pathlib import Path

from support import (
    DURATION, PI_VERSION, RISK, build_result, flat, profile_id, sandbox, screen, stage_launcher,
)

REVISION = "1.5.1-canary.1+bf1961009"

SYNTH_BUN = r'''#!/usr/bin/python3
import hashlib
import json
import os
import sys
from pathlib import Path

LOG = Path(@@HOST_LOG@@)
CONTROL = Path(@@HOST_CONTROL@@)
CANDIDATE_LOG = Path(@@HOST_CANDIDATE_LOG@@)
CANDIDATE_PY = @@HOST_PY@@

def log(event):
    with LOG.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(event, sort_keys=True) + "\n")

def control():
    try:
        value = json.loads(CONTROL.read_text(encoding="utf-8"))
        return value if isinstance(value, dict) else {}
    except Exception:
        return {}

def matches(entry, target):
    if not target:
        return False
    source = str(entry.get("source", ""))
    return entry.get("id") == target or Path(source).name == target or target in source

def discover(agent_dir):
    root = Path(agent_dir) / "extensions"
    entries = []
    if not root.is_dir():
        return entries
    for child in sorted(root.iterdir(), key=lambda path: path.name):
        if child.name.startswith("."):
            continue
        if child.is_dir():
            source = child / "index.js" if (child / "index.js").is_file() else None
            if source is None:
                files = [path for path in sorted(child.rglob("*")) if path.is_file()]
                if not files:
                    continue
                source = files[0]
            source = source.resolve()
            deps = sorted({
                str(path.resolve())
                for path in child.rglob("*")
                if path.is_file() and path.resolve() != source
            })
        else:
            if child.suffix not in (".ts", ".js", ".mjs", ".cts", ".mts"):
                continue
            source = child.resolve()
            deps = []
        entries.append({
            "id": "global:" + str(source),
            "origin": "global",
            "source": str(source),
            "enabled": True,
            "dependencies": deps,
            "assets": [],
            "bundle": None,
            "chunks": [],
        })
    entries.sort(key=lambda entry: entry["source"])
    return entries

def watch_paths(agent_dir, entries):
    paths = set()
    for entry in entries:
        paths.add(entry["source"])
        paths.add(str(Path(entry["source"]).parent))
        for dependency in entry.get("dependencies", []):
            paths.add(dependency)
        for asset in entry.get("assets", []):
            paths.add(asset)
    paths.add(str((Path(agent_dir) / "settings.json").resolve()))
    paths.add(str((Path(agent_dir) / "extensions").resolve()))
    return sorted(paths)

def bundle(req, entry):
    target_dir = Path(req["bundleDir"])
    target_dir.mkdir(parents=True, exist_ok=True)
    parts = []
    for path in [entry["source"], *entry["dependencies"], *entry["assets"]]:
        try:
            text = Path(path).read_text(encoding="utf-8")
        except Exception:
            text = ""
        parts.append("// file " + str(path) + "\n" + text)
    content = "// synthetic bundle for " + entry["id"] + "\n" + "\n".join(parts) + "\n"
    name = hashlib.sha256(entry["id"].encode()).hexdigest()[:16] + ".js"
    output = target_dir / name
    if not output.is_file() or output.read_text(encoding="utf-8") != content:
        output.write_text(content, encoding="utf-8")
    return str(output.resolve()), []

def token_for(entries):
    digest = hashlib.sha256()
    for entry in sorted(entries, key=lambda item: item.get("id", "")):
        digest.update(entry.get("id", "").encode())
        digest.update(b"\0")
        for path in [entry["source"], *entry.get("dependencies", []), *entry.get("assets", [])]:
            digest.update(str(path).encode())
            digest.update(b"\0")
            try:
                digest.update(Path(path).read_bytes())
            except Exception:
                pass
            digest.update(b"\0")
    return digest.hexdigest()

def stage(req, entries):
    root = Path(req["stageDir"])
    (root / "out").mkdir(parents=True, exist_ok=True)
    files = [
        root / "dist" / "bun" / "cli.js",
        root / "src" / "utils" / "image-resize-worker.ts",
        root / "src" / "extensions" / "codemode" / "worker.ts",
    ]
    for path in files:
        path.parent.mkdir(parents=True, exist_ok=True)
        if not path.is_file():
            path.write_text("// synthetic staged file\n", encoding="utf-8")
    executable = root / "out" / "pi"
    try:
        executable.unlink()
    except FileNotFoundError:
        pass
    token = token_for(entries)
    (root / "out" / "token.txt").write_text(token, encoding="utf-8")
    return files, token

def emit(reply):
    sys.stdout.write(json.dumps(reply) + "\n")
    sys.stdout.flush()

CANDIDATE_TEMPLATE = r"""
import json
import os
import sys
from pathlib import Path

TOKEN = __TOKEN__
LOG = Path(__CAND_LOG__)
CONTROL = Path(__CAND_CONTROL__)
args = sys.argv[1:]

def log(event):
    with LOG.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(event, sort_keys=True) + "\n")

def rpc():
    Path(os.environ["PI_AOT_REGISTRATION_FILE"]).write_text(json.dumps({"tools": ["read"]}))
    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        try:
            request = json.loads(line)
        except Exception:
            continue
        command = request.get("type") or request.get("method") or ""
        reply = {"type": "response", "command": command, "id": request.get("id"), "success": True, "data": {"thinkingLevel": "medium", "steeringMode": "all", "followUpMode": "all", "autoCompactionEnabled": True}}
        if command == "get_commands":
            reply["data"] = {"commands": []}
        elif command != "get_state":
            continue
        sys.stdout.write(json.dumps(reply) + "\n")
        sys.stdout.flush()

log({"kind": "candidate", "args": args, "token": TOKEN})
if args == ["--fixture-token"]:
    print("candidate:" + TOKEN)
    sys.exit(0)
if "--version" in args:
    print("1.10.0")
    sys.exit(0)
if "--help" in args:
    print("--aot-smoke")
    sys.exit(0)
if "--mode" in args and "rpc" in args:
    try:
        ctrl = json.loads(CONTROL.read_text(encoding="utf-8"))
    except Exception:
        ctrl = {}
    if isinstance(ctrl, dict) and ctrl.get("probe_failure") == "unverified":
        sys.stderr.write("injected unlocalized probe failure\n")
        sys.exit(1)
    rpc()
    sys.exit(0)
print("candidate:" + TOKEN + ":" + " ".join(args))
sys.exit(0)
"""

def write_candidate(executable, token):
    source = "#!" + CANDIDATE_PY + "\n"
    source += CANDIDATE_TEMPLATE
    source = source.replace("__TOKEN__", json.dumps(token))
    source = source.replace("__CAND_LOG__", json.dumps(str(CANDIDATE_LOG)))
    source = source.replace("__CAND_CONTROL__", json.dumps(str(CONTROL)))
    executable.parent.mkdir(parents=True, exist_ok=True)
    executable.write_text(source, encoding="utf-8")
    executable.chmod(0o755)

def main():
    args = sys.argv[1:]
    if args and args[0] == "--revision":
        log({"kind": "revision", "args": args})
        print("1.5.1-canary.1+bf1961009")
        return 0
    if args and args[0] == "build":
        cwd = Path(os.getcwd())
        token = ""
        token_file = cwd / "out" / "token.txt"
        if token_file.is_file():
            token = token_file.read_text(encoding="utf-8")
        log({"kind": "compile", "args": args, "cwd": str(cwd), "token": token})
        outfile = None
        previous = None
        for arg in args:
            if previous == "--outfile":
                outfile = arg
            previous = arg
        if outfile is None:
            sys.stderr.write("missing --outfile\n")
            return 77
        output = Path(outfile)
        if not output.is_absolute():
            output = cwd / output
        write_candidate(output, token)
        return 0
    if not args:
        log({"kind": "error", "args": args})
        return 2
    request = json.loads(sys.stdin.read())
    op = request.get("op")
    entries_in = request.get("entries", [])
    log({
        "kind": "adapter",
        "op": op,
        "force": bool(request.get("force")),
        "excluded": request.get("excluded", []),
        "entries": [
            {
                "id": entry.get("id"),
                "source": entry.get("source"),
                "dependencies": entry.get("dependencies", []),
            }
            for entry in entries_in
        ],
    })
    if op == "inspect":
        entries = discover(request["agentDir"])
        emit({
            "schema": 1,
            "entries": entries,
            "watchPaths": watch_paths(request["agentDir"], entries),
            "cli": None,
            "workers": [],
            "assets": [],
            "failures": [],
        })
        return 0
    if op != "prepare":
        sys.stderr.write("unsupported operation\n")
        return 1
    final = [
        {
            "id": entry["id"],
            "origin": entry["origin"],
            "source": entry["source"],
            "enabled": bool(entry.get("enabled", True)),
            "dependencies": sorted(entry.get("dependencies", [])),
            "assets": sorted(entry.get("assets", [])),
            "bundle": None,
            "chunks": [],
        }
        for entry in entries_in
    ]
    files, _ = stage(request, final)
    failures = []
    ctrl = control()
    if ctrl.get("bad_anchor"):
        failures.append({
            "entryId": None,
            "phase": "patch",
            "reason": "pi-aot patch: anchor matched 0 times, expected 1",
        })
        emit({
            "schema": 1,
            "entries": final,
            "watchPaths": watch_paths(request["agentDir"], final),
            "cli": None,
            "workers": [],
            "assets": [],
            "failures": failures,
        })
        return 0
    if ctrl.get("unlocalized_failure"):
        failures.append({
            "entryId": None,
            "phase": "stage",
            "reason": "synthetic unlocalized failure",
        })
        emit({
            "schema": 1,
            "entries": final,
            "watchPaths": watch_paths(request["agentDir"], final),
            "cli": None,
            "workers": [],
            "assets": [],
            "failures": failures,
        })
        return 0
    excluded = set(request.get("excluded", []))
    for entry in final:
        target = ctrl.get("attributed_failure")
        if target and matches(entry, target) and (ctrl.get("persistent") or entry["id"] not in excluded):
            failures.append({
                "entryId": entry["id"],
                "phase": "bundle",
                "reason": "synthetic attributed bundle failure",
            })
            continue
        if entry["id"] in excluded:
            failures.append({
                "entryId": entry["id"],
                "phase": "exclude",
                "reason": "explicitly excluded by request",
            })
            continue
        if not entry["enabled"] or entry["origin"] != "global":
            failures.append({
                "entryId": entry["id"],
                "phase": "exclude",
                "reason": "entry is not an enabled global entry",
            })
            continue
        bundle_path, chunks = bundle(request, entry)
        entry["bundle"] = bundle_path
        entry["chunks"] = chunks
    emit({
        "schema": 1,
        "entries": final,
        "watchPaths": watch_paths(request["agentDir"], final),
        "cli": str(files[0]),
        "workers": [str(files[1]), str(files[2])],
        "assets": [],
        "failures": failures,
    })
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
'''

OFFICIAL_PI = r'''#!/usr/bin/python3
import json
import os
import sys
from pathlib import Path

LOG = Path(@@OFFICIAL_LOG@@)
args = sys.argv[1:]

def log(event):
    with LOG.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(event, sort_keys=True) + "\n")

def rpc():
    Path(os.environ["PI_AOT_REGISTRATION_FILE"]).write_text(json.dumps({"tools": ["read"]}))
    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        try:
            request = json.loads(line)
        except Exception:
            continue
        command = request.get("type") or request.get("method") or ""
        reply = {"type": "response", "command": command, "id": request.get("id"), "success": True, "data": {"thinkingLevel": "medium", "steeringMode": "all", "followUpMode": "all", "autoCompactionEnabled": True}}
        if command == "get_commands":
            reply["data"] = {"commands": []}
        elif command != "get_state":
            continue
        sys.stdout.write(json.dumps(reply) + "\n")
        sys.stdout.flush()

log({"kind": "official", "args": args})
if args == ["--fixture-token"]:
    print("official-token")
    sys.exit(0)
if "--version" in args:
    print("1.10.0")
    sys.exit(0)
if "--help" in args:
    print("--aot-smoke")
    sys.exit(0)
if "--mode" in args and "rpc" in args:
    rpc()
    sys.exit(0)
print("official:" + " ".join(args))
sys.exit(0)
'''


class Harness:
    def __init__(self, s):
        self.s = s
        self.root = s.root
        self.log = self.root / "bun.log"
        self.control_file = self.root / "control.json"
        self.official_log = self.root / "official.log"
        self.candidate_log = self.root / "candidate.log"
        self.launcher = stage_launcher(s.tools / "pi-aot-bin")
        self.synth_bun = self.write_synthetic_bun()
        self.write_official_pi()
        self.write_fake_systemctl()
        self.agent_dir = s.agent("a")
        self.pid = profile_id(s.install_root, self.agent_dir)
        self.state_root = s.home / ".local" / "share" / "pi-aot" / "profiles" / self.pid
        self.seed_compiler()

    def write_synthetic_bun(self):
        path = self.s.tools / "synth-bun"
        text = SYNTH_BUN
        text = text.replace("@@HOST_LOG@@", json.dumps(str(self.log)))
        text = text.replace("@@HOST_CONTROL@@", json.dumps(str(self.control_file)))
        text = text.replace("@@HOST_CANDIDATE_LOG@@", json.dumps(str(self.candidate_log)))
        text = text.replace("@@HOST_PY@@", json.dumps(sys.executable))
        path.write_text(text, encoding="utf-8")
        path.chmod(0o755)
        return path

    def write_official_pi(self):
        target = (
            self.s.releases
            / PI_VERSION
            / "node_modules"
            / ".bin"
            / "pi"
        )
        text = OFFICIAL_PI.replace("@@OFFICIAL_LOG@@", json.dumps(str(self.official_log)))
        target.write_text(text, encoding="utf-8")
        target.chmod(0o755)

    def write_fake_systemctl(self):
        path = self.s.tools / "systemctl"
        path.write_text(
            "#!/bin/sh\n"
            f"printf 'systemctl %s\\n' \"$*\" >> {json.dumps(str(self.root / 'systemctl.log'))}\n"
            "exit 0\n",
            encoding="utf-8",
        )
        path.chmod(0o755)

    def seed_compiler(self):
        self.state_root.mkdir(parents=True, exist_ok=True)
        compiler = {
            "path": str(self.synth_bun),
            "revision": REVISION,
            "digest": hashlib.sha256(self.synth_bun.read_bytes()).hexdigest(),
        }
        (self.state_root / "compiler.json").write_text(
            json.dumps(compiler), encoding="utf-8"
        )

    def set_control(self, **values):
        self.control_file.write_text(json.dumps(values), encoding="utf-8")

    def clear_control(self):
        self.control_file.unlink(missing_ok=True)

    def events(self):
        if not self.log.is_file():
            return []
        return [
            json.loads(line)
            for line in self.log.read_text(encoding="utf-8").splitlines()
            if line.strip()
        ]

    def compile_count(self):
        return sum(1 for event in self.events() if event.get("kind") == "compile")

    def prepare_events(self):
        return [
            event
            for event in self.events()
            if event.get("kind") == "adapter" and event.get("op") == "prepare"
        ]

    def inspect_count(self):
        return sum(
            1
            for event in self.events()
            if event.get("kind") == "adapter" and event.get("op") == "inspect"
        )

    def reset_logs(self):
        for path in (self.log, self.official_log, self.candidate_log):
            path.unlink(missing_ok=True)

    def read_log(self, path):
        if not path.is_file():
            return []
        return [
            json.loads(line)
            for line in path.read_text(encoding="utf-8").splitlines()
            if line.strip()
        ]

    def terminal(self, *command, answer="y", size="80x24", early="", **env):
        """Run on a terminal of its own. Without TERM it only supports plain lines."""
        args = [str(self.s.mock_tty), "--input", answer, "--early", early, "--size", size, "--"]
        proc = subprocess.run([*args, *map(str, command)], cwd=self.s.work, capture_output=True,
                              env=self.s.env("a", **env), timeout=60)
        # Text mode would turn each carriage return into a new line.
        return subprocess.CompletedProcess(proc.args, proc.returncode, proc.stdout.decode(), proc.stderr.decode())

    def setup(self, answer="y", **options):
        return self.terminal(self.launcher, "setup", "--upstream", self.s.wrapper,
                             answer=answer, **options)

    def rebuild(self, answer="y", **options):
        return self.terminal(self.launcher, "rebuild", answer=answer, **options)

    def rollback(self):
        return self.s.run([str(self.launcher), "rollback"], agent="a", timeout=60)

    def status(self):
        return self.s.run([str(self.launcher), "status"], agent="a", timeout=60)

    def launch(self, *args):
        return self.s.run(
            [str(self.launcher), "run", "--", *args], agent="a", timeout=60
        )

    def token(self):
        proc = self.launch("--fixture-token")
        return proc.stdout.strip()

    def setup_ok(self):
        proc = self.setup("y")
        if proc.returncode != 0:
            raise AssertionError(
                f"setup failed ({proc.returncode}): {proc.stdout}{proc.stderr}"
            )
        if proc.stderr and "reconciliation failed" in proc.stderr:
            raise AssertionError(f"setup reconciliation failed: {proc.stderr}")
        return proc

    def append(self, path, text):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(path.read_text(encoding="utf-8") + text, encoding="utf-8")


class CacheContractTests(unittest.TestCase):
    def assert_build(self, output, outcome, count=None):
        got, detail = build_result(output)
        self.assertEqual(got, outcome, output)
        if count is not None:
            self.assertEqual(detail, f"{count} extension{'' if count == 1 else 's'} compiled in")
        return detail

    def assert_declined(self, output, reason="Test declined"):
        self.assertTrue(self.assert_build(output, "Not activated").startswith(reason), output)
        for text in ("Extensions match official Pi", "Activated the build"):
            self.assertNotIn(text, output)

    def assert_steps(self, output, *steps):
        """Each step completes once, in order, on a line that ends with its duration."""
        cursor = 0
        for step in steps:
            found = re.findall(rf"(?m)^[^\w\n]*{re.escape(step)} {DURATION}[ \r]*$", output)
            self.assertEqual(len(found), 1, f"{step}:\n{output}")
            cursor = output.index(found[0], cursor) + len(found[0])

    def test_build_transcript(self):
        with sandbox() as s:
            h = Harness(s)
            output = h.setup_ok().stdout
            self.assert_build(output, "Build active", 3)
            self.assert_steps(output, f"Pi {PI_VERSION}, 3 extensions", "Bundled 3 extensions",
                              "Compiled Pi", "Extensions match official Pi")
            before, question, after = output.partition("Run this test? [y/N] ")
            self.assertTrue(question, output)
            self.assertNotIn("Run this test?", after)
            self.assertIn("Compiled Pi", before)
            self.assertIn("Extensions match official Pi", after)
            self.assertIn(RISK, flat(before))
            self.assertRegex(flat(before), r"Local\W+ext-a, ext-b, global-sentinel\b")
            self.assertNotIn("global:", output)
            self.assertNotIn("pi-aot trace", output)
            reused = h.setup_ok().stdout
            self.assert_build(reused, "Build already active", 3)
            self.assertNotIn("Compiled Pi", reused)
            rebuilt = h.rebuild().stdout
            self.assertNotIn("Run this test?", rebuilt)
            self.assert_steps(rebuilt, "Compiled Pi", "Extensions match official Pi")
            self.assert_build(rebuilt, "Build active", 3)
            h.set_control(bad_anchor=True)
            failed = h.rebuild()
            self.assertEqual(failed.returncode, 1)
            self.assert_build(failed.stdout, "Failed")
            self.assertNotIn("Extensions match official Pi", failed.stdout)

    def test_trace_streams(self):
        with sandbox() as s:
            h = Harness(s)
            h.setup_ok()
            proc = s.run([str(h.launcher), "rebuild"], agent="a", TERM="xterm", PI_AOT_TRACE="1",
                         PI_AOT_TEST_PRIVATE_VALUE="secret-canary")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(proc.stdout, "")
            self.assertNotIn("\x1b", proc.stderr)
            self.assert_build(proc.stderr, "Build active", 3)
            trace = [line for line in proc.stderr.splitlines() if line.startswith("pi-aot trace")]
            self.assertTrue(trace, proc.stderr)
            for line in trace:
                self.assertRegex(line, r"^pi-aot trace command=rebuild phase=\w+ duration_ms=\d+ next=\w+ elapsed_ms=\d+$")
            self.assertRegex("\n".join(trace), r"phase=Compile duration_ms=\d+ next=Smoke")
            for secret in (str(s.root), "global-sentinel", "secret-canary", h.pid):
                self.assertNotIn(secret, proc.stderr)

    def test_exact_rpc(self):
        with sandbox() as s:
            h = Harness(s)
            h.setup_ok()
            rpc = s.run([str(h.launcher), "run", "--", "--mode", "rpc", "argv-canary"],
                        agent="a", input='{"type":"get_commands","id":"rpc-canary"}\n',
                        PI_AOT_REGISTRATION_FILE=s.root / "registration.json", PI_AOT_TRACE="1")
            self.assertEqual(rpc.returncode, 0, rpc.stderr)
            self.assertEqual(rpc.stdout, '{"type": "response", "command": "get_commands", '
                             '"id": "rpc-canary", "success": true, "data": {"commands": []}}\n')
            self.assertNotIn("canary", rpc.stderr)

    def assert_screen(self, output, columns):
        """Replay a framed run: everything fits, and the spinner and choices leave nothing behind."""
        rows = screen(output, columns)
        shown = "\n".join(rows)
        self.assertNotRegex(shown, "[\u25d0-\u25d3\ufffd]")
        self.assertNotRegex(shown, r"Yes\s+/")
        for doing in ("Checking", "Bundling", "Compiling", "Starting the", "Testing extensions", "Activating"):
            self.assertNotIn(doing, shown)
        frame = [row for row in rows if row]
        self.assertTrue(frame[0].startswith("\u250c"), shown)
        end = next((i for i, row in enumerate(frame) if row[0] == "\u2514"), None)
        if end is None:
            self.fail(shown)
        self.assertTrue(all(row[0] in "\u2502\u251c\u25c6\u25c7\u25cf\u25b2\u25a0" for row in frame[1:end]), shown)
        self.assertTrue(all(row.startswith("   ") for row in frame[end + 1:]), shown)
        self.assertLessEqual(output.rfind("\x1b[?25l"), output.rfind("\x1b[?25h"), "cursor left hidden")
        return shown

    def test_terminal_policy(self):
        with sandbox() as s:
            h = Harness(s)
            h.setup_ok()
            color = re.compile(r"\x1b\[[0-9;]*m")
            for size in ("90x24", "45x24"):
                columns = int(size.partition("x")[0])
                for no_color in ("", "1"):
                    env = dict(size=size, TERM="xterm-256color", LANG="C.UTF-8", NO_COLOR=no_color)
                    with self.subTest(command="rebuild", size=size, no_color=no_color):
                        proc = h.rebuild(**env)
                        self.assertEqual(proc.returncode, 0, proc.stdout)
                        self.assertEqual(bool(color.search(proc.stdout)), not no_color)
                        shown = self.assert_screen(proc.stdout, columns)
                        self.assertIn("Pi AOT rebuild", shown)
                        self.assert_steps(shown, "Compiled Pi", "Extensions match official Pi")
                        self.assertRegex(flat(shown), rf"Build active\.? 3 extensions compiled in, {DURATION}$")
                    with self.subTest(command="status", size=size, no_color=no_color):
                        proc = h.terminal(h.launcher, "status", **env)
                        self.assertEqual(proc.returncode, 0, proc.stdout)
                        self.assertEqual(bool(color.search(proc.stdout)), not no_color)
                        self.assertNotRegex(color.sub("", proc.stdout), "\x1b")
                        shown = flat(self.assert_screen(proc.stdout, columns))
                        for text in ("Compiled build active", "3 extensions compiled in", "Nothing to do."):
                            self.assertIn(text, shown)
            for env in ({"TERM": "dumb", "LANG": "C.UTF-8"}, {"TERM": "xterm-256color", "LC_ALL": "C"}):
                with self.subTest(env=env):
                    rebuilt = h.rebuild(size="45x24", **env).stdout
                    self.assert_build(rebuilt, "Build active", 3)
                    status = h.terminal(h.launcher, "status", size="45x24", **env).stdout
                    self.assertIn("Compiled build active", status.splitlines())
                    self.assertNotRegex(rebuilt + status, "[\x1b\u2500-\u25ff]")

    def test_status(self):
        with sandbox() as s:
            h = Harness(s)
            missing = h.status()
            self.assertEqual(missing.returncode, 0, missing.stderr)
            self.assertIn("No compiled build", missing.stdout.splitlines())
            self.assertRegex(missing.stdout.splitlines()[-1], r"pi-aot (setup|rebuild)")
            h.setup_ok()
            # A pipe stays plain however capable the terminal is.
            status = s.run([str(h.launcher), "status"], agent="a", TERM="xterm-256color",
                           LANG="C.UTF-8", COLUMNS=45)
            self.assertEqual((status.returncode, status.stderr), (0, ""))
            lines = status.stdout.splitlines()
            self.assertIn("Compiled build active", lines)
            self.assertIn("3 extensions compiled in", lines)
            self.assertTrue(lines[-1].startswith("Nothing to do."), status.stdout)
            self.assertNotRegex(status.stdout, "[\x1b\u2500-\u25ff]")
            self.assertRegex(status.stdout, r"(?m)^  Local +ext-a, ext-b, global-sentinel$")
            for private in (h.pid, "global:", hashlib.sha256(h.synth_bun.read_bytes()).hexdigest()):
                self.assertNotIn(private, status.stdout)
            current = json.loads((h.state_root / "active.json").read_text())["current"]
            verbose = s.run([str(h.launcher), "status", "--verbose"], agent="a").stdout
            for label, value in (("Build", current), ("Profile ID", h.pid), ("Holds", "build no, compiler no"),
                                 ("Digest", hashlib.sha256(h.synth_bun.read_bytes()).hexdigest()),
                                 ("Executable", str(s.wrapper))):
                self.assertRegex(verbose, rf"(?m)^  {label} +{re.escape(value)}$")
            self.assertTrue(verbose.splitlines()[-1].startswith("Nothing to do."), verbose)

    def test_consent_answers(self):
        """Ask on the controlling terminal even with every standard stream redirected."""
        redirect = 'exec "$0" setup --upstream "$1" < "$2" > "$3" 2> "$4"'
        framed = dict(TERM="xterm-256color", LANG="C.UTF-8")
        with sandbox() as s:
            h = Harness(s)
            stdin, stdout, stderr = (s.root / name for name in ("in", "out", "err"))
            stdin.write_text("y\n")
            consent = h.state_root / "consent.json"

            def ask(answer, env, **options):
                proc = h.terminal("sh", "-c", redirect, h.launcher, s.wrapper, stdin, stdout, stderr,
                                  answer=answer, size="45x24", **env, **options)
                self.assertEqual(proc.returncode, 0, stderr.read_text())
                self.assertEqual(stdout.read_text(), "")
                self.assertNotRegex(stderr.read_text(), "[\x1b\u2500-\u25ff]")
                shown = flat("\n".join(screen(proc.stdout, 45)) if env is framed else proc.stdout)
                self.assertEqual(shown.count("Run this test?"), 1, shown)
                self.assertIn(RISK, shown)
                for name in ("ext-a", "ext-b", "global-sentinel"):
                    self.assertIn(name, shown)
                return shown

            for env in (framed, dict(TERM="dumb")):
                for answer in ("n", "\n", "\x03", "\x04", *([] if env is framed else ["yn", "maybe"])):
                    with self.subTest(term=env["TERM"], answer=answer):
                        shown = ask(answer, env)
                        self.assert_declined(stderr.read_text())
                        self.assertFalse(consent.exists())
                        if env is framed:
                            self.assertRegex(shown, r"Run this test\? No\b")
                with self.subTest(term=env["TERM"], early="y"):
                    ask("n", env, early="y\n")
                    self.assert_declined(stderr.read_text())
                    self.assertFalse(consent.exists())
                with self.subTest(term=env["TERM"], answer="y"):
                    shown = ask("y", env)
                    self.assert_build(stderr.read_text(), "Build active", 3)
                    self.assertTrue(consent.is_file())
                    if env is framed:
                        self.assertRegex(shown, r"Run this test\? Yes\b")
                consent.unlink()
                h.append(h.agent_dir / "extensions/global-sentinel.ts", "\n// ask again\n")

            # The whole exchange on one terminal, with the spinner paused around the question.
            shown = self.assert_screen(h.setup("y", size="45x24", **framed).stdout, 45)
            self.assertRegex(flat(shown), r"Run this test\? Yes .*Extensions match official Pi")

    def test_default_refusal(self):
        with sandbox() as s:
            h = Harness(s)
            proc = subprocess.run([h.launcher, "rebuild"], cwd=s.work, env=s.env("a"),
                                  start_new_session=True, input="y\n", text=True,
                                  capture_output=True, timeout=60)
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assert_declined(proc.stderr, "Testing needs a terminal. Run pi-aot rebuild in one")
            self.assertNotIn("Run this test?", proc.stdout + proc.stderr)
            self.assertFalse((h.state_root / "consent.json").exists())

    def test_counts(self):
        with sandbox() as s:
            h = Harness(s)
            h.setup_ok()
            self.assertEqual(h.compile_count(), 1, "initial setup compiles once")
            reused = h.setup_ok()
            self.assert_build(reused.stdout, "Build already active", 3)
            self.assertNotIn("Compiled Pi", reused.stdout)
            self.assertEqual(len(h.prepare_events()), 1)

            h.reset_logs()
            for _ in range(3):
                proc = h.launch("--fixture-token")
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertTrue(proc.stdout.strip().startswith("candidate:"), proc.stdout)
            self.assertEqual(h.compile_count(), 0, "unchanged launches compile zero times")
            self.assertEqual(h.events(), [], "unchanged launch starts no Bun process")

            sentinel = s.agent("a") / "extensions" / "global-sentinel.ts"
            h.append(sentinel, "\n// update one global entry\n")
            h.reset_logs()
            proc = h.setup("y")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(h.compile_count(), 1, "one global update compiles once")
            self.assertEqual(len(h.prepare_events()), 1)

            h.set_control(attributed_failure="ext-a")
            h.append(
                s.agent("a") / "extensions" / "ext-a" / "index.js",
                "\n// attributed retry update\n",
            )
            h.reset_logs()
            proc = h.setup("y")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(len(h.prepare_events()), 2, "attributed failure retries once")
            self.assertEqual(h.compile_count(), 1, "retry compiles at most once")

            h.set_control(attributed_failure="ext-b", persistent=True)
            h.append(
                s.agent("a") / "extensions" / "ext-b" / "index.js",
                "\n// persistent attributed failure\n",
            )
            h.reset_logs()
            proc = h.setup("y")
            self.assertNotEqual(proc.returncode, 0, proc.stdout)
            self.assertEqual(h.token(), "official-token")
            self.assertEqual(len(h.prepare_events()), 2, "retry stops after one attempt")
            self.assertEqual(h.compile_count(), 0, "failed retry starts no compile")

    def test_install_update_remove(self):
        with sandbox() as s:
            h = Harness(s)
            h.setup_ok()
            baseline = h.token()
            self.assertTrue(baseline.startswith("candidate:"), baseline)

            extra = s.agent("a") / "extensions" / "extra.ts"
            extra.write_text("export default function () { return 'one'; }\n", encoding="utf-8")
            h.reset_logs()
            proc = h.setup("y")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(h.compile_count(), 1, "install compiles once")
            installed = h.token()
            self.assertNotEqual(installed, baseline)
            self.assertEqual(h.compile_count(), 1, "unchanged launch after install compiles none")

            h.append(extra, "// updated\n")
            h.reset_logs()
            proc = h.setup("y")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(h.compile_count(), 1, "update compiles once")
            updated = h.token()
            self.assertNotEqual(updated, installed)
            self.assertEqual(h.compile_count(), 1)

            extra.unlink()
            h.reset_logs()
            proc = h.setup("y")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(h.compile_count(), 1, "remove compiles once")
            removed = h.token()
            self.assertNotEqual(removed, updated)
            self.assertEqual(h.compile_count(), 1)

    def assert_runtime_only(self, h):
        """One extension left out is reported, and it needs no action."""
        status = h.status()
        self.assertEqual(status.returncode, 0, status.stderr)
        compiled, title, runtime = status.stdout.partition("1 extension loads at runtime")
        if not title:
            self.fail(status.stdout)
        self.assertIn("2 extensions compiled in", compiled)
        self.assertNotIn("ext-b", compiled)
        self.assertIn("ext-b", runtime)
        self.assertTrue(status.stdout.splitlines()[-1].startswith("Nothing to do."), status.stdout)
        verbose = h.s.run([str(h.launcher), "status", "--verbose"], agent="a").stdout
        self.assertIn("automatic", verbose.lower())
        self.assertIn("extensions/ext-b/index.js", verbose)

    def test_unchanged_and_runtime_only(self):
        with sandbox() as s:
            h = Harness(s)
            h.set_control(attributed_failure="ext-b", persistent=False)
            proc = h.setup(PI_AOT_TRACE="1")
            self.assertEqual(proc.returncode, 0, proc.stdout)
            self.assert_build(proc.stdout, "Build active", 2)
            self.assertEqual(h.compile_count(), 1)
            self.assertEqual(len(h.prepare_events()), 2, "setup excluded one runtime-only entry")
            phases = re.findall(r" next=(\w+)", proc.stdout)
            wanted = ["Prepare", "Retry", "Compile", "Smoke", "Consent", "Validate", "Activate"]
            self.assertEqual([phase for phase in phases if phase in wanted], wanted, proc.stdout)
            self.assert_runtime_only(h)

            h.reset_logs()
            before = h.token()
            self.assertTrue(before.startswith("candidate:"), before)
            self.assertEqual(h.events(), [], "unchanged launch starts no Bun process")

            settings = s.agent("a") / "settings.json"
            settings.write_text('{"model": "fixture/ui-only-change"}\n', encoding="utf-8")
            h.reset_logs()
            after_ui = h.token()
            self.assertEqual(after_ui, before, "unrelated UI setting keeps active generation")
            self.assertEqual(h.events(), [], "unrelated UI setting starts no Bun process")

            h.append(
                s.agent("a") / "extensions" / "ext-b" / "index.js",
                "\n// runtime-only edit\n",
            )
            h.reset_logs()
            proc = h.setup("y")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(len(h.prepare_events()), 2, "changed runtime-only entry retries once")
            self.assertEqual(h.compile_count(), 1, "changed runtime-only entry recompiles once")
            self.assert_runtime_only(h)

    def test_metadata_preserved_and_rebuild(self):
        with sandbox() as s:
            h = Harness(s)
            h.setup_ok()
            baseline = h.token()
            source = s.agent("a") / "extensions" / "global-sentinel.ts"
            stat = source.stat()
            data = source.read_bytes()
            self.assertIn(b"fired", data)
            replaced = data.replace(b"fired", b"fizzy")
            self.assertEqual(len(replaced), len(data))
            source.write_bytes(replaced)
            os.utime(source, ns=(stat.st_atime_ns, stat.st_mtime_ns))
            self.assertEqual(source.stat().st_size, stat.st_size)
            self.assertEqual(source.stat().st_mtime_ns, stat.st_mtime_ns)

            h.reset_logs()
            proc = h.launch("--fixture-token")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(proc.stdout.strip(), baseline)
            self.assertEqual(h.compile_count(), 0, "metadata-preserved edit escapes launch check")
            self.assertEqual(h.events(), [])

            h.reset_logs()
            proc = h.rebuild("y")
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            self.assertEqual(h.compile_count(), 1, "rebuild forces rehash and compile")
            self.assertTrue(
                any(event.get("force") for event in h.prepare_events()),
                "rebuild forces prepare past bundle cache",
            )
            h.reset_logs()
            rebuilt = h.token()
            self.assertNotEqual(rebuilt, baseline, "rebuilt generation reflects preserved edit")
            self.assertEqual(h.compile_count(), 0, "unchanged launch after rebuild compiles none")

    def test_forced_miss(self):
        with sandbox() as s:
            h = Harness(s)
            h.setup_ok()
            h.reset_logs()
            proc = h.rebuild("y")
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            prepares = h.prepare_events()
            self.assertEqual(len(prepares), 1)
            self.assertTrue(prepares[0].get("force"), "rebuild forces a miss")
            self.assertEqual(h.compile_count(), 1, "forced miss compiles once")
            h.reset_logs()
            token = h.token()
            self.assertTrue(token.startswith("candidate:"), token)
            self.assertEqual(h.events(), [], "unchanged launch after forced miss starts no Bun")

    def test_bad_anchor(self):
        with sandbox() as s:
            h = Harness(s)
            h.setup_ok()
            baseline = h.token()
            h.append(
                s.agent("a") / "extensions" / "global-sentinel.ts",
                "\n// triggers rediscovery before bad anchor\n",
            )
            h.set_control(bad_anchor=True)
            h.reset_logs()
            proc = h.setup("y")
            self.assertNotEqual(proc.returncode, 0, proc.stdout)
            self.assert_build(proc.stdout, "Failed")
            self.assertEqual(h.token(), "official-token")
            self.assertEqual(len(h.prepare_events()), 1, "bad anchor is not retried as attributed")
            self.assertEqual(h.compile_count(), 0, "bad anchor publishes no build")
            candidate = h.read_log(h.candidate_log)
            self.assertFalse(
                any(event.get("args") == ["--fixture-token"] for event in candidate),
                "stale generation must not run after failed patch",
            )

            h.clear_control()
            h.reset_logs()
            proc = h.setup("y")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(h.compile_count(), 1)
            rebuilt = h.token()
            self.assertNotEqual(rebuilt, baseline)

    def test_incompatible_dependencies(self):
        with sandbox() as s:
            h = Harness(s)
            h.setup_ok()
            prepares = h.prepare_events()
            self.assertEqual(len(prepares), 1)
            entries = {entry["source"]: entry for entry in prepares[0]["entries"]}
            ext_a = next(entry for source, entry in entries.items() if "/extensions/ext-a/" in source)
            ext_b = next(entry for source, entry in entries.items() if "/extensions/ext-b/" in source)
            a_shared = str(s.conflicting_dependencies["a"] / "index.js")
            b_shared = str(s.conflicting_dependencies["b"] / "index.js")
            self.assertIn(a_shared, ext_a["dependencies"])
            self.assertNotIn(b_shared, ext_a["dependencies"])
            self.assertIn(b_shared, ext_b["dependencies"])
            self.assertNotIn(a_shared, ext_b["dependencies"])

            bundles_dir = h.state_root / "bundles"
            initial = {
                path.name: path.read_text(encoding="utf-8")
                for path in bundles_dir.glob("*.js")
            }
            a_bundle = next(
                text for text in initial.values()
                if "/extensions/ext-a/" in text and "/extensions/ext-b/" not in text
            )
            b_bundle = next(
                text for text in initial.values()
                if "/extensions/ext-b/" in text and "/extensions/ext-a/" not in text
            )
            self.assertIn('shared = "1.0.0"', a_bundle)
            self.assertNotIn('shared = "2.0.0"', a_bundle)
            self.assertIn('shared = "2.0.0"', b_bundle)
            self.assertNotIn('shared = "1.0.0"', b_bundle)

            a_dep = s.conflicting_dependencies["a"] / "index.js"
            h.append(a_dep, "\n// updated a dependency\n")
            h.reset_logs()
            proc = h.setup("y")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(h.compile_count(), 1)
            after_a = {
                path.name: path.read_text(encoding="utf-8")
                for path in bundles_dir.glob("*.js")
            }
            self.assertEqual(len(after_a), len(initial))
            changed = [name for name in initial if initial[name] != after_a[name]]
            self.assertEqual(len(changed), 1, "only the owning dependency bundle changes")
            changed_text = after_a[changed[0]]
            self.assertIn("updated a dependency", changed_text)
            self.assertIn("/extensions/ext-a/", changed_text)
            unchanged_b = next(
                text for name, text in after_a.items()
                if name not in changed and "/extensions/ext-b/" in text
            )
            self.assertEqual(unchanged_b, b_bundle)
            self.assertIn('shared = "2.0.0"', unchanged_b)

            b_dep = s.conflicting_dependencies["b"] / "index.js"
            h.append(b_dep, "\n// updated b dependency\n")
            h.reset_logs()
            proc = h.setup("y")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(h.compile_count(), 1)
            final = {
                path.name: path.read_text(encoding="utf-8")
                for path in bundles_dir.glob("*.js")
            }
            final_b = next(
                text for text in final.values()
                if "/extensions/ext-b/" in text and "/extensions/ext-a/" not in text
            )
            self.assertIn("updated b dependency", final_b)
            self.assertIn('shared = "2.0.0"', final_b)
            self.assertNotIn('shared = "1.0.0"', final_b)

    def test_unlocalized_failure(self):
        with sandbox() as s:
            h = Harness(s)
            h.setup_ok()
            baseline = h.token()
            h.append(
                s.agent("a") / "extensions" / "global-sentinel.ts",
                "\n// triggers new candidate before probe\n",
            )
            h.set_control(probe_failure="unverified")
            h.reset_logs()
            proc = h.setup("y")
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            self.assert_build(proc.stdout, "Using official Pi")
            self.assertNotIn("Extensions match official Pi", proc.stdout)
            self.assertNotIn("Activated the build", proc.stdout)
            self.assertEqual(h.compile_count(), 1, "candidate built before unlocalized probe failure")
            self.assertTrue((h.state_root / "pending.json").is_file())
            candidate = h.read_log(h.candidate_log)
            self.assertTrue(
                any("--mode" in event.get("args", []) for event in candidate),
                "candidate probe ran and failed without verification",
            )
            proc = h.launch("--fixture-token")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(proc.stdout.strip(), "official-token")
            self.assertNotEqual(h.token(), baseline)

    def test_consent(self):
        with sandbox() as s:
            h = Harness(s)
            refused = h.setup("n")
            self.assertEqual(refused.returncode, 0, refused.stderr)
            self.assert_declined(refused.stdout)
            self.assertIn(RISK, flat(refused.stdout))
            self.assertIn("Run this test? [y/N] ", refused.stdout)
            self.assertEqual(h.compile_count(), 1)
            self.assertTrue((h.state_root / "pending.json").is_file())
            self.assertFalse((h.state_root / "consent.json").is_file())
            proc = h.launch("--fixture-token")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(proc.stdout.strip(), "official-token")

            h.reset_logs()
            approved = h.setup("y")
            self.assertEqual(approved.returncode, 0, approved.stderr)
            self.assertIn("Run this test? [y/N] ", approved.stdout)
            self.assert_steps(approved.stdout, "Extensions match official Pi")
            self.assert_build(approved.stdout, "Build active", 3)
            self.assertEqual(h.compile_count(), 1)
            self.assertFalse((h.state_root / "pending.json").is_file())
            self.assertTrue((h.state_root / "consent.json").is_file())
            approved_token = h.token()
            self.assertTrue(approved_token.startswith("candidate:"), approved_token)

            h.append(
                s.agent("a") / "extensions" / "global-sentinel.ts",
                "\n// invalidates stored consent\n",
            )
            h.reset_logs()
            for _ in range(2):
                proc = h.launch("--fixture-token")
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertEqual(proc.stdout.strip(), "official-token")
                self.assertIn("run pi-aot rebuild", proc.stderr)
            self.assertEqual(h.events(), [], "a launch does not build what it cannot ask to test")

    def test_package_change_asks(self):
        with sandbox() as s:
            h = Harness(s)
            h.setup_ok()
            sentinel = s.agent("a") / "extensions" / "global-sentinel.ts"
            update = (h.launcher, "run", "--", "update", "--all")

            # Without a terminal nothing can ask, so nothing is built.
            h.append(sentinel, "\n// updated once\n")
            h.reset_logs()
            quiet = s.run([str(arg) for arg in update], agent="a", timeout=60)
            self.assertNotIn("Run this test?", quiet.stdout + quiet.stderr)
            self.assertEqual(h.events(), [])
            self.assertEqual(h.token(), "official-token")

            declined = h.terminal(*update, answer="n")
            self.assertEqual(declined.returncode, quiet.returncode)
            self.assert_declined(declined.stdout)
            self.assertEqual(h.compile_count(), 1)
            h.reset_logs()
            self.assertEqual(h.token(), "official-token")
            self.assertEqual(h.events(), [])

            approved = h.terminal(*update, answer="y")
            self.assertEqual(approved.returncode, quiet.returncode)
            self.assertIn("Run this test?", approved.stdout)
            self.assert_build(approved.stdout, "Build active", 3)
            self.assertTrue(h.token().startswith("candidate:"))

            # The approval still holds when an update changes nothing.
            again = h.terminal(*update, answer="n")
            self.assertNotIn("Run this test?", again.stdout)
            self.assertTrue(h.token().startswith("candidate:"))

    def test_rollback_after_removal(self):
        with sandbox() as s:
            h = Harness(s)
            h.setup_ok()
            sentinel = s.agent("a") / "extensions" / "global-sentinel.ts"
            h.append(sentinel, "\n// second generation\n")
            proc = h.setup("y")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            sentinel.unlink()
            h.reset_logs()
            proc = h.setup("y")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(h.compile_count(), 1, "removal builds a new generation")
            active = h.token()
            self.assertTrue(active.startswith("candidate:"), active)

            h.reset_logs()
            proc = h.rollback()
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertIn("Using official Pi", proc.stdout.splitlines())
            self.assertIn("no longer matches", proc.stdout)
            self.assertIsNone(json.loads((h.state_root / "active.json").read_text())["current"])
            self.assertEqual(h.events(), [], "rollback after removal starts no Bun")

            h.reset_logs()
            proc = h.launch("--fixture-token")
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual(proc.stdout.strip(), "official-token")
            self.assertEqual(h.events(), [], "fallback launch after rollback starts no Bun")


if __name__ == "__main__":
    unittest.main()
