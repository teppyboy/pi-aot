import json
import os
import socket
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from benchmark.fixture import materialize


def _deny_network(*args, **kwargs):
    raise AssertionError("fixture materialization attempted network access")


def _load(path):
    return json.loads(path.read_text())


class CorpusContractTests(unittest.TestCase):
    def test_repeatable(self):
        with tempfile.TemporaryDirectory(prefix="pi-aot-corpus-a-") as first, \
                tempfile.TemporaryDirectory(prefix="pi-aot-corpus-b-") as second:
            roots = (Path(first), Path(second))
            with mock.patch.object(socket, "socket", _deny_network), \
                    mock.patch.object(socket, "create_connection", _deny_network):
                digests = [materialize(root) for root in roots]

            self.assertRegex(digests[0], r"^[0-9a-f]{64}$")
            self.assertEqual(digests[0], digests[1])

            registrations = [_load(root / "registration.json") for root in roots]
            tool_sets = [tuple(entry["tools"] for entry in reg["entries"]) for reg in registrations]
            self.assertEqual(tool_sets[0], tool_sets[1])
            self.assertEqual(registrations[0]["tools"], registrations[1]["tools"])
            self.assertEqual(len(registrations[0]["tools"]), len(set(registrations[0]["tools"])))
            self.assertTrue(all(entry["tools"] for entry in registrations[0]["entries"]))

            private_home = str(Path.home())
            for root in roots:
                files = [path for path in root.rglob("*") if path.is_file()]
                self.assertTrue(files)
                for path in files:
                    self.assertFalse(path.is_symlink(), f"symlink in fixture: {path}")
                    text = path.read_text(encoding="utf-8")
                    self.assertNotIn(private_home, text)
                    self.assertNotIn(str(root), text)

    def test_manifest(self):
        with tempfile.TemporaryDirectory(prefix="pi-aot-corpus-manifest-") as tmp:
            root = Path(tmp)
            materialize(root)
            manifest = _load(root / "manifest.json")
            provenance = _load(root / "provenance.json")
            registration = _load(root / "registration.json")

            kinds = {entry["kind"] for entry in manifest["packages"]}
            kinds.update(entry["kind"] for entry in manifest["loose"])
            self.assertTrue({"npm", "git", "local", "loose"} <= kinds)
            self.assertEqual(manifest["license"], "MIT")
            self.assertTrue((root / "LICENSE").is_file())
            self.assertIn("MIT License", (root / "LICENSE").read_text(encoding="utf-8"))

            git = next(entry for entry in manifest["packages"] if entry["kind"] == "git")
            self.assertRegex(git["revision"], r"^[0-9a-f]{40}$")
            self.assertIn(git["revision"], git["spec"])

            local = _load(root / "agent/models.json")["providers"]["local"]
            self.assertEqual(local["baseUrl"], "http://127.0.0.1:1/v1")
            self.assertEqual(local["models"][0]["id"], "deterministic")
            provider = manifest["provider"]
            self.assertEqual(provider["kind"], "deterministic-local")
            self.assertFalse(provider["network"])
            self.assertFalse(provider["credentials"])
            self.assertTrue((root / provider["path"]).is_file())

            self.assertEqual(provenance["license"], "MIT")
            self.assertEqual(
                {item["id"] for item in provenance["sources"]},
                {
                    entry["id"]
                    for entry in manifest["packages"] + manifest["loose"]
                }
                | {provider["id"]},
            )

            self.assertTrue(registration["ordered"])
            self.assertEqual(registration["loadErrors"], [])
            self.assertEqual(
                registration["tools"],
                [tool for entry in registration["entries"] for tool in entry["tools"]],
            )
            for entry in registration["entries"]:
                for resource in entry["resources"]:
                    self.assertTrue((root / resource).is_file(), f"missing resource {resource}")

    def test_extensions_register(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            materialize(root)
            script = """
                const found = { tools: [], commands: [] };
                const callbacks = [];
                const api = {
                    on(event, callback) { if (event === 'session_start') callbacks.push(callback); },
                    getAllTools() { return found.tools.map(name => ({name})); },
                    registerTool(tool) { found.tools.push(tool.name); },
                    registerCommand(name) { found.commands.push(name); }
                };
                for (const entry of (await Bun.file('registration.json').json()).entries) {
                    await (await import('./' + entry.source)).default(api);
                }
                for (const callback of callbacks) await callback();
                console.log(JSON.stringify(found));
            """
            actual = json.loads(subprocess.check_output(
                ["bun", "-e", script], cwd=root, env={
                    "HOME": tmp, "PATH": os.environ["PATH"],
                    "PI_AOT_BENCH_REGISTRATION_FILE": str(root / "observed.json"),
                }
            ))
            expected = _load(root / "registration.json")
            self.assertEqual(_load(root / "observed.json"), {"tools": actual["tools"]})
            for key in ("tools", "commands"):
                self.assertEqual(actual[key], expected[key])

    def test_provider_matches_registration(self):
        with tempfile.TemporaryDirectory(prefix="pi-aot-corpus-provider-") as tmp:
            root = Path(tmp)
            materialize(root)
            manifest = _load(root / "manifest.json")
            registration = _load(root / "registration.json")
            provider = root / manifest["provider"]["path"]
            env = {
                "PATH": os.defpath,
                "HOME": str(root / "isolated-home"),
                "PYTHONDONTWRITEBYTECODE": "1",
            }
            request = '{"jsonrpc":"2.0","id":1,"method":"get_state"}\n'
            first = subprocess.run(
                [sys.executable, str(provider)],
                input=request,
                capture_output=True,
                text=True,
                env=env,
                cwd=root,
                timeout=10,
            )
            second = subprocess.run(
                [sys.executable, str(provider)],
                input=request,
                capture_output=True,
                text=True,
                env=env,
                cwd=root,
                timeout=10,
            )
            self.assertEqual(first.returncode, 0, first.stderr)
            self.assertEqual(second.returncode, 0, second.stderr)
            self.assertEqual(first.stdout, second.stdout)
            reply = json.loads(first.stdout)
            self.assertEqual(reply["id"], 1)
            result = reply["result"]
            self.assertTrue(result["deterministic"])
            self.assertEqual(result["method"], "get_state")
            self.assertEqual(result["tools"], registration["tools"])
            self.assertEqual(result["commands"], registration["commands"])
            self.assertEqual(
                result["entries"],
                [entry["id"] for entry in registration["entries"]],
            )
            self.assertFalse((root / "isolated-home").exists())


if __name__ == "__main__":
    unittest.main()
