import json
import os
import re
import subprocess
import unittest
from pathlib import Path, PurePosixPath

ROOT = Path(__file__).resolve().parents[1]
CORPUS = ROOT / "contracts" / "v1.json"
ANSI = re.compile(r"\x1b\[[0-9;]*m")

TMP = PurePosixPath("/", "tmp")

EXPECTED_CORPUS = {
    "request": {
        "schema": 1,
        "op": "inspect",
        "profileId": "demo",
        "agentDir": str(TMP / "Pi α"),
        "packageRoot": str(TMP / "pkg"),
        "stageDir": str(TMP / "stage"),
        "bundleDir": str(TMP / "bundles"),
        "bunPath": str(TMP / "bun"),
        "entries": [
            {
                "id": "x",
                "origin": "global",
                "source": str(TMP / "Pi α" / "x.ts"),
                "enabled": True,
                "dependencies": [str(TMP / "lib.js")],
                "assets": [],
                "bundle": None,
                "chunks": [],
            }
        ],
        "bundleKeys": {"x": "key"},
        "excluded": [],
        "force": False,
    },
    "reply": {
        "schema": 1,
        "entries": [],
        "watchPaths": [],
        "cli": None,
        "workers": [],
        "assets": [],
        "failures": [],
    },
}


def run(args, timeout):
    env = dict(os.environ, NO_COLOR="1")
    env.pop("FORCE_COLOR", None)
    return subprocess.run(
        args,
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=timeout,
        env=env,
    )


class FoundationContractTests(unittest.TestCase):
    def assert_bun_reject_v2(self):
        proc = run(["bun", "test", "adapter/model.test.ts", "-t", "reject_v2"], 120)
        out = ANSI.sub("", proc.stdout + proc.stderr)
        self.assertEqual(proc.returncode, 0, msg=f"bun test failed:\n{out}")
        pass_match = re.search(r"^\s*(\d+)\s+pass\b", out, re.M)
        fail_match = re.search(r"^\s*(\d+)\s+fail\b", out, re.M)
        ran_match = re.search(r"Ran\s+(\d+)\s+tests?\b", out)
        if pass_match is None or ran_match is None:
            self.fail(f"missing bun test counts:\n{out}")
        passed = int(pass_match.group(1))
        failed = int(fail_match.group(1)) if fail_match else 0
        self.assertGreater(passed, 0, msg=f"zero bun tests passed:\n{out}")
        self.assertGreater(int(ran_match.group(1)), 0, msg=f"zero bun tests ran:\n{out}")
        self.assertEqual(failed, 0, msg=f"bun tests failed:\n{out}")
        self.assertIn("reject_v2", out)

    def assert_cargo_reject_v2(self):
        proc = run(["cargo", "test", "--locked", "reject_v2"], 300)
        out = ANSI.sub("", proc.stdout + proc.stderr)
        self.assertEqual(proc.returncode, 0, msg=f"cargo test failed:\n{out}")
        results = re.findall(
            r"test result: (ok|FAILED)\.\s+(\d+) passed;\s+(\d+) failed;", out
        )
        if not results:
            self.fail(f"missing cargo test result counts:\n{out}")
        passed = sum(int(passed) for _, passed, _ in results)
        failed = sum(int(failed) for _, _, failed in results)
        self.assertGreater(passed, 0, msg=f"zero cargo tests passed:\n{out}")
        self.assertEqual(failed, 0, msg=f"cargo tests failed:\n{out}")
        self.assertTrue(all(status == "ok" for status, _, _ in results), msg=out)

    def test_reject_v2(self):
        corpus = json.loads(CORPUS.read_text(encoding="utf-8"))
        self.assertEqual(corpus, EXPECTED_CORPUS)

        request = corpus["request"]
        self.assertTrue(all(isinstance(entry_id, str) for entry_id in request["excluded"]))
        self.assertTrue(
            all(
                isinstance(key, str) and isinstance(value, str)
                for key, value in request["bundleKeys"].items()
            )
        )
        for entry in request["entries"]:
            self.assertIsInstance(entry["origin"], str)
            self.assertTrue(PurePosixPath(entry["source"]).is_absolute())
            self.assertTrue(
                all(PurePosixPath(path).is_absolute() for path in entry["dependencies"])
            )
        self.assertTrue(PurePosixPath(request["agentDir"]).is_absolute())
        self.assertIn(" ", request["agentDir"])
        self.assertFalse(request["agentDir"].isascii())

        with self.subTest(language="typescript"):
            self.assert_bun_reject_v2()
        with self.subTest(language="rust"):
            self.assert_cargo_reject_v2()


if __name__ == "__main__":
    unittest.main()
