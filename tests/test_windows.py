import ctypes
import hashlib
import json
import os
import platform
import shutil
import struct
import subprocess
import tempfile
import unittest
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "install" / "install.ps1"
REQUIRED = (
    "pi-aot.exe",
    "adapter/main.js",
    "LICENSE",
    "THIRD-PARTY-NOTICES.txt",
)
MACHINES = {"windows-x64": 0x8664, "windows-arm64": 0xAA64}


def _powershell():
    if os.name != "nt":
        return None
    return shutil.which("powershell") or shutil.which("pwsh")


POWERSHELL = _powershell()
WINDOWS_HOST = os.name == "nt" and POWERSHELL is not None
SKIP_WINDOWS = "requires native Windows PowerShell host (not simulated on this host)"


def _host_target():
    machine = platform.machine().lower()
    if machine in ("x86_64", "amd64", "x64"):
        return "windows-x64"
    if machine in ("arm64", "aarch64"):
        return "windows-arm64"
    raise RuntimeError(f"unsupported Windows host architecture: {machine}")


def _pe_executable(machine, tag=b"v1"):
    data = bytearray(0x80)
    data[0:2] = b"MZ"
    struct.pack_into("<I", data, 0x3C, 0x40)
    data[0x40:0x44] = b"PE\0\0"
    struct.pack_into("<H", data, 0x44, machine)
    return bytes(data) + b"\0synthetic pi-aot fixture " + tag + b"\n"


def _make_assets(root, target, exe, entries=None, checksum=None):
    assets = Path(root) / "assets"
    assets.mkdir(parents=True, exist_ok=True)
    archive = assets / f"pi-aot-{target}.zip"
    files = {
        "pi-aot.exe": exe,
        "adapter/main.js": b"// synthetic adapter\n",
        "LICENSE": b"synthetic MIT fixture license\n",
        "THIRD-PARTY-NOTICES.txt": b"synthetic notices\n",
    }
    if entries is not None:
        files = entries
    with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as bundle:
        for name, payload in files.items():
            bundle.writestr(name, payload)
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    line = checksum if checksum is not None else f"{digest}  {archive.name}\n"
    (assets / f"{archive.name}.sha256").write_text(line, encoding="utf-8", newline="")
    installer = assets.parent / "install/install.ps1"
    installer.parent.mkdir(exist_ok=True)
    shutil.copyfile(SCRIPT, installer)
    registry = assets.parent / "release/targets.json"
    registry.parent.mkdir(exist_ok=True)
    registry.write_text(json.dumps({"schema": 1, "targets": {
        target: {"qualified": True, "sha256": digest}
    }}))
    return assets, archive


def _install(prefix, assets, *options, timeout=120):
    args = [
        POWERSHELL,
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
        str(assets.parent / "install/install.ps1"),
        "-Prefix",
        str(prefix),
        "-Assets",
        str(assets),
        *options,
    ]
    return subprocess.run(args, capture_output=True, text=True, timeout=timeout)


def _tree(root):
    root = Path(root)
    if not root.exists():
        return {}
    return {
        str(path.relative_to(root)).replace(os.sep, "/"): path.read_bytes()
        for path in sorted(root.rglob("*"))
        if path.is_file()
    }


def _leftovers(prefix):
    prefix = Path(prefix)
    if not prefix.exists():
        return []
    found = []
    for path in prefix.rglob("*"):
        name = path.name.lower()
        if ".pi-aot-stage-" in name or ".pi-aot-backup-" in name or name.endswith(".tmp"):
            found.append(str(path))
    return found


def _lock_exclusive(path):
    kernel32 = ctypes.__dict__["WinDLL"]("kernel32", use_last_error=True)
    kernel32.CreateFileW.restype = ctypes.c_void_p
    kernel32.CreateFileW.argtypes = [
        ctypes.c_wchar_p,
        ctypes.c_uint32,
        ctypes.c_uint32,
        ctypes.c_void_p,
        ctypes.c_uint32,
        ctypes.c_uint32,
        ctypes.c_void_p,
    ]
    handle = kernel32.CreateFileW(str(path), 0x80000000, 0, None, 3, 0x80, None)
    if handle in (None, ctypes.c_void_p(-1).value):
        raise OSError(ctypes.__dict__["get_last_error"](), f"failed to lock {path}")
    return kernel32, handle


def _unlock(lock):
    kernel32, handle = lock
    kernel32.CloseHandle(handle)


class WindowsContractTests(unittest.TestCase):
    def test_bootstrap_path(self):
        script = SCRIPT.with_name('get.ps1').read_text(encoding='utf-8')
        update = script[script.index('Pi AOT installation failed.'):]
        for token in ('[Microsoft.Win32.Registry]::CurrentUser', 'DoNotExpandEnvironmentNames',
                      "GetValueKind('Path')", "SetValue('Path', $updated, $kind)",
                      '$env:Path = Add-BinPath'):
            self.assertIn(token, update)
        self.assertIn('!$env:HOME -and !$env:XDG_DATA_HOME -and !$env:PI_AOT_HOME', update)
        self.assertIn("Join-Path $env:LOCALAPPDATA 'pi-aot'", update)
        self.assertIn("SetEnvironmentVariable('PI_AOT_HOME', $root, 'User')", update)
        self.assertIn('$env:PI_AOT_HOME = $root', update)
        self.assertNotIn('LocalMachine', script)
        self.assertNotIn("SetEnvironmentVariable('Path'", script)

    @unittest.skipUnless(WINDOWS_HOST, SKIP_WINDOWS)
    def test_bootstrap_path_entries(self):
        script = SCRIPT.with_name('get.ps1').read_text(encoding='utf-8')
        helper = script[script.index('function Add-BinPath'):script.index('    $src =')]
        checks = r'''
$bin = 'C:\Local Apps\bin'
$env:SYNTHETIC_ROOT = 'C:\Local Apps'
foreach ($entry in 'c:/local apps/BIN/', '"C:\Local Apps\bin"', '%SYNTHETIC_ROOT%\bin') {
    if ((Add-BinPath $entry $true) -cne $entry) { throw 'duplicate' }
}
foreach ($old in '', 'C:\tools', '%SYNTHETIC_ROOT%\other;') {
    $expected = if ($old) { $old.TrimEnd(';') + ';' + $bin } else { $bin }
    if ((Add-BinPath $old $true) -cne $expected) { throw 'append' }
    if ((Add-BinPath $expected $false) -cne $expected) { throw 'repeat' }
}
'''
        assert POWERSHELL is not None
        subprocess.run([POWERSHELL, '-NoProfile', '-NonInteractive', '-Command',
                        "$ErrorActionPreference = 'Stop'\n" + helper + checks], check=True)

    def test_contract(self):
        self.assertTrue(SCRIPT.is_file(), f"missing installer: {SCRIPT}")
        text = SCRIPT.read_text(encoding="utf-8")
        for token in (
            "$Prefix",
            "$Assets",
            "[switch]$Experimental",
            "[string]$Sha256",
            "ReparsePoint",
            "targets.json",
            "qualified",
            ".pi-aot-install.json",
            "SHA256",
            ".sha256",
            "windows-x64",
            "windows-arm64",
        ):
            self.assertIn(token, text, f"install.ps1 missing {token}")
        for name in REQUIRED:
            self.assertIn(name, text, f"install.ps1 missing archive entry {name}")
        for forbidden in (
            "ExtractToDirectory",
            "SetEnvironmentVariable",
            "RunAsAdministrator",
        ):
            self.assertNotIn(
                forbidden.lower(),
                text.lower(),
                f"install.ps1 must not use {forbidden}",
            )


@unittest.skipUnless(WINDOWS_HOST, SKIP_WINDOWS)
class WindowsInstallTests(unittest.TestCase):
    def test_experimental_trust(self):
        target = _host_target()
        exe = _pe_executable(MACHINES[target])
        with tempfile.TemporaryDirectory(prefix="pi-aot-windows-") as tmp:
            root = Path(tmp)
            prefix = root / "prefix"
            assets, archive = _make_assets(root, target, exe)
            digest = hashlib.sha256(archive.read_bytes()).hexdigest()
            registry = root / "release/targets.json"
            record = {"qualified": False, "experimental": True}
            opts = ("-Experimental", "-Sha256", digest.upper())
            for entry, args in (
                (record, ()),
                (record, opts[:1]),
                (record, opts[1:]),
                (record, (*opts[:2], "0" * 64)),
                (record, (*opts[:2], "invalid")),
                (dict(record, experimental="true"), opts),
                (dict(record, sha256="0" * 64), opts),
                ({"qualified": True, "sha256": "0" * 64}, opts),
            ):
                with self.subTest(entry=entry, args=args):
                    registry.write_text(json.dumps({"schema": 1, "targets": {target: entry}}))
                    self.assertNotEqual(_install(prefix, assets, *args).returncode, 0)
                    self.assertFalse(prefix.exists())

            registry.write_text(json.dumps({"schema": 1, "targets": {target: record}}))
            result = _install(prefix, assets, *opts)
            self.assertEqual(result.returncode, 0, result.stderr)
            installed = prefix / "bin/pi-aot.exe"
            self.assertEqual(installed.read_bytes(), exe)
            pinned = dict(record, sha256=digest)
            registry.write_text(json.dumps({"schema": 1, "targets": {target: pinned}}))
            result = _install(prefix, assets, "-Experimental")
            self.assertEqual(result.returncode, 0, result.stderr)
            installed.write_bytes(b"modified")
            self.assertNotEqual(_install(prefix, assets, *opts).returncode, 0)
            self.assertEqual(installed.read_bytes(), b"modified")

    def test_layout(self):
        target = _host_target()
        exe = _pe_executable(MACHINES[target])
        with tempfile.TemporaryDirectory(prefix="pi-aot-windows-") as tmp:
            root = Path(tmp)
            assets, _ = _make_assets(root, target, exe)
            prefix = root / "prefix with space"
            (prefix / "bin").mkdir(parents=True)
            (prefix / "bin" / "user-file.txt").write_text("keep\n", encoding="utf-8")
            result = _install(prefix, assets)
            self.assertEqual(result.returncode, 0, result.stderr)
            installed = prefix / "bin"
            self.assertEqual(
                set(_tree(installed)),
                {
                    "pi-aot.exe",
                    "adapter/main.js",
                    "LICENSE",
                    "THIRD-PARTY-NOTICES.txt",
                    "user-file.txt",
                    ".pi-aot-install.json",
                },
            )
            self.assertEqual((installed / "pi-aot.exe").read_bytes(), exe)
            self.assertEqual((installed / "user-file.txt").read_text(encoding="utf-8"), "keep\n")
            self.assertEqual(_leftovers(prefix), [])
            result = _install(prefix, assets)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(_leftovers(prefix), [])
            self.assertEqual((installed / "user-file.txt").read_text(encoding="utf-8"), "keep\n")

    def test_tamper(self):
        target = _host_target()
        exe1 = _pe_executable(MACHINES[target], b"v1")
        exe2 = _pe_executable(MACHINES[target], b"v2")
        with tempfile.TemporaryDirectory(prefix="pi-aot-windows-") as tmp:
            root = Path(tmp)
            assets1, _ = _make_assets(root, target, exe1)
            prefix = root / "prefix"
            result = _install(prefix, assets1)
            self.assertEqual(result.returncode, 0, result.stderr)
            before = _tree(prefix / "bin")
            name = f"pi-aot-{target}.zip"
            bad_checksums = (
                f"{'0' * 64}  {name}\n",
                f"{'0' * 64} {name}\n",
                f"{'0' * 64}  other.zip\n",
                f"{'0' * 64}  {name}\n{'0' * 64}  {name}\n",
            )
            for index, line in enumerate(bad_checksums):
                assets2, _ = _make_assets(root / f"bad-{index}", target, exe2, checksum=line)
                result = _install(prefix, assets2)
                self.assertNotEqual(result.returncode, 0, line)
                self.assertEqual(_tree(prefix / "bin"), before)
                self.assertEqual(_leftovers(prefix), [])

    def test_arch(self):
        target = _host_target()
        other = "windows-arm64" if target == "windows-x64" else "windows-x64"
        with tempfile.TemporaryDirectory(prefix="pi-aot-windows-") as tmp:
            root = Path(tmp)
            prefix = root / "prefix"
            wrong_exe = _pe_executable(MACHINES[other])
            assets, _ = _make_assets(root / "wrong-arch", target, wrong_exe)
            result = _install(prefix, assets)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(_tree(prefix / "bin"), {})
            self.assertEqual(_leftovers(prefix), [])

            good_exe = _pe_executable(MACHINES[target])
            assets, _ = _make_assets(root / "wrong-target", other, good_exe)
            result = _install(prefix, assets)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(_tree(prefix / "bin"), {})
            self.assertEqual(_leftovers(prefix), [])

            truncated, _ = _make_assets(root / "truncated", target, b"MZ")
            result = _install(prefix, truncated)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(_tree(prefix / "bin"), {})
            self.assertEqual(_leftovers(prefix), [])

    def test_reparse(self):
        target = _host_target()
        exe = _pe_executable(MACHINES[target])
        with tempfile.TemporaryDirectory(prefix="pi-aot-windows-") as tmp:
            root = Path(tmp)
            prefix = root / "prefix"
            base = {
                "pi-aot.exe": exe,
                "adapter/main.js": b"// synthetic adapter\n",
                "LICENSE": b"synthetic MIT fixture license\n",
                "THIRD-PARTY-NOTICES.txt": b"synthetic notices\n",
            }
            escape = root / "escape.txt"
            for index, entry in enumerate(("../escape.txt", "/escape.txt", "adapter/../../escape.txt")):
                entries = dict(base)
                entries[entry] = b"escape\n"
                assets, _ = _make_assets(root / f"traversal-{index}", target, exe, entries=entries)
                result = _install(prefix, assets)
                self.assertNotEqual(result.returncode, 0, entry)
                self.assertFalse(escape.exists())
                self.assertEqual(_tree(prefix / "bin"), {})
                self.assertEqual(_leftovers(prefix), [])

            extra = dict(base)
            extra["extra.txt"] = b"unexpected\n"
            assets, _ = _make_assets(root / "extra", target, exe, entries=extra)
            result = _install(prefix, assets)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(_tree(prefix / "bin"), {})

            outside = root / "outside"
            outside.mkdir()
            link = root / "junction-prefix"
            link.mkdir()
            junction = link / "bin"
            made = subprocess.run(
                ["cmd", "/c", "mklink", "/J", str(junction), str(outside)],
                capture_output=True,
                text=True,
            )
            self.assertEqual(made.returncode, 0, made.stderr or made.stdout)
            assets, _ = _make_assets(root / "junction", target, exe)
            result = _install(link, assets)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(_tree(outside), {})
            self.assertEqual(_leftovers(link), [])

    def test_busy(self):
        target = _host_target()
        exe1 = _pe_executable(MACHINES[target], b"v1")
        exe2 = _pe_executable(MACHINES[target], b"v2")
        with tempfile.TemporaryDirectory(prefix="pi-aot-windows-") as tmp:
            root = Path(tmp)
            assets1, _ = _make_assets(root, target, exe1)
            prefix = root / "prefix"
            result = _install(prefix, assets1)
            self.assertEqual(result.returncode, 0, result.stderr)
            before = _tree(prefix / "bin")
            assets2, _ = _make_assets(root / "second", target, exe2)
            lock = _lock_exclusive(prefix / "bin" / "pi-aot.exe")
            try:
                result = _install(prefix, assets2)
            finally:
                _unlock(lock)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(_tree(prefix / "bin"), before)
            self.assertEqual(_leftovers(prefix), [])
            result = _install(prefix, assets2)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((prefix / "bin" / "pi-aot.exe").read_bytes(), exe2)
            self.assertEqual(_leftovers(prefix), [])


if __name__ == "__main__":
    unittest.main()
