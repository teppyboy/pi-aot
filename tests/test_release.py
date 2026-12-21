import copy
import hashlib
import importlib
import json
import re
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from test_qualify import make_record

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github" / "workflows" / "candidate.yml"


def candidate_module():
    return importlib.import_module("ci.candidate")


def elf_linux_x64():
    return b"\x7fELF\x02\x01\x01\x00" + b"\x00" * 10 + struct.pack("<H", 62)


def _git(repo, *args):
    subprocess.run(["git", "-C", str(repo), *args], check=True, capture_output=True)


def make_repo(tmp: Path) -> Path:
    repo = tmp / "repo"
    repo.mkdir()
    (repo / "release").mkdir()
    (repo / "docs").mkdir()
    shutil.copytree(ROOT / "npm", repo / "npm")
    allowlist = "\n".join(
        [
            "LICENSE",
            "Cargo.toml",
            "Cargo.lock",
            "THIRD-PARTY-NOTICES.txt",
            "npm/**",
            "docs/licensing.md",
            "release/allowlist.txt",
            "tests/fixtures/**",
            "",
        ]
    )
    (repo / "release" / "allowlist.txt").write_text(allowlist, encoding="utf-8")
    for name in ("LICENSE", "Cargo.toml", "Cargo.lock"):
        shutil.copy2(ROOT / name, repo / name)
    shutil.copy2(ROOT / "docs" / "licensing.md", repo / "docs" / "licensing.md")
    (repo / "THIRD-PARTY-NOTICES.txt").write_text(
        "Third-party notices: Pi and Bun remain under their own licenses.\n",
        encoding="utf-8",
    )
    (repo / "tests" / "fixtures").mkdir(parents=True)
    _git(repo, "init", "-q")
    _git(repo, "add", ".")
    return repo


class ReleaseContractTests(unittest.TestCase):
    def test_dry_run(self):
        module = candidate_module()
        self.assertEqual(module.candidate("freebsd-x64"), 2)

        record = make_record()
        self.assertFalse(module.can_promote("linux-x64", record))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "release").mkdir()
            (root / "release" / "targets.json").write_text(
                json.dumps({"schema": 1, "targets": {"linux-x64": {"qualified": True}}}),
                encoding="utf-8",
            )
            self.assertFalse(module.can_promote("linux-x64", record, root=root))
            registry = root / "release" / "targets.json"
            for digest in ("0" * 64, record["artifact"]["sha256"]):
                entry = {"qualified": True, "sha256": digest}
                registry.write_text(json.dumps({"schema": 1, "targets": {"linux-x64": entry}}))
                self.assertEqual(module.can_promote("linux-x64", record, root=root),
                                 digest == record["artifact"]["sha256"])
            cases = [
                ("synthetic", lambda item: item.update(synthetic=True)),
                ("missing worker", lambda item: item["workers"].pop("codemode")),
                ("losing round", lambda item: item["gate"]["rounds"][1]["medians"].update(
                    **{"embedded-aot": 100.0})),
                ("missing artifact sha", lambda item: item["artifact"].pop("sha256")),
                ("wrong target", lambda item: item.update(target="linux-arm64")),
            ]
            for name, mutate in cases:
                with self.subTest(case=name):
                    broken = copy.deepcopy(record)
                    mutate(broken)
                    self.assertFalse(module.can_promote("linux-x64", broken, root=root))
            self.assertFalse(module.can_promote("linux-x64", None, root=root))
            missing_registry = root / "absent"
            self.assertFalse(
                module.can_promote("linux-x64", record, root=missing_registry)
            )
            unqualified = root / "unqualified"
            (unqualified / "release").mkdir(parents=True)
            (unqualified / "release" / "targets.json").write_text(
                json.dumps({"schema": 1, "targets": {"linux-x64": {"qualified": False}}}),
                encoding="utf-8",
            )
            self.assertFalse(module.can_promote(
                "linux-x64", record, root=unqualified
            ))

        proc = subprocess.run(
            [sys.executable, str(ROOT / "ci" / "candidate.py"),
             "linux-x64", "--promote"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            timeout=30,
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("promotion blocked", proc.stdout + proc.stderr)
        self.assertFalse((ROOT / "dist").exists())

        text = WORKFLOW.read_text(encoding="utf-8")
        lowered = text.lower()
        for forbidden in (
            "publish",
            "deploy",
            "upload",
            "twine",
            "gh release",
            "docker push",
            "secrets.",
            "registry.npmjs.org",
            "pypi",
            "contents: write",
        ):
            self.assertNotIn(forbidden, lowered)
        self.assertRegex(text, r"(?m)^  synthetic:\s*$")
        self.assertRegex(text, r"(?m)^  real-host:\s*$")
        self.assertIn("runs-on: ubuntu-latest", text)
        pythons = re.findall(r"python3?\s+ci/candidate\.py\s+linux-x64", text)
        self.assertGreaterEqual(len(pythons), 1)
        self.assertIn(
            "python3 -m unittest discover -s tests -p 'test_release.py' -v",
            text,
        )
        for ref in re.findall(r"uses:\s*(\S+)", text):
            self.assertRegex(ref, r"@v?\d+\.\d+\.\d+$")

    def test_staging(self):
        module = candidate_module()
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            repo = make_repo(base)
            binary = base / "pi-aot"
            binary.write_bytes(elf_linux_x64())
            adapter = base / "main.js"
            adapter.write_bytes(b"// synthetic bundled adapter\n")
            out = base / "private-out"
            evidence = module.stage_candidate(
                "linux-x64",
                repo_root=repo,
                output_root=out,
                binary=binary,
                adapter=adapter,
            )
            self.assertFalse(evidence["qualified"])
            self.assertFalse(evidence["promotion_allowed"])
            dist = out / "checkout" / "dist"
            zip_path = dist / "pi-aot-linux-x64.zip"
            self.assertTrue(zip_path.is_file())
            self.assertTrue((dist / "npm").is_dir())
            for archive in (
                zip_path,
                dist / "npm" / "pi-aot-0.1.0.tgz",
                dist / "npm" / "pi-aot-linux-x64-0.1.0.tgz",
            ):
                sidecar = archive.with_name(archive.name + ".sha256")
                self.assertTrue(sidecar.is_file(), f"missing checksum for {archive}")
                digest = hashlib.sha256(archive.read_bytes()).hexdigest()
                self.assertEqual(
                    sidecar.read_text(encoding="utf-8"),
                    f"{digest}  {archive.name}\n",
                )
            self.assertEqual(
                evidence["artifact"]["sha256"],
                hashlib.sha256(zip_path.read_bytes()).hexdigest(),
            )
            evidence_path = out / "evidence.json"
            self.assertTrue(evidence_path.is_file())
            self.assertEqual(stat.S_IMODE(evidence_path.stat().st_mode), 0o600)
            persisted = json.loads(evidence_path.read_text(encoding="utf-8"))
            self.assertFalse(persisted["qualified"])
            self.assertFalse(persisted["promotion_allowed"])
            self.assertEqual(persisted["artifact"]["file"], zip_path.name)
            self.assertFalse((repo / "dist").exists())

    def test_broken_fixture_blocks_staging(self):
        module = candidate_module()
        with tempfile.TemporaryDirectory() as tmp:
            base = Path(tmp)
            repo = make_repo(base)
            personal = "/" + "home" + "/" + "analyst" + "/" + "private"
            leak = repo / "tests" / "fixtures" / "leak.txt"
            leak.write_text(personal + "\n", encoding="utf-8")
            _git(repo, "add", ".")
            binary = base / "pi-aot"
            binary.write_bytes(elf_linux_x64())
            adapter = base / "main.js"
            adapter.write_bytes(b"// synthetic bundled adapter\n")
            out = base / "private-out"
            with self.assertRaises(ValueError) as error:
                module.stage_candidate(
                    "linux-x64",
                    repo_root=repo,
                    output_root=out,
                    binary=binary,
                    adapter=adapter,
                )
            self.assertIn("privacy audit", str(error.exception))
            self.assertFalse((out / "checkout" / "dist").exists())

    def test_notices_require_sources(self):
        module = candidate_module()
        with tempfile.TemporaryDirectory() as tmp:
            checkout = Path(tmp)
            shutil.copy2(ROOT / "LICENSE", checkout / "LICENSE")
            with self.assertRaises(ValueError):
                module._notices_bytes(checkout)


if __name__ == "__main__":
    unittest.main()
