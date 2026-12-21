import copy
import hashlib
import json
import random
import statistics
import unittest

from benchmark.fixture import FIXTURES
from benchmark.gate import FIXTURE_HASH, PROFILE_HASH, evaluate, evaluate_contract

REGISTRATION = json.loads((FIXTURES / "registration.json").read_bytes())


def native_schema(row, compiler):
    variant = row["variant"]
    entries = ["/fixture/" + entry["source"] for entry in REGISTRATION["entries"]] if variant == "embedded-aot" else []
    observed = {key: REGISTRATION[key].copy() for key in ("tools", "commands")}
    row.update(fixtureHash=FIXTURE_HASH, profileHash=PROFILE_HASH)
    row["runId"] = f"native-{row['round']:032x}"
    row["registrationHash"] = hashlib.sha256(json.dumps(observed, sort_keys=True).encode()).hexdigest()
    row["native"] = {
        **observed, "compilerSha256": compiler, "launcherSha256": hashlib.sha256(b"test launcher").hexdigest(),
        "nodeSha256": "2" * 64, "embedded": entries, "dispatched": entries.copy(),
        "executableSha256": {"node": "2", "core-aot": "3", "embedded-aot": "4"}[variant] * 64,
    }


def make_rows():
    rows = []
    bases = {"node": 100.0, "core-aot": 80.0, "embedded-aot": 50.0}
    for round_no in (1, 2):
        for variant in ("node", "core-aot", "embedded-aot"):
            rows.append(
                {
                    "runId": f"run-{round_no}",
                    "seed": round_no * 10,
                    "round": round_no,
                    "block": 0,
                    "warmup": True,
                    "variant": variant,
                    "phase": "warm",
                    "target": "linux-x64",
                    "pi": "1.10.0",
                    "bun": "1.5.1-canary.1+bf1961009",
                    "adapter": "v1",
                    "artifact": f"{variant}-artifact",
                    "fixtureHash": "fixture-1",
                    "profileHash": "profile-1",
                    "registrationHash": "registration-1",
                    "launcher": (
                        "/usr/bin/pi"
                        if variant == "node"
                        else "/opt/pi-aot/bin/pi-aot"
                    ),
                    "rpcMs": bases[variant] + 999.0,
                    "cpuMs": 10.0,
                    "peakRssBytes": 1000,
                    "mainPssBytes": 500,
                    "treePssBytes": 700,
                    "binaryBytes": 2000,
                    "phaseMs": 1.0,
                    "error": None,
                }
            )
        for block in range(1, 11):
            for variant in ("node", "core-aot", "embedded-aot"):
                rows.append(
                    {
                        "runId": f"run-{round_no}",
                        "seed": round_no * 10,
                        "round": round_no,
                        "block": block,
                        "warmup": False,
                        "variant": variant,
                        "phase": "warm",
                        "target": "linux-x64",
                        "pi": "1.10.0",
                        "bun": "1.5.1-canary.1+bf1961009",
                        "adapter": "v1",
                        "artifact": f"{variant}-artifact",
                        "fixtureHash": "fixture-1",
                        "profileHash": "profile-1",
                        "registrationHash": "registration-1",
                        "launcher": (
                            "/usr/bin/pi"
                            if variant == "node"
                            else "/opt/pi-aot/bin/pi-aot"
                        ),
                        "rpcMs": bases[variant] + block,
                        "cpuMs": 10.0,
                        "peakRssBytes": 1000,
                        "mainPssBytes": 500,
                        "treePssBytes": 700,
                        "binaryBytes": 2000,
                        "phaseMs": 1.0,
                        "error": None,
                    }
                )
    for row in rows:
        if row["variant"] != "node":
            row["artifact"] = "a" * 64
        native_schema(row, "d" * 64)
    random.Random(7).shuffle(rows)
    return rows


class GateContractTests(unittest.TestCase):
    def test_renamed_contract(self):
        rows = make_rows()
        for row in rows:
            del row["native"]
        self.assertFalse(evaluate(rows))
        for row in rows:
            row["runId"] = f"contract-{row['round']}"
        self.assertTrue(evaluate_contract(rows))

    def test_unrelated_fixture_and_core_archive(self):
        for key in ("fixtureHash", "profileHash", "artifact"):
            rows = make_rows()
            for row in rows:
                if key != "artifact" or row["variant"] == "core-aot":
                    row[key] = "unrelated"
            self.assertFalse(evaluate(rows), key)

    def test_native_observations(self):
        for key, value in (("tools", ["other"]), ("commands", []), ("embedded", []),
                           ("dispatched", []), ("compilerSha256", "e" * 64),
                           ("launcherSha256", None), ("executableSha256", "2" * 64)):
            with self.subTest(key=key):
                rows = make_rows()
                row = next(r for r in rows if r["variant"] == "embedded-aot")
                row["native"][key] = value
                self.assertFalse(evaluate(rows))

    def test_unobserved(self):
        rows = make_rows()
        for row in rows:
            row["registrationHash"] = "unobserved"
        self.assertFalse(evaluate(rows))

    def test_invalid_rounds(self):
        rows = make_rows()
        for row in rows:
            row["runId"] = "same-run"
        self.assertFalse(evaluate(rows))
        rows = make_rows()
        rows[0]["phase"] = []
        self.assertFalse(evaluate(rows))

    def test_ties_fail(self):
        rows = make_rows()
        self.assertTrue(evaluate(rows))

        with self.subTest(case="equal core median in round two"):
            tied = copy.deepcopy(rows)
            embedded_median = statistics.median(
                r["rpcMs"]
                for r in tied
                if r["phase"] == "warm"
                and r["round"] == 2
                and r["variant"] == "embedded-aot"
                and not r["warmup"]
            )
            for row in tied:
                if (
                    row["phase"] == "warm"
                    and row["round"] == 2
                    and row["variant"] == "core-aot"
                    and not row["warmup"]
                ):
                    row["rpcMs"] = embedded_median
            self.assertFalse(evaluate(tied))

        with self.subTest(case="missing sample"):
            missing = copy.deepcopy(rows)
            victim = next(
                r
                for r in missing
                if r["phase"] == "warm"
                and r["round"] == 2
                and r["variant"] == "embedded-aot"
                and not r["warmup"]
            )
            missing.remove(victim)
            self.assertFalse(evaluate(missing))

        with self.subTest(case="altered tools"):
            altered = copy.deepcopy(rows)
            altered[0]["registrationHash"] = "registration-2"
            self.assertFalse(evaluate(altered))


if __name__ == "__main__":
    unittest.main()
