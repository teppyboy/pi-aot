import copy
import tempfile
import unittest
from pathlib import Path

from benchmark.report import render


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
    return rows


class ChartsContractTests(unittest.TestCase):
    def test_incomplete_native_evidence_is_visible_on_failure(self):
        row = make_rows()[0]
        row.update(runId="native-" + "a" * 32, native={"tools": ["observed-tool"]})
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "report.html"
            render([row], out)
            page = out.read_text()
        self.assertIn("observed-tool", page)
        self.assertIn("<strong>FAIL</strong>", page)

    def test_short_rounds(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "report.html"
            render([row for row in make_rows() if row["block"] <= 5], out)
            page = out.read_text()
            self.assertTrue("Failed round 1:" in page and "Failed round 2:" in page)
            self.assertFalse("<tbody><td>" in page)

    def test_escape(self):
        rows = copy.deepcopy(make_rows())
        for row in rows:
            row["fixtureHash"] = '<script>alert("fixture")</script>'
        victim = next(
            row
            for row in rows
            if row["round"] == 2
            and row["variant"] == "embedded-aot"
            and not row["warmup"]
            and row["block"] == 3
        )
        victim["rpcMs"] = None
        victim["error"] = "timeout <img src=x onerror=alert(1)>"

        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "charts.html"
            render(rows, out)
            page = out.read_text(encoding="utf-8")

        self.assertNotIn("<script>", page)
        self.assertNotIn("<img src=x", page)
        self.assertIn("&lt;script&gt;", page)
        self.assertIn("&lt;img src=x", page)
        self.assertIn('href="#raw', page)
        self.assertIn("Raw rows", page)
        self.assertIn("Failed round 2", page)
        self.assertIn("Warmups", page)
        self.assertIn("Outliers", page)
        self.assertIn("PSS", page)
        self.assertNotIn("://", page)


if __name__ == "__main__":
    unittest.main()
