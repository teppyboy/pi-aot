import importlib
import io
import json
import subprocess
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path

audit = importlib.import_module("release.export").audit


def result_row(**overrides):
    row = {
        "runId": "run-1",
        "seed": 1,
        "round": 1,
        "block": 1,
        "warmup": False,
        "variant": "node",
        "phase": "warm",
        "target": "linux-x64",
        "pi": "1.10.0",
        "bun": "fixture",
        "adapter": "v1",
        "artifact": "fixture",
        "fixtureHash": "fixture-hash",
        "profileHash": "profile-hash",
        "registrationHash": "registration-hash",
        "launcher": "pi",
        "rpcMs": 1.0,
        "cpuMs": 1.0,
        "peakRssBytes": 1,
        "mainPssBytes": 1,
        "treePssBytes": 1,
        "binaryBytes": 1,
        "phaseMs": 1.0,
        "error": None,
    }
    row.update(overrides)
    return row


def write_jsonl(path, rows):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("".join(json.dumps(row) + "\n" for row in rows))


class PrivacyContractTests(unittest.TestCase):
    def make_root(self, tmp):
        root = Path(tmp)
        (root / "release").mkdir(parents=True)
        (root / "release" / "allowlist.txt").write_text(
            "docs/*.md\npublic/*.jsonl\n"
        )
        return root

    def test_public_source_allowlist(self):
        export = importlib.import_module("release.export")
        patterns = export.load_allowlist(Path(__file__).resolve().parents[1])
        for path in (
            ".gitignore", "README.md", "CONTRIBUTING.md", "AGENTS.md", "SECURITY.md",
            "docs/research/pi-aot-v1.md", "npm/README.md", "ci/check.py", "ci/candidate.py",
            ".github/workflows/check.yml", ".github/workflows/candidate.yml",
            "install/install.sh", "install/install.ps1", "release/targets.json",
            "release/evidence.py", "release/package.py", "release/qualify.py",
            "tests/fixtures/workers/dist/extensions/codemode/quickjs.txt",
            "tests/fixtures/workers/dist/utils/photon_rs_bg.txt",
        ):
            self.assertTrue(export.is_allowed(path, patterns), path)
        for path in (
            "bench.py", "results.jsonl", "results-bolt/results.csv", "systemd/legacy.service",
            "tests/fixtures/workers/dist/extensions/codemode/quickjs.wasm",
        ):
            self.assertFalse(export.is_allowed(path, patterns), path)

    def test_export_only_index_bytes(self):
        export = importlib.import_module("release.export").export_tracked
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            repo.mkdir()
            self.make_root(repo)
            (repo / "docs").mkdir()
            source = repo / "docs/example.md"
            source.write_text("tracked")
            subprocess.run(["git", "init", "-q"], cwd=repo, check=True)
            subprocess.run(["git", "add", "."], cwd=repo, check=True)
            source.write_text("untracked edits")
            out = Path(tmp) / "out"
            export(repo, out)
            self.assertEqual((out / "docs/example.md").read_text(), "tracked")
            source.unlink()
            source.symlink_to(repo / "release/allowlist.txt")
            subprocess.run(["git", "add", "."], cwd=repo, check=True)
            with self.assertRaises(ValueError):
                export(repo, Path(tmp) / "other")

    def test_unsafe_zip(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = self.make_root(tmp)
            with zipfile.ZipFile(root / "bundle.zip", "w") as archive:
                archive.writestr("../outside", "text")
                link = zipfile.ZipInfo("link")
                link.external_attr = 0o120777 << 16
                archive.writestr(link, "outside")
            self.assertEqual(sum("unsafe archive member" in f for f in audit(root)), 2)

    def test_leak(self):
        personal = "/" + "home" + "/" + "analyst" + "/" + "work"
        key_marker = "-----BE" + "GIN " + "PRIVATE " + "KEY" + "-----"
        key_body = "synthetic-key-material-should-not-appear"

        with tempfile.TemporaryDirectory() as tmp:
            root = self.make_root(tmp)
            (root / "docs").mkdir()
            (root / "docs" / "clean.md").write_text("public documentation\n")
            write_jsonl(root / "public" / "sample.jsonl", [result_row()])
            self.assertEqual(audit(root), [])

        cases = [
            ("personal path", "docs/personal.md", personal + "\n", "personal path"),
            (
                "key",
                "docs/key.txt",
                key_marker + "\n" + key_body + "\n",
                "key",
            ),
            (
                "session",
                "home/.pi/agent/sessions/session.json",
                '{"turns": []}\n',
                "session",
            ),
            ("binary", "tools/payload.bin", b"\x7f" + b"ELF" + b"\x00payload", "binary"),
            (
                "unapproved jsonl",
                "raw/results.jsonl",
                json.dumps(result_row()) + "\n",
                "unapproved",
            ),
            (
                "invalid approved jsonl",
                "public/bad.jsonl",
                json.dumps({"session": "private"}) + "\n",
                "schema",
            ),
        ]
        for name, rel, content, expected in cases:
            with self.subTest(case=name), tempfile.TemporaryDirectory() as tmp:
                root = self.make_root(tmp)
                path = root / rel
                path.parent.mkdir(parents=True, exist_ok=True)
                if isinstance(content, bytes):
                    path.write_bytes(content)
                else:
                    path.write_text(content)
                findings = audit(root)
                self.assertTrue(findings, f"missed {name}")
                joined = "\n".join(findings)
                self.assertIn(expected, joined)
                self.assertNotIn(key_body, joined)
                self.assertNotIn(personal, joined)

        with tempfile.TemporaryDirectory() as tmp:
            root = self.make_root(tmp)
            archive = root / "docs" / "bundle.zip"
            archive.parent.mkdir(parents=True, exist_ok=True)
            with zipfile.ZipFile(archive, "w") as zf:
                zf.writestr("inner/secret.jsonl", json.dumps(result_row()) + "\n")
            findings = audit(root)
            self.assertTrue(findings, "missed jsonl inside zip")
            self.assertTrue(any("bundle.zip" in item for item in findings))
            self.assertTrue(any("unapproved" in item for item in findings))

        with tempfile.TemporaryDirectory() as tmp:
            root = self.make_root(tmp)
            archive = root / "docs" / "bundle.tar.gz"
            archive.parent.mkdir(parents=True, exist_ok=True)
            body = (key_marker + "\n" + key_body + "\n").encode()
            with tarfile.open(archive, "w:gz") as tf:
                info = tarfile.TarInfo("docs/key.txt")
                info.size = len(body)
                tf.addfile(info, io.BytesIO(body))
            findings = audit(root)
            self.assertTrue(findings, "missed key inside tar.gz")
            joined = "\n".join(findings)
            self.assertIn("key", joined)
            self.assertNotIn(key_body, joined)

        with tempfile.TemporaryDirectory() as tmp:
            root = self.make_root(tmp)
            archive = root / "docs" / "nested.zip"
            archive.parent.mkdir(parents=True, exist_ok=True)
            inner = io.BytesIO()
            with zipfile.ZipFile(inner, "w") as iz:
                iz.writestr("nested/session.jsonl", "{}\n")
            with zipfile.ZipFile(archive, "w") as zf:
                zf.writestr("inner.zip", inner.getvalue())
            findings = audit(root)
            self.assertTrue(findings, "missed nested archive leak")


if __name__ == "__main__":
    unittest.main()
