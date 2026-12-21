import contextlib
import io
import json
import os
import statistics
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import benchmark.run as runner
from benchmark.gate import FIELDS, VARIANTS
from benchmark.measure import METADATA_FIELDS

SHA = "a" * 64


def _variants(_root, _fixture_root, _seed, _round):
    specs = {}
    for variant in VARIANTS:
        specs[variant] = {
            "command": ["/bin/true"],
            "env": {"HOME": "/unused", "PATH": os.defpath},
            "binary": "/bin/true",
            "target": "linux-x64",
            "pi": "1.10.0",
            "bun": "1.5.1-canary.1+bf1961009",
            "adapter": "v1",
            "artifact": SHA if variant == "embedded-aot" else f"{variant}-artifact",
            "profileHash": "profile-1",
            "registrationHash": "registration-1",
            "launcher": "/usr/bin/pi" if variant == "node" else "/opt/pi-aot/bin/pi-aot",
            "compiler": "bun-sha256",
            "timeoutMs": 5000,
            "pssDelaySeconds": 0.05,
        }
    return specs


class FakeSampler:
    def __init__(self, parity_loss=False, missing_pss=False):
        self.bases = {"node": 100.0, "core-aot": 80.0, "embedded-aot": 50.0}
        self.parity_loss = parity_loss
        self.missing_pss = missing_pss
        self.roots = []
        self.calls = []

    def __call__(self, variant, phase, root):
        spec = json.loads((root / "measure.json").read_text(encoding="utf-8"))
        assert set(spec["metadata"]) == set(METADATA_FIELDS)
        self.roots.append(root)
        metadata = spec["metadata"]
        rpc = (
            999.0
            if metadata["warmup"]
            else self.bases[variant] + metadata["block"] * 0.1
        )
        row = dict(metadata, registrationHash=SHA)
        if variant != "node":
            (root / "launch.json").write_text(json.dumps({"artifact": SHA}))
        row.update(
            {
                "variant": variant,
                "phase": phase,
                "rpcMs": rpc,
                "cpuMs": 1.0,
                "peakRssBytes": 1000,
                "mainPssBytes": None if self.missing_pss else 500,
                "treePssBytes": None if self.missing_pss else 700,
                "binaryBytes": 100,
                "phaseMs": rpc,
                "error": None,
            }
        )
        if self.parity_loss and variant == "embedded-aot":
            row["registrationHash"] = "registration-broken"
        assert set(row) == set(FIELDS)
        self.calls.append(row)
        return row


class RunnerContractTests(unittest.TestCase):
    def test_missing_native_inputs_do_not_fall_back_to_contract(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "run"
            config = Path(tmp) / "native.json"
            config.write_text(json.dumps({
                "archive": str(Path(tmp) / "missing.tar.gz"),
                "sha256": SHA,
                "node": str(Path(tmp) / "node"),
                "upstream": str(Path(tmp) / "upstream"),
                "compiler": str(Path(tmp) / "bun"),
                "compilerSha256": SHA,
            }))
            sampler = FakeSampler()
            with mock.patch.dict(os.environ, {}, clear=True), mock.patch.object(
                runner, "build_variants", _variants
            ), mock.patch.object(runner, "sample", sampler), contextlib.redirect_stderr(
                io.StringIO()
            ) as errors:
                status = runner.main([
                    "--root", str(root), "--seeds", "173", "941", "--native", str(config)
                ])
            self.assertEqual(status, 1, errors.getvalue())
            self.assertTrue(errors.getvalue().strip())
            self.assertEqual(sampler.calls, [])
            raw = root / "raw.jsonl"
            self.assertFalse(raw.exists() and raw.read_text().strip())

    def test_changed_selection(self):
        sampler = FakeSampler()

        def swapped(variant, phase, root):
            row = sampler(variant, phase, root)
            if variant == "embedded-aot" and not row["warmup"]:
                (root / "launch.json").write_text(json.dumps({"artifact": "f" * 64}))
            return row

        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(
            runner, "build_variants", _variants
        ), mock.patch.object(runner, "sample", swapped):
            self.assertEqual(runner.run(Path(tmp) / "run", (173, 941)), 1)

    def test_rounds(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "run"
            sampler = FakeSampler()
            with mock.patch.object(
                runner, "build_variants", _variants
            ), mock.patch.object(runner, "sample", sampler):
                status = runner.run(root, (173, 941))

            self.assertEqual(status, 0)
            rows = [
                json.loads(line)
                for line in (root / "raw.jsonl").read_text(encoding="utf-8").splitlines()
            ]
            self.assertEqual(len(rows), 66)
            self.assertTrue(runner.gate.evaluate_contract(rows))
            self.assertFalse(runner.gate.evaluate(rows))
            relabeled = [dict(row, runId=f"native-{row['round']:032x}") for row in rows]
            self.assertFalse(runner.gate.evaluate(relabeled))
            self.assertTrue(all(r["runId"].startswith("contract-") for r in rows))
            warmups = [row for row in rows if row["warmup"]]
            measured = [row for row in rows if not row["warmup"]]
            self.assertEqual(len(warmups), 6)
            self.assertGreaterEqual(len(measured), 60)
            self.assertTrue(all(row["phase"] == "warm" for row in rows))
            self.assertEqual({row["round"] for row in rows}, {1, 2})
            self.assertEqual({row["round"]: row["seed"] for row in rows}, {1: 173, 2: 941})
            self.assertEqual(len({row["runId"] for row in rows if row["round"] == 1}), 1)
            self.assertEqual(len({row["runId"] for row in rows if row["round"] == 2}), 1)
            for round_no in (1, 2):
                for variant in VARIANTS:
                    subset = [
                        row
                        for row in rows
                        if row["round"] == round_no and row["variant"] == variant
                    ]
                    self.assertEqual(
                        len([row for row in subset if row["warmup"]]), 1
                    )
                    blocks = [row["block"] for row in subset if not row["warmup"]]
                    self.assertEqual(len(blocks), 10)
                    self.assertEqual(len(set(blocks)), 10)
            self.assertEqual(len(set(sampler.roots)), len(sampler.roots))
            self.assertTrue((root / "charts.html").is_file())
            self.assertIn("PASS", (root / "charts.html").read_text(encoding="utf-8"))

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "run"
            sampler = FakeSampler(parity_loss=True)
            with mock.patch.object(
                runner, "build_variants", _variants
            ), mock.patch.object(runner, "sample", sampler):
                status = runner.run(root, (173, 941))

            self.assertNotEqual(status, 0)
            rows = [
                json.loads(line)
                for line in (root / "raw.jsonl").read_text(encoding="utf-8").splitlines()
            ]
            self.assertEqual(len([r for r in rows if r["warmup"]]), 6)
            self.assertGreaterEqual(len([r for r in rows if not r["warmup"]]), 60)
            medians = {
                variant: statistics.median(
                    row["rpcMs"]
                    for row in rows
                    if row["variant"] == variant and not row["warmup"]
                )
                for variant in VARIANTS
            }
            self.assertLess(medians["embedded-aot"], medians["node"])
            self.assertLess(medians["embedded-aot"], medians["core-aot"])
            self.assertTrue((root / "charts.html").is_file())
            self.assertIn("FAIL", (root / "charts.html").read_text(encoding="utf-8"))

    def test_pss_diagnostics(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "run"
            sampler = FakeSampler(missing_pss=True)
            with mock.patch.object(
                runner, "build_variants", _variants
            ), mock.patch.object(runner, "sample", sampler), contextlib.redirect_stderr(
                io.StringIO()
            ):
                status = runner.run(root, (173, 941))
            self.assertEqual(status, 0)
            notes = [
                json.loads(line)
                for line in (root / "diagnostics.jsonl").read_text(
                    encoding="utf-8"
                ).splitlines()
            ]
            self.assertTrue(notes)
            self.assertTrue(
                all("late PSS unavailable on slow RPC" in note["reason"] for note in notes)
            )

    def test_preserve_existing_run(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            raw = root / "raw.jsonl"
            raw.write_text("previous run")
            with mock.patch.dict(os.environ, {}, clear=True):
                self.assertNotEqual(runner.run(root, (173, 941)), 0)
            self.assertEqual(raw.read_text(), "previous run")

    def test_variant_isolation(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            config = {
                "target": "linux-x64",
                "pi": "1.10.0",
                "bun": "1.5.1-canary.1+bf1961009",
                "adapter": "v1",
                "artifact": SHA,
                "launcher": "/opt/pi-aot/bin/pi-aot",
                "compiler": "bun-sha256",
                "profileHash": "profile",
                "registrationHash": "registration",
                "variants": {
                    variant: {
                        "command": ["/bin/true" if variant == "node" else "/opt/pi-aot/bin/pi-aot"],
                        "env": {"PATH": os.defpath},
                        "binary": "/bin/true",
                    }
                    for variant in VARIANTS
                },
            }
            config_path = root / "config.json"
            config_path.write_text(json.dumps(config), encoding="utf-8")
            fixture_root = root / "fixture"
            runner.materialize(fixture_root)
            entries = json.loads((fixture_root / "registration.json").read_text())["entries"]
            round_root = root / "round-1"
            round_root.mkdir()
            with mock.patch.dict(os.environ, {"PI_AOT_BENCH_CONFIG": str(config_path)}):
                variants = runner.build_variants(round_root, fixture_root, 7, 1)
            self.assertEqual(set(variants), set(VARIANTS))
            exclusions = json.loads(
                (round_root / "variants" / "core-aot" / "runtime-exclusions.json").read_text(
                    encoding="utf-8"
                )
            )
            self.assertEqual(
                set(exclusions["entries"]),
                {str((round_root / "variants/core-aot" / entry["source"]).resolve(strict=True))
                 for entry in entries},
            )
            homes = {
                variants[variant]["env"]["HOME"]
                for variant in VARIANTS
            }
            self.assertEqual(len(homes), 3)
            agents = {spec["env"]["PI_CODING_AGENT_DIR"] for spec in variants.values()}
            self.assertEqual(len(agents), 3)
            for agent in agents:
                self.assertEqual((Path(agent) / "settings.json").read_text(),
                                 (fixture_root / "agent/settings.json").read_text())
            self.assertEqual(
                variants["core-aot"]["launcher"],
                variants["embedded-aot"]["launcher"],
            )
            self.assertEqual(
                variants["core-aot"]["compiler"],
                variants["embedded-aot"]["compiler"],
            )
            self.assertEqual(variants["embedded-aot"]["artifact"], SHA)

            broken = json.loads(json.dumps(config))
            broken["variants"]["core-aot"]["launcher"] = "/other/launcher"
            config_path.write_text(json.dumps(broken), encoding="utf-8")
            with mock.patch.dict(
                os.environ, {"PI_AOT_BENCH_CONFIG": str(config_path)}
            ), self.assertRaises(RuntimeError):
                runner.build_variants(root / "round-2", fixture_root, 7, 1)


if __name__ == "__main__":
    unittest.main()
