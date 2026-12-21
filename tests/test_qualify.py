import copy
import json
import unittest
from pathlib import Path

from release.qualify import qualify
from tests.test_gate import native_schema

SHA = "a" * 64


def make_record():
    record = {
        "schema": 1,
        "target": "linux-x64",
        "synthetic": False,
        "host": {"os": "linux", "arch": "x64"},
        "pi": {"layout": "managed", "version": "1.10.0"},
        "compiler": {"digest": SHA},
        "artifact": {
            "target": "linux-x64",
            "file": "pi-aot-linux-x64.zip",
            "sha256": SHA,
        },
        "acceptance": {
            "passed": True,
            "suite": "acceptance-v1",
            "artifactSha256": SHA,
        },
        "workers": {
            "imageResize": {"passed": True},
            "codemode": {"passed": True},
        },
        "fallback": {"launch": {"passed": True}},
        "gate": {
            "rounds": [
                {
                    "round": 1,
                    "passed": True,
                    "medians": {
                        "node": 100.0,
                        "core-aot": 80.0,
                        "embedded-aot": 50.0,
                    },
                },
                {
                    "round": 2,
                    "passed": True,
                    "medians": {
                        "node": 95.0,
                        "core-aot": 75.0,
                        "embedded-aot": 45.0,
                    },
                },
            ]
        },
    }

    record["gate"]["rows"] = [
        {"runId": f"run-{rnd['round']}", "seed": rnd["round"], "round": rnd["round"],
             "block": block, "warmup": block == 0, "variant": variant, "phase": "warm",
             "target": record["target"], "pi": "1.10.0", "bun": "fixture", "adapter": "1",
             "artifact": SHA if variant != "node" else variant,
             "fixtureHash": "fixture", "profileHash": "profile", "registrationHash": "registration",
             "launcher": "pi" if variant == "node" else "pi-aot", "rpcMs": median,
             "cpuMs": None, "peakRssBytes": None, "mainPssBytes": None, "treePssBytes": None,
             "binaryBytes": None, "phaseMs": median, "error": None}
        for rnd in record["gate"]["rounds"]
        for variant, median in rnd["medians"].items()
        for block in range(11)
    ]
    for row in record["gate"]["rows"]:
        native_schema(row, SHA)
    return record


class QualifyContractTests(unittest.TestCase):
    def test_missing(self):
        record = make_record()
        self.assertTrue(qualify(record))

        with self.subTest(case="missing real worker result"):
            missing = copy.deepcopy(record)
            del missing["workers"]
            self.assertFalse(qualify(missing))

            failed = copy.deepcopy(record)
            failed["workers"]["codemode"]["passed"] = False
            self.assertFalse(qualify(failed))

        with self.subTest(case="missing fallback launch"):
            missing = copy.deepcopy(record)
            del missing["fallback"]
            self.assertFalse(qualify(missing))

            failed = copy.deepcopy(record)
            failed["fallback"]["launch"]["passed"] = False
            self.assertFalse(qualify(failed))

        with self.subTest(case="mismatched SHA"):
            mismatch = copy.deepcopy(record)
            mismatch["acceptance"]["artifactSha256"] = "b" * 64
            self.assertFalse(qualify(mismatch))

            malformed = copy.deepcopy(record)
            malformed["compiler"]["digest"] = "not-a-sha"
            self.assertFalse(qualify(malformed))

        with self.subTest(case="one losing round"):
            losing = copy.deepcopy(record)
            losing["gate"]["rounds"][1]["medians"]["embedded-aot"] = 75.0
            self.assertFalse(qualify(losing))

            failed = copy.deepcopy(record)
            failed["gate"]["rounds"][0]["passed"] = False
            self.assertFalse(qualify(failed))

    def test_requirements(self):
        record = make_record()
        cases = [
            ("missing host", lambda r: r.pop("host")),
            ("wrong host arch", lambda r: r["host"].update(arch="arm64")),
            ("missing pi version", lambda r: r.pop("pi")),
            ("unsupported pi layout", lambda r: r["pi"].update(layout="standalone")),
            ("wrong pi version", lambda r: r["pi"].update(version="1.9.0")),
            ("different compiler", lambda r: r["compiler"].update(digest="b" * 64)),
            ("missing compiler digest", lambda r: r.pop("compiler")),
            ("missing artifact sha", lambda r: r["artifact"].pop("sha256")),
            ("wrong artifact target", lambda r: r["artifact"].update(target="darwin-x64")),
            ("missing artifact file", lambda r: r["artifact"].pop("file")),
            ("wrong artifact file", lambda r: r["artifact"].update(file="other.zip")),
            ("missing acceptance suite", lambda r: r["acceptance"].pop("suite")),
            ("failed acceptance", lambda r: r["acceptance"].update(passed=False)),
            ("synthetic record", lambda r: r.update(synthetic=True)),
            ("missing synthetic flag", lambda r: r.pop("synthetic")),
            ("missing target", lambda r: r.pop("target")),
            ("unknown target", lambda r: r.update(target="freebsd-x64")),
            ("missing gate", lambda r: r.pop("gate")),
            ("summary alone", lambda r: r["gate"].pop("rows")),
            ("missing sample", lambda r: r["gate"]["rows"].pop()),
            ("different artifact", lambda r: r["gate"]["rows"][-1].update(artifact="other")),
            ("unmatched median", lambda r: r["gate"]["rounds"][0]["medians"].update(node=120)),
            ("boolean schema", lambda r: r.update(schema=True)),
            ("malformed target", lambda r: r.update(target=[])),
            ("one gate round", lambda r: r["gate"].update(rounds=r["gate"]["rounds"][:1])),
            ("duplicate gate round", lambda r: r["gate"]["rounds"][1].update(round=1)),
            ("non-dict record", lambda r: None),
        ]
        for name, mutate in cases:
            with self.subTest(case=name):
                candidate = copy.deepcopy(record)
                if name == "non-dict record":
                    candidate = []
                else:
                    mutate(candidate)
                self.assertFalse(qualify(candidate))

    def test_targets_registry(self):
        path = Path(__file__).resolve().parents[1] / "release" / "targets.json"
        data = json.loads(path.read_text(encoding="utf-8"))
        self.assertEqual(data["schema"], 1)
        self.assertEqual(
            set(data["targets"]),
            {
                "linux-x64",
                "linux-arm64",
                "darwin-x64",
                "darwin-arm64",
                "windows-x64",
                "windows-arm64",
            },
        )
        for target, entry in data["targets"].items():
            if target != "linux-x64":
                self.assertIs(entry["qualified"], False)
                self.assertIs(entry["experimental"], True)
                self.assertRegex(entry["sha256"], r"^[0-9a-f]{64}$")
                continue
            self.assertIs(entry["qualified"], True)
            self.assertEqual(entry["revision"], "accc1d71d9d583dfa3745ac7908cb532435bef42")
            self.assertEqual(entry["sha256"], "bb483d6008ad7cd5a4048a5bce375e17400aad582a4c304d48e548e8fca89865")
            self.assertEqual(entry["recordSha256"], "a7096e2a979293d1d609a2bceea634626d25eefa8373d38894a19aaddb3a8c46")


if __name__ == "__main__":
    unittest.main()
