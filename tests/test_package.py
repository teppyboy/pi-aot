import hashlib
import importlib.util
import json
import shutil
import struct
import subprocess
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
_spec = importlib.util.spec_from_file_location(
    "pi_aot_package", ROOT / "release" / "package.py"
)
assert _spec is not None and _spec.loader is not None
_module = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_module)
pack = _module.pack

TARGETS = (
    "linux-x64",
    "linux-arm64",
    "darwin-x64",
    "darwin-arm64",
    "windows-x64",
    "windows-arm64",
)
RUNTIMES = {
    "linux-x64": ("linux", "x64"),
    "linux-arm64": ("linux", "arm64"),
    "darwin-x64": ("darwin", "x64"),
    "darwin-arm64": ("darwin", "arm64"),
    "windows-x64": ("win32", "x64"),
    "windows-arm64": ("win32", "arm64"),
}
VERSION = "0.1.1"


def _executable_bytes(target):
    os_name, arch = target.split("-")
    if os_name == "linux":
        machine = 62 if arch == "x64" else 183
        return b"\x7fELF\x02\x01\x01\x00" + b"\x00" * 10 + struct.pack("<H", machine)
    if os_name == "darwin":
        cpu = 0x01000007 if arch == "x64" else 0x0100000C
        return b"\xcf\xfa\xed\xfe" + struct.pack("<I", cpu)
    machine = 0x8664 if arch == "x64" else 0xAA64
    header = bytearray()
    header += b"MZ" + b"\x00" * 58
    header += struct.pack("<I", 64)
    header += b"PE\x00\x00" + struct.pack("<H", machine)
    return bytes(header)


def _exe_name(target):
    return "pi-aot.exe" if target.startswith("windows-") else "pi-aot"


class PackageContractTests(unittest.TestCase):
    def _stage(self, root: Path, target: str) -> None:
        binary = root / "bin" / _exe_name(target)
        binary.parent.mkdir(parents=True, exist_ok=True)
        binary.write_bytes(_executable_bytes(target))
        adapter = root / "adapter" / "main.js"
        adapter.parent.mkdir(parents=True, exist_ok=True)
        adapter.write_bytes(b"// synthetic bundled TS adapter\n")
        (root / "LICENSE").write_text("MIT License\n", encoding="utf-8")
        (root / "THIRD-PARTY-NOTICES.txt").write_text(
            "Third-party notices: Pi and Bun remain under their own licenses.\n",
            encoding="utf-8",
        )
        (root / "VERSION").write_text(VERSION + "\n", encoding="utf-8")

    def _assert_checksum(self, archive: Path) -> None:
        sidecar = archive.with_name(archive.name + ".sha256")
        self.assertTrue(sidecar.is_file(), f"missing checksum for {archive}")
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        self.assertEqual(sidecar.read_text(encoding="utf-8"), f"{digest}  {archive.name}\n")

    def _tgz_entries(self, archive: Path) -> dict:
        entries = {}
        with tarfile.open(archive, "r:gz") as tar:
            for member in tar.getmembers():
                self.assertTrue(member.isfile(), f"unexpected non-file tar member {member.name}")
                handle = tar.extractfile(member)
                assert handle is not None
                entries[member.name] = handle.read()
        return entries

    def _check_main_selection(self, main_js: bytes, workdir: Path) -> None:
        runtime = shutil.which("node") or shutil.which("bun")
        if runtime is None:
            self.fail("node or bun is required to execute the packed main wrapper")
        workdir.mkdir(parents=True)
        (workdir / "main.js").write_bytes(main_js)
        cases = {}
        for target, (platform, arch) in RUNTIMES.items():
            pkg = f"pi-aot-{target}"
            package_dir = workdir / "node_modules" / pkg
            package_dir.mkdir(parents=True)
            (package_dir / "package.json").write_text("{}\n", encoding="utf-8")
            (package_dir / _exe_name(target)).write_text(target, encoding="utf-8")
            cases[target] = [platform, arch, pkg, _exe_name(target)]
        script = """
const fs = require("node:fs");
const path = require("node:path");
const main = require("./main.js");
const cases = __CASES__;
for (const [target, [platform, arch, pkg, exe]] of Object.entries(cases)) {
  if (main.platformPackage(platform, arch) !== pkg) {
    throw new Error(`wrong package for ${platform}-${arch}`);
  }
  const expected = path.join(__dirname, "node_modules", pkg, exe);
  if (main.resolveExecutable(platform, arch) !== expected) {
    throw new Error(`default resolve did not select ${pkg}`);
  }
  const calls = [];
  const resolved = main.resolveExecutable(platform, arch, spec => {
    calls.push(spec);
    return path.join(__dirname, "node_modules", pkg, "package.json");
  });
  if (calls.length !== 1 || calls[0] !== `${pkg}/package.json` || resolved !== expected) {
    throw new Error(`selected platform packages: ${JSON.stringify(calls)} for ${target}`);
  }
  if (fs.readFileSync(resolved, "utf8") !== target) {
    throw new Error(`wrong executable contents for ${target}`);
  }
}
let rejected = false;
try {
  main.platformPackage("freebsd", "x64");
} catch {
  rejected = true;
}
if (!rejected) throw new Error("unsupported runtime accepted");
console.log("main-selection-ok");
""".replace("__CASES__", json.dumps(cases))
        (workdir / "check.js").write_text(script, encoding="utf-8")
        proc = subprocess.run(
            [runtime, str(workdir / "check.js")],
            cwd=str(workdir),
            capture_output=True,
            text=True,
            timeout=30,
        )
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        self.assertIn("main-selection-ok", proc.stdout)

    def test_contents(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._stage(root, "linux-x64")
            adapter = root / "adapter" / "main.js"
            adapter.unlink()
            with self.assertRaises(ValueError) as missing:
                pack("linux-x64", root)
            self.assertIn("adapter/main.js", str(missing.exception))
            self.assertFalse((root / "dist" / "pi-aot-linux-x64.zip").exists())

            self._stage(root, "linux-x64")
            with self.assertRaises(ValueError) as mismatch:
                pack("linux-arm64", root)
            self.assertIn("linux-arm64", str(mismatch.exception))
            with self.assertRaises(ValueError):
                pack("freebsd-x64", root)

            zip_path = pack("linux-x64", root)
            self.assertEqual(zip_path, root / "dist" / "pi-aot-linux-x64.zip")
            self.assertTrue(zip_path.is_file())
            self._assert_checksum(zip_path)

            binary_bytes = (root / "bin" / "pi-aot").read_bytes()
            adapter_bytes = (root / "adapter" / "main.js").read_bytes()
            license_bytes = (root / "LICENSE").read_bytes()
            notices_bytes = (root / "THIRD-PARTY-NOTICES.txt").read_bytes()
            with zipfile.ZipFile(zip_path) as archive:
                self.assertEqual(
                    set(archive.namelist()),
                    {"pi-aot", "adapter/main.js", "LICENSE", "THIRD-PARTY-NOTICES.txt"},
                )
                self.assertEqual(archive.read("pi-aot"), binary_bytes)
                self.assertEqual(archive.read("adapter/main.js"), adapter_bytes)
                self.assertEqual(archive.read("LICENSE"), license_bytes)
                self.assertEqual(
                    archive.read("THIRD-PARTY-NOTICES.txt"), notices_bytes
                )
                mode = (archive.getinfo("pi-aot").external_attr >> 16) & 0o111
                self.assertNotEqual(mode, 0, "standalone executable is not marked executable")

            main_tgz = root / "dist" / "npm" / f"pi-aot-{VERSION}.tgz"
            self.assertTrue(main_tgz.is_file(), "missing npm main archive")
            self._assert_checksum(main_tgz)
            main_entries = self._tgz_entries(main_tgz)
            self.assertEqual(
                set(main_entries),
                {
                    "package/package.json",
                    "package/main.js",
                    "package/LICENSE",
                    "package/THIRD-PARTY-NOTICES.txt",
                },
            )
            manifest = json.loads(main_entries["package/package.json"])
            self.assertEqual(manifest["name"], "pi-aot")
            self.assertEqual(manifest["version"], VERSION)
            self.assertEqual(manifest["main"], "main.js")
            self.assertEqual(manifest["bin"], {"pi-aot": "main.js"})
            self.assertNotIn("scripts", manifest)
            self.assertEqual(
                manifest["optionalDependencies"],
                {f"pi-aot-{target}": VERSION for target in TARGETS},
            )
            self.assertEqual(main_entries["package/main.js"], (ROOT / "npm" / "main.js").read_bytes())
            self._check_main_selection(main_entries["package/main.js"], root / "js-check")

            platform_tgz = (
                root / "dist" / "npm" / f"pi-aot-linux-x64-{VERSION}.tgz"
            )
            self.assertTrue(platform_tgz.is_file(), "missing platform npm archive")
            self._assert_checksum(platform_tgz)
            platform_entries = self._tgz_entries(platform_tgz)
            self.assertEqual(
                set(platform_entries),
                {
                    "package/package.json",
                    "package/pi-aot",
                    "package/adapter/main.js",
                    "package/LICENSE",
                    "package/THIRD-PARTY-NOTICES.txt",
                },
            )
            platform_manifest = json.loads(platform_entries["package/package.json"])
            self.assertEqual(platform_manifest["name"], "pi-aot-linux-x64")
            self.assertEqual(platform_manifest["version"], VERSION)
            self.assertEqual(platform_manifest["os"], ["linux"])
            self.assertEqual(platform_manifest["cpu"], ["x64"])
            self.assertNotIn("scripts", platform_manifest)
            self.assertNotIn("bin", platform_manifest)
            self.assertEqual(platform_entries["package/pi-aot"], binary_bytes)
            self.assertEqual(platform_entries["package/adapter/main.js"], adapter_bytes)
            self.assertEqual(platform_entries["package/LICENSE"], license_bytes)
            self.assertEqual(
                platform_entries["package/THIRD-PARTY-NOTICES.txt"], notices_bytes
            )

    def test_all_targets(self):
        with tempfile.TemporaryDirectory() as tmp:
            for target in TARGETS:
                root = Path(tmp) / target
                self._stage(root, target)
                zip_path = pack(target, root)
                self.assertEqual(zip_path, root / "dist" / f"pi-aot-{target}.zip")
                self.assertTrue(zip_path.is_file())
                self._assert_checksum(zip_path)
                with zipfile.ZipFile(zip_path) as archive:
                    names = set(archive.namelist())
                    self.assertIn(_exe_name(target), names)
                    self.assertIn("adapter/main.js", names)
                platform_tgz = (
                    root / "dist" / "npm" / f"pi-aot-{target}-{VERSION}.tgz"
                )
                self.assertTrue(platform_tgz.is_file())
                self._assert_checksum(platform_tgz)
                entries = self._tgz_entries(platform_tgz)
                manifest = json.loads(entries["package/package.json"])
                platform, arch = RUNTIMES[target]
                self.assertEqual(manifest["name"], f"pi-aot-{target}")
                self.assertEqual(manifest["os"], [platform])
                self.assertEqual(manifest["cpu"], [arch])
                self.assertIn(f"package/{_exe_name(target)}", entries)


if __name__ == "__main__":
    unittest.main()
