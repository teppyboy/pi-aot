import copy
import hashlib
import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
import zipfile
from contextlib import contextmanager
from pathlib import Path

from release.evidence import assemble
from release.qualify import qualify
from tests.test_gate import native_schema

REPO = Path(__file__).resolve().parents[1]
TARGET = "linux-x64"
PI_VERSION = "1.10.0"
REVISION = "c" * 40
COMPILER_SHA = "d" * 64


def sha(data):
    return hashlib.sha256(data).hexdigest()


def write(root, rel, data):
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return sha(data)


def make_rows(artifact_sha, target=TARGET, pi=PI_VERSION):
    rounds = (
        (1, 173, {"node": 100.0, "core-aot": 80.0, "embedded-aot": 50.0}),
        (2, 941, {"node": 95.0, "core-aot": 75.0, "embedded-aot": 45.0}),
    )
    rows = []
    for round_no, seed, medians in rounds:
        for variant, median in medians.items():
            artifact = artifact_sha if variant != "node" else variant
            for block in range(11):
                rows.append(
                    {
                        "runId": f"round-{round_no}-seed-{seed}",
                        "seed": seed,
                        "round": round_no,
                        "block": block,
                        "warmup": block == 0,
                        "variant": variant,
                        "phase": "warm",
                        "target": target,
                        "pi": pi,
                        "bun": "fixture-bun",
                        "adapter": "fixture-adapter",
                        "artifact": artifact,
                        "fixtureHash": "fixture-hash",
                        "profileHash": "profile-hash",
                        "registrationHash": "registration-hash",
                        "launcher": "pi" if variant == "node" else "pi-aot",
                        "rpcMs": median,
                        "cpuMs": None,
                        "peakRssBytes": None,
                        "mainPssBytes": None,
                        "treePssBytes": None,
                        "binaryBytes": None,
                        "phaseMs": median,
                        "error": None,
                    }
                )
    for row in rows:
        native_schema(row, COMPILER_SHA)
    return rows


def write_rows(root, rows, name="raw.jsonl"):
    text = "".join(json.dumps(row, sort_keys=True) + "\n" for row in rows)
    return write(root, name, text.encode("utf-8"))


def write_manifest(root, manifest):
    (root / "manifest.json").write_text(
        json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )


def archive_bytes():
    stream = io.BytesIO()
    with zipfile.ZipFile(stream, "w") as archive:
        archive.writestr(zipfile.ZipInfo("pi-aot"), b"test launcher")
    return stream.getvalue()


def build(root, version=PI_VERSION):
    artifact_sha = write(
        root, f"artifacts/pi-aot-{TARGET}.zip", archive_bytes()
    )
    adapter_sha = write(root, "inputs/adapter-main.js", b"export const adapter = 1;\n")
    pi_sha = write(root, "inputs/pi-package.json", json.dumps({"version": version}).encode())
    audit_sha = write(root, "audit.txt", b"publication audit approved\n")
    rows = make_rows(artifact_sha, pi=version)
    raw_sha = write_rows(root, rows)
    manifest = {
        "schema": 1,
        "synthetic": False,
        "target": TARGET,
        "revision": REVISION,
        "host": {"os": "linux", "arch": "x64"},
        "pi": {"layout": "managed", "version": version},
        "compiler": {"digest": COMPILER_SHA},
        "artifact": {
            "target": TARGET,
            "file": f"pi-aot-{TARGET}.zip",
            "sha256": artifact_sha,
            "path": f"artifacts/pi-aot-{TARGET}.zip",
        },
        "inputs": [
            {"path": "inputs/adapter-main.js", "sha256": adapter_sha},
            {"path": "inputs/pi-package.json", "sha256": pi_sha},
        ],
        "acceptance": {
            "passed": True,
            "suite": "acceptance-v1",
            "artifactSha256": artifact_sha,
        },
        "workers": {
            "imageResize": {"passed": True},
            "codemode": {"passed": True},
        },
        "fallback": {"launch": {"passed": True}},
        "audit": {
            "path": "audit.txt",
            "sha256": audit_sha,
            "signedOffBy": "Synthetic Reviewer",
            "signedOffAt": "2026-12-21T00:00:00Z",
            "revision": REVISION,
            "artifactSha256": artifact_sha,
        },
        "verification": [
            {"command": ["cargo", "test", "--locked"], "exitCode": 0},
            {
                "command": ["python3", "-m", "unittest", "discover", "-s", "tests", "-v"],
                "exitCode": 0,
            },
        ],
        "raw": [{"path": "raw.jsonl", "sha256": raw_sha}],
    }
    write_manifest(root, manifest)
    return {"manifest": manifest, "rows": rows}


@contextmanager
def run_dir(version=PI_VERSION):
    with tempfile.TemporaryDirectory(prefix="pi-aot-evidence-") as tmp:
        root = Path(tmp)
        info = build(root, version)
        yield root, info


class EvidenceContractTests(unittest.TestCase):
    def test_wrong_launcher(self):
        with run_dir() as (root, info):
            for row in info["rows"]:
                row["native"]["launcherSha256"] = "e" * 64
            manifest = info["manifest"]
            manifest["raw"][0]["sha256"] = write_rows(root, info["rows"])
            write_manifest(root, manifest)
            with self.assertRaisesRegex(ValueError, "launcher"):
                assemble(root)

    def test_wrong_compiler(self):
        with run_dir() as (root, info):
            manifest = info["manifest"]
            manifest["compiler"]["digest"] = "e" * 64
            write_manifest(root, manifest)
            with self.assertRaisesRegex(ValueError, "compiler"):
                assemble(root)

    def test_incomplete(self):
        with tempfile.TemporaryDirectory(prefix="pi-aot-evidence-") as empty, self.assertRaises(
            ValueError
        ):
            assemble(Path(empty))

        with run_dir() as (root, info):
            record = assemble(root)
            self.assertTrue(qualify(record))
            for name in ("acceptance", "workers", "fallback", "audit", "verification", "raw"):
                with self.subTest(missing=name):
                    manifest = copy.deepcopy(info["manifest"])
                    del manifest[name]
                    write_manifest(root, manifest)
                    with self.assertRaises(ValueError):
                        assemble(root)
            write_manifest(root, info["manifest"])

            with self.subTest(synthetic=True):
                manifest = copy.deepcopy(info["manifest"])
                manifest["synthetic"] = True
                write_manifest(root, manifest)
                with self.assertRaises(ValueError):
                    assemble(root)
                test_record = copy.deepcopy(record)
                test_record["synthetic"] = True
                self.assertFalse(qualify(test_record))
                write_manifest(root, info["manifest"])

            for path in ("acceptance", "workers.imageResize", "workers.codemode", "fallback.launch"):
                with self.subTest(synthetic=path):
                    manifest = copy.deepcopy(info["manifest"])
                    candidate = copy.deepcopy(record)
                    for result in (manifest, candidate):
                        for field in path.split("."):
                            result = result[field]
                        result["synthetic"] = True
                    self.assertFalse(qualify(candidate))
                    write_manifest(root, manifest)
                    with self.assertRaises(ValueError):
                        assemble(root)
            write_manifest(root, info["manifest"])

            with self.subTest(missing_raw_file=True):
                (root / "raw.jsonl").unlink()
                with self.assertRaises(ValueError):
                    assemble(root)

    def test_managed_version(self):
        with run_dir("1.11.2") as (root, info):
            record = assemble(root)
            self.assertEqual(record["pi"], info["manifest"]["pi"])
            self.assertTrue(qualify(record))
        for version in ("../1.11.2", "latest"):
            with run_dir(version) as (root, _), self.assertRaises(ValueError):
                assemble(root)

    def test_contract(self):
        with run_dir() as (root, info):
            record = assemble(root)
            manifest = info["manifest"]
            self.assertTrue(qualify(record))
            self.assertIs(record["synthetic"], False)
            self.assertEqual(record["target"], TARGET)
            self.assertEqual(record["host"], {"os": "linux", "arch": "x64"})
            self.assertEqual(record["gate"]["rows"], info["rows"])
            self.assertEqual(len(record["gate"]["rounds"]), 2)
            evidence = record["evidence"]
            self.assertEqual(evidence["platform"], {"os": "linux", "arch": "x64"})
            self.assertEqual(evidence["revision"], REVISION)
            self.assertEqual(
                evidence["artifact"],
                {
                    "path": f"artifacts/pi-aot-{TARGET}.zip",
                    "sha256": manifest["artifact"]["sha256"],
                },
            )
            self.assertEqual(evidence["inputs"], manifest["inputs"])
            self.assertEqual(evidence["compiler"], {"digest": COMPILER_SHA})
            self.assertEqual(
                evidence["audit"],
                {
                    "path": "audit.txt",
                    "sha256": manifest["audit"]["sha256"],
                    "signedOffBy": "Synthetic Reviewer",
                    "signedOffAt": "2026-12-21T00:00:00Z",
                    "revision": REVISION,
                    "artifactSha256": manifest["artifact"]["sha256"],
                },
            )
            self.assertEqual(evidence["verification"], manifest["verification"])
            self.assertEqual(evidence["raw"], manifest["raw"])
            self.assertEqual(evidence["gate"], {"passed": True})

    def test_rejects_stale_and_traversal(self):
        with run_dir() as (root, info):
            manifest = info["manifest"]
            base = copy.deepcopy(manifest)

            def reset():
                write_manifest(root, base)

            with self.subTest(case="changed input bytes"):
                (root / "inputs" / "adapter-main.js").write_bytes(b"changed\n")
                with self.assertRaises(ValueError):
                    assemble(root)
                reset()
                write(root, "inputs/adapter-main.js", b"export const adapter = 1;\n")

            with self.subTest(case="changed artifact bytes"):
                (root / "artifacts" / f"pi-aot-{TARGET}.zip").write_bytes(b"other\n")
                with self.assertRaises(ValueError):
                    assemble(root)
                reset()
                write(
                    root,
                    f"artifacts/pi-aot-{TARGET}.zip",
                    archive_bytes(),
                )

            with self.subTest(case="changed audit bytes"):
                (root / "audit.txt").write_bytes(b"tampered\n")
                with self.assertRaises(ValueError):
                    assemble(root)
                reset()
                write(root, "audit.txt", b"publication audit approved\n")

            for name, mutate in (
                ("stale audit revision", lambda m: m["audit"].update(revision="e" * 40)),
                (
                    "stale audit artifact",
                    lambda m: m["audit"].update(artifactSha256="e" * 64),
                ),
                ("failed acceptance", lambda m: m["acceptance"].update(passed=False)),
                (
                    "failed worker",
                    lambda m: m["workers"]["codemode"].update(passed=False),
                ),
                (
                    "failed fallback",
                    lambda m: m["fallback"]["launch"].update(passed=False),
                ),
                (
                    "failed verification",
                    lambda m: m["verification"][0].update(exitCode=1),
                ),
                ("missing signer", lambda m: m["audit"].pop("signedOffBy")),
                ("missing verification", lambda m: m.update(verification=[])),
                ("raw traversal", lambda m: m["raw"][0].update(path="../raw.jsonl")),
                (
                    "input traversal",
                    lambda m: m["inputs"][0].update(path="../outside.js"),
                ),
                (
                    "absolute artifact path",
                    lambda m: m["artifact"].update(path=str(root / f"{TARGET}.zip")),
                ),
                (
                    "audit traversal",
                    lambda m: m["audit"].update(path="sub/../../audit.txt"),
                ),
            ):
                with self.subTest(case=name):
                    changed = copy.deepcopy(base)
                    mutate(changed)
                    write_manifest(root, changed)
                    with self.assertRaises(ValueError):
                        assemble(root)
            reset()

            with self.subTest(case="symlink raw reference"):
                os.symlink(root / "raw.jsonl", root / "link.jsonl")
                changed = copy.deepcopy(base)
                changed["raw"][0]["path"] = "link.jsonl"
                write_manifest(root, changed)
                with self.assertRaises(ValueError):
                    assemble(root)
                reset()
                (root / "link.jsonl").unlink()

            with self.subTest(case="wrong row target"):
                rows = make_rows(base["artifact"]["sha256"], target="darwin-x64")
                changed = copy.deepcopy(base)
                changed["raw"][0]["sha256"] = write_rows(root, rows)
                write_manifest(root, changed)
                with self.assertRaises(ValueError):
                    assemble(root)
                reset()

            with self.subTest(case="wrong row pi"):
                rows = make_rows(base["artifact"]["sha256"], pi="1.9.0")
                changed = copy.deepcopy(base)
                changed["raw"][0]["sha256"] = write_rows(root, rows)
                write_manifest(root, changed)
                with self.assertRaises(ValueError):
                    assemble(root)
                reset()

            with self.subTest(case="losing gate"):
                rows = make_rows(base["artifact"]["sha256"])
                for row in rows:
                    if row["variant"] == "embedded-aot":
                        row["rpcMs"] = 120.0
                changed = copy.deepcopy(base)
                changed["raw"][0]["sha256"] = write_rows(root, rows)
                write_manifest(root, changed)
                with self.assertRaises(ValueError):
                    assemble(root)
                reset()

            with self.subTest(case="changed raw bytes"):
                write_rows(root, info["rows"] + info["rows"][:1])
                with self.assertRaises(ValueError):
                    assemble(root)
            reset()

    def test_cli(self):
        with run_dir() as (root, info):
            done = subprocess.run(
                [sys.executable, str(REPO / "release" / "evidence.py"), str(root)],
                cwd=str(REPO),
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertEqual(done.returncode, 0, done.stderr)
            record = json.loads(done.stdout)
            self.assertTrue(qualify(record))

            manifest = copy.deepcopy(info["manifest"])
            manifest["synthetic"] = True
            write_manifest(root, manifest)
            failed = subprocess.run(
                [sys.executable, str(REPO / "release" / "evidence.py"), str(root)],
                cwd=str(REPO),
                capture_output=True,
                text=True,
                timeout=30,
            )
            self.assertNotEqual(failed.returncode, 0)
            self.assertEqual(failed.stdout, "")
            self.assertTrue(failed.stderr.strip())


if __name__ == "__main__":
    unittest.main()
