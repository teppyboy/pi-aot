import importlib
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github" / "workflows" / "check.yml"


def ci_module():
    return importlib.import_module("ci.check")


class CiContractTests(unittest.TestCase):
    def test_broken(self):
        text = WORKFLOW.read_text(encoding="utf-8")
        start = text.index("  check:")
        steps = text.index("    steps:\n", start) + len("    steps:\n")
        injected = (
            "      - name: Injected failing command\n"
            '        run: python3 -c "raise SystemExit(7)"\n'
        )
        broken = text[:steps] + injected + text[steps:]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            workflow = root / ".github" / "workflows" / "check.yml"
            workflow.parent.mkdir(parents=True)
            workflow.write_text(broken, encoding="utf-8")
            self.assertEqual(ci_module().check(root), 7)
        lowered = text.lower()
        self.assertNotIn("publish", lowered)
        self.assertNotIn("secrets.", lowered)

    def test_local_check_preserves_toolchain(self):
        from unittest.mock import patch
        check = ci_module()
        with patch.object(check.subprocess, "run") as run:
            run.return_value.returncode = 0
            self.assertEqual(check.check(ROOT), 0)
            self.assertNotIn("rustup", [call.args[0][0] for call in run.call_args_list])

    def test_runner_compatibility(self):
        text = WORKFLOW.read_text(encoding="utf-8")
        # Python 3.11.9 has no Ubuntu 26.04 build; macOS 14 retired.
        self.assertIn("runs-on: ubuntu-24.04\n", text)
        self.assertRegex(text, r"target: linux-x64\s+runner: ubuntu-24\.04\n")
        self.assertRegex(text, r"target: darwin-arm64\s+runner: macos-15\n")

    def test_contract(self):
        check = ci_module()
        text = WORKFLOW.read_text(encoding="utf-8")
        self.assertEqual(check.validate_workflow(text), [])
        self.assertTrue(
            any(
                "publish" in finding
                for finding in check.validate_workflow(text + "\n# publish\n")
            )
        )
        self.assertTrue(
            any(
                "permission" in finding
                for finding in check.validate_workflow(
                    text.replace("contents: read", "contents: write")
                )
            )
        )
        self.assertTrue(
            any(
                "secret" in finding
                for finding in check.validate_workflow(text + "\n# ${{ secrets.TOKEN }}\n")
            )
        )


if __name__ == "__main__":
    unittest.main()
