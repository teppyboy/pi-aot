import importlib.util
import shutil
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
_spec = importlib.util.spec_from_file_location(
    "pi_aot_license", ROOT / "release" / "license.py"
)
assert _spec is not None and _spec.loader is not None
_module = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_module)
check_licenses = _module.check_licenses


class LicenseContractTests(unittest.TestCase):
    def test_unknown(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            shutil.copy2(ROOT / "LICENSE", root / "LICENSE")
            (root / "docs").mkdir()
            shutil.copy2(ROOT / "docs" / "licensing.md", root / "docs" / "licensing.md")
            self.assertEqual(check_licenses(root), [])
            unknown = root / "tests" / "fixtures" / "unknown.js"
            unknown.parent.mkdir(parents=True)
            unknown.write_text("export default 1;\n")
            findings = check_licenses(root)
            self.assertTrue(
                any("tests/fixtures/unknown.js" in finding for finding in findings),
                findings,
            )

    def test_stale_report(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in ("LICENSE", "Cargo.toml", "Cargo.lock"):
                shutil.copy2(ROOT / name, root)
            (root / "docs").mkdir()
            docs = (ROOT / "docs/licensing.md").read_text()
            (root / "docs/licensing.md").write_text(docs.replace("| fs2 | 0.4.3 |", "| fs2 | 0.0.0 |"))
            self.assertTrue(any("fs2" in item for item in check_licenses(root)))

    def test_repository(self):
        self.assertEqual(check_licenses(ROOT), [])


if __name__ == "__main__":
    unittest.main()
