import hashlib
import json
import os
import platform
import stat
import subprocess
import tempfile
import unittest
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
INSTALLER = ROOT / "install" / "install.sh"

FILES = (
    "pi-aot",
    "adapter/main.js",
    "LICENSE",
    "THIRD-PARTY-NOTICES.txt",
)


def host_target():
    systems = {"Linux": "linux", "Darwin": "darwin"}
    arches = {
        "x86_64": "x64",
        "amd64": "x64",
        "arm64": "arm64",
        "aarch64": "arm64",
    }
    system = systems.get(platform.system())
    arch = arches.get(platform.machine().lower())
    if system is None or arch is None:
        raise unittest.SkipTest("no unix target for this host")
    return f"{system}-{arch}"


def build_assets(root, target, marker=b"v1", extra=()):
    assets = root / "assets"
    assets.mkdir(parents=True)
    name = f"pi-aot-{target}.zip"
    archive = assets / name
    contents = {
        "pi-aot": marker,
        "adapter/main.js": marker,
        "LICENSE": b"MIT\n",
        "THIRD-PARTY-NOTICES.txt": b"notices\n",
    }
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as zf:
        for entry, data in contents.items():
            info = zipfile.ZipInfo(entry)
            mode = 0o755 if entry == "pi-aot" else 0o644
            info.external_attr = (stat.S_IFREG | mode) << 16
            zf.writestr(info, data)
        for entry, data in extra:
            info = zipfile.ZipInfo(entry)
            info.external_attr = (stat.S_IFREG | 0o644) << 16
            zf.writestr(info, data)
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    (assets / (name + ".sha256")).write_text(f"{digest}  {name}\n")
    return assets


def snapshot(root):
    if not root.exists():
        return {}
    entries = {}
    for path in sorted(root.rglob("*")):
        rel = path.relative_to(root).as_posix()
        if path.is_dir():
            entries[rel] = ("dir",)
        else:
            entries[rel] = (stat.S_IMODE(path.stat().st_mode), path.read_bytes())
    return entries


class UnixInstallerTests(unittest.TestCase):
    def setUp(self):
        self.target = host_target()
        self.tmp = tempfile.TemporaryDirectory(prefix="pi-aot-unix-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.home = self.root / "home"
        self.home.mkdir()
        for profile in (".profile", ".bashrc", ".zprofile"):
            (self.home / profile).write_text(f"# {profile}\nexport KEEP=1\n")

    def env(self):
        env = os.environ.copy()
        env["HOME"] = str(self.home)
        return env

    def run_installer(self, prefix, assets, qualified=True, *, record=None, args=()):
        installer = self.root / "install/install.sh"
        installer.parent.mkdir(exist_ok=True)
        installer.write_bytes(INSTALLER.read_bytes())
        registry = self.root / "release/targets.json"
        registry.parent.mkdir(exist_ok=True)
        digest = (assets / f"pi-aot-{self.target}.zip.sha256").read_text().split()[0]
        registry.write_text(json.dumps({"schema": 1, "targets": {
            self.target: record if record is not None else {"qualified": qualified, "sha256": digest}
        }}))
        return subprocess.run(
            [
                "sh",
                str(installer),
                "--prefix",
                str(prefix),
                "--assets",
                str(assets),
                *args,
            ],
            env=self.env(),
            capture_output=True,
            text=True,
            timeout=30,
        )

    def test_pending(self):
        assets = build_assets(self.root, self.target)
        prefix = self.root / "prefix"
        self.assertNotEqual(self.run_installer(prefix, assets, False).returncode, 0)
        self.assertFalse(prefix.exists())

    def test_experimental(self):
        assets = build_assets(self.root, self.target)
        prefix = self.root / "prefix"
        archive = assets / f"pi-aot-{self.target}.zip"
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        record = {"qualified": False, "experimental": True}
        flags = ("--experimental", "--sha256", digest)
        for entry, args in (
            (record, ()), (record, flags[:1]), (record, flags[1:]),
            (record, (*flags[:2], "bad")), (record, (*flags[:2], "0" * 64)),
            ({"qualified": False}, flags), ({"qualified": True}, flags),
            ({**record, "sha256": "0" * 64}, flags),
            ({"qualified": True, "sha256": "0" * 64}, flags),
        ):
            with self.subTest(entry=entry, args=args):
                result = self.run_installer(prefix, assets, record=entry, args=args)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(prefix.exists())
        pinned = {**record, "sha256": digest}
        result = self.run_installer(prefix, assets, record=pinned, args=flags[:1])
        self.assertEqual(result.returncode, 0, result.stderr)
        result = self.run_installer(prefix, assets, record=record, args=flags)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((prefix / "bin/pi-aot").read_bytes(), b"v1")
        Path(str(archive) + ".sha256").write_text(f"{digest}  wrong.zip\n")
        result = self.run_installer(prefix, assets, record=record, args=flags)
        self.assertNotEqual(result.returncode, 0)

    def test_foreign(self):
        assets = build_assets(self.root, self.target)
        prefix = self.root / "prefix"
        (prefix / "bin").mkdir(parents=True)
        (prefix / "bin/LICENSE").write_text("foreign")
        before = snapshot(prefix)
        self.assertNotEqual(self.run_installer(prefix, assets).returncode, 0)
        self.assertEqual(snapshot(prefix), before)

    def test_tamper(self):
        assets = build_assets(self.root, self.target)
        prefix = self.root / "prefix with space"
        first = self.run_installer(prefix, assets)
        self.assertEqual(first.returncode, 0, first.stderr)
        (prefix / "bin" / "foreign.txt").write_text("keep\n")
        before_prefix = snapshot(prefix)
        before_home = snapshot(self.home)

        archive = assets / f"pi-aot-{self.target}.zip"
        data = bytearray(archive.read_bytes())
        data[len(data) // 2] ^= 0xFF
        archive.write_bytes(bytes(data))

        failed = self.run_installer(prefix, assets)
        self.assertNotEqual(failed.returncode, 0)
        self.assertEqual(snapshot(prefix), before_prefix)
        self.assertEqual(snapshot(self.home), before_home)
        self.assertEqual(
            (prefix / "bin" / "pi-aot").read_bytes(), b"v1"
        )

    def test_symlink_boundary(self):
        assets = build_assets(self.root, self.target)
        parent = self.root / "real"
        parent.mkdir()
        alias = self.root / "alias"
        alias.symlink_to(parent, target_is_directory=True)
        result = self.run_installer(alias / "prefix", assets)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((parent / "prefix/bin/pi-aot").read_bytes(), b"v1")
        self.assertNotEqual(self.run_installer(alias, assets).returncode, 0)
        (parent / "bin").symlink_to(parent / "prefix/bin", target_is_directory=True)
        self.assertNotEqual(self.run_installer(parent, assets).returncode, 0)

    def test_install(self):
        assets = build_assets(self.root, self.target)
        prefix = self.root / "prefix with space"
        result = self.run_installer(prefix, assets)
        self.assertEqual(result.returncode, 0, result.stderr)
        bin_dir = prefix / "bin"
        for name in FILES:
            self.assertTrue((bin_dir / name).is_file(), name)
        self.assertEqual((bin_dir / "pi-aot").read_bytes(), b"v1")
        self.assertEqual((bin_dir / "adapter" / "main.js").read_bytes(), b"v1")
        self.assertTrue(os.access(bin_dir / "pi-aot", os.X_OK))

        (bin_dir / "foreign.txt").write_text("keep\n")
        before_home = snapshot(self.home)
        updated = build_assets(self.root / "updated", self.target, marker=b"v2")
        second = self.run_installer(prefix, updated)
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertEqual((bin_dir / "pi-aot").read_bytes(), b"v2")
        self.assertEqual((bin_dir / "foreign.txt").read_text(), "keep\n")
        self.assertEqual(snapshot(self.home), before_home)

    def test_unsafe(self):
        assets = build_assets(
            self.root,
            self.target,
            extra=[("../escape.txt", b"bad\n")],
        )
        prefix = self.root / "prefix with space"
        result = self.run_installer(prefix, assets)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.root / "escape.txt").exists())
        self.assertFalse(prefix.exists())


if __name__ == "__main__":
    unittest.main()
