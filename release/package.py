"""Build standalone and npm release archives for one pi-aot target.

Candidate generator inputs under ``root``:

- ``bin/pi-aot`` (``bin/pi-aot.exe`` for Windows targets): target executable.
- ``adapter/main.js``: Bun-bundled adapter resource.
- ``LICENSE`` and ``THIRD-PARTY-NOTICES.txt``: shipped notices.
- ``VERSION`` or ``Cargo.toml``: package version.

Outputs live under ``root/dist``: the standalone flat zip plus checksum,
the npm main package archive plus checksum, and the target platform npm
package archive plus checksum. ``pack`` returns the standalone zip path.
"""

import contextlib
import gzip
import hashlib
import io
import json
import os
import re
import stat
import struct
import tarfile
import tempfile
import tomllib
import zipfile
from pathlib import Path

TARGETS = (
    "linux-x64",
    "linux-arm64",
    "darwin-x64",
    "darwin-arm64",
    "windows-x64",
    "windows-arm64",
)
TARGET_SPECS = {
    "linux-x64": {"os": "linux", "npm_os": "linux", "arch": "x64"},
    "linux-arm64": {"os": "linux", "npm_os": "linux", "arch": "arm64"},
    "darwin-x64": {"os": "darwin", "npm_os": "darwin", "arch": "x64"},
    "darwin-arm64": {"os": "darwin", "npm_os": "darwin", "arch": "arm64"},
    "windows-x64": {"os": "windows", "npm_os": "win32", "arch": "x64"},
    "windows-arm64": {"os": "windows", "npm_os": "win32", "arch": "arm64"},
}
VERSION_RE = re.compile(
    r"^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$"
)
NPM_TEMPLATES = Path(__file__).resolve().parent.parent / "npm"


def _exe_name(target):
    spec = TARGET_SPECS[target]
    return "pi-aot.exe" if spec["os"] == "windows" else "pi-aot"


def _split_target(target):
    if target not in TARGET_SPECS:
        raise ValueError(f"unsupported target: {target}")
    spec = TARGET_SPECS[target]
    return spec["os"], spec["arch"]


def _require_regular(root, relative, label):
    path = root / relative
    try:
        info = path.lstat()
    except FileNotFoundError:
        raise ValueError(f"missing {label}: {relative}") from None
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
        raise ValueError(f"{label} must be a regular file: {relative}")
    if info.st_size == 0:
        raise ValueError(f"empty {label}: {relative}")
    return path


def _package_version(root):
    version_path = root / "VERSION"
    try:
        version_path.lstat()
        present = True
    except FileNotFoundError:
        present = False
    if present:
        version = _require_regular(root, Path("VERSION"), "version file").read_text(
            encoding="utf-8"
        ).strip()
    else:
        cargo_path = root / "Cargo.toml"
        try:
            cargo_path.lstat()
            cargo_present = True
        except FileNotFoundError:
            cargo_present = False
        if not cargo_present:
            raise ValueError("missing package version: provide VERSION or Cargo.toml")
        cargo = _require_regular(root, Path("Cargo.toml"), "manifest")
        try:
            version = tomllib.loads(cargo.read_text(encoding="utf-8"))["package"][
                "version"
            ]
        except (KeyError, TypeError, tomllib.TOMLDecodeError) as error:
            raise ValueError(f"invalid Cargo.toml package version: {error}") from None
    if not isinstance(version, str) or not VERSION_RE.fullmatch(version):
        raise ValueError(f"invalid package version: {version!r}")
    return version


def _detect_binary(data):
    if data.startswith(b"\x7fELF"):
        if len(data) < 20 or data[4] != 2 or data[5] not in (1, 2):
            raise ValueError("invalid ELF executable")
        endian = "<" if data[5] == 1 else ">"
        machine = struct.unpack_from(endian + "H", data, 18)[0]
        arch = {62: "x64", 183: "arm64"}.get(machine)
        if arch is None:
            raise ValueError(f"unsupported ELF architecture: {machine}")
        return "linux", arch
    if data.startswith(b"\xcf\xfa\xed\xfe"):
        if len(data) < 8:
            raise ValueError("invalid Mach-O executable")
        cpu = struct.unpack_from("<I", data, 4)[0]
        arch = {0x01000007: "x64", 0x0100000C: "arm64"}.get(cpu)
        if arch is None:
            raise ValueError(f"unsupported Mach-O architecture: {cpu:#x}")
        return "darwin", arch
    if data.startswith(b"MZ"):
        if len(data) < 0x40:
            raise ValueError("invalid PE executable")
        offset = struct.unpack_from("<I", data, 0x3C)[0]
        if len(data) < offset + 6 or data[offset : offset + 4] != b"PE\x00\x00":
            raise ValueError("invalid PE executable")
        machine = struct.unpack_from("<H", data, offset + 4)[0]
        arch = {0x8664: "x64", 0xAA64: "arm64"}.get(machine)
        if arch is None:
            raise ValueError(f"unsupported PE architecture: {machine:#x}")
        return "windows", arch
    raise ValueError("unrecognized executable format")


def _validate_binary(data, target):
    expected = _split_target(target)
    detected = _detect_binary(data)
    if detected != expected:
        found = f"{detected[0]}-{detected[1]}"
        raise ValueError(
            f"executable target mismatch: expected {target}, found {found}"
        )


def _write_atomic(path, writer):
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, temp_name = tempfile.mkstemp(prefix=f".{path.name}.", dir=str(path.parent))
    os.close(fd)
    temp = Path(temp_name)
    try:
        writer(temp)
        os.chmod(temp, 0o644)
        os.replace(temp, path)
    except BaseException:
        with contextlib.suppress(OSError):
            temp.unlink()
        raise


def _write_bytes(path, data):
    def writer(temp):
        temp.write_bytes(data)

    _write_atomic(path, writer)


def _write_zip(path, entries):
    def writer(temp):
        with zipfile.ZipFile(temp, "w", compression=zipfile.ZIP_DEFLATED) as archive:
            for name in sorted(entries):
                data, mode = entries[name]
                info = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
                info.create_system = 3
                info.external_attr = (stat.S_IFREG | mode) << 16
                info.compress_type = zipfile.ZIP_DEFLATED
                archive.writestr(info, data)

    _write_atomic(path, writer)


def _write_tgz(path, entries):
    def writer(temp):
        with (
            temp.open("wb") as raw,
            gzip.GzipFile(
                filename="", mode="wb", fileobj=raw, compresslevel=9, mtime=0
            ) as compressed,
            tarfile.open(
                fileobj=compressed, mode="w", format=tarfile.USTAR_FORMAT
            ) as archive,
        ):
            for name in sorted(entries):
                data, mode = entries[name]
                info = tarfile.TarInfo(name)
                info.size = len(data)
                info.mode = mode
                info.mtime = 0
                info.uid = 0
                info.gid = 0
                info.uname = ""
                info.gname = ""
                archive.addfile(info, io.BytesIO(data))

    _write_atomic(path, writer)


def _write_checksum(archive):
    digest = hashlib.sha256()
    with archive.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    sidecar = archive.with_name(archive.name + ".sha256")
    _write_bytes(sidecar, f"{digest.hexdigest()}  {archive.name}\n".encode())


def _manifest_bytes(manifest):
    return (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode("utf-8")


def _load_template(name, templates):
    path = templates / name
    if not path.is_file():
        raise RuntimeError(f"missing npm template: {path}")
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise RuntimeError(f"invalid npm template {path}: {error}") from None


def _main_manifest(version, templates):
    manifest = _load_template("package.json", templates)
    manifest["version"] = version
    manifest["optionalDependencies"] = {
        f"pi-aot-{target}": version for target in TARGETS
    }
    if manifest.get("scripts"):
        raise RuntimeError("npm main package template must not define scripts")
    return manifest


def _platform_manifest(target, version, templates):
    spec = TARGET_SPECS[target]
    manifest = _load_template("platform-package.json", templates)
    manifest["name"] = f"pi-aot-{target}"
    manifest["version"] = version
    manifest["os"] = [spec["npm_os"]]
    manifest["cpu"] = [spec["arch"]]
    if manifest.get("scripts"):
        raise RuntimeError("npm platform package template must not define scripts")
    return manifest


def pack(target, root, *, templates=NPM_TEMPLATES):
    """Stage one target into standalone and npm archives and return the zip path."""
    root = Path(root)
    if not root.is_dir():
        raise ValueError(f"input root is not a directory: {root}")
    _split_target(target)
    version = _package_version(root)

    exe_name = _exe_name(target)
    binary_path = _require_regular(root, Path("bin") / exe_name, "target executable")
    adapter_path = _require_regular(
        root, Path("adapter") / "main.js", "bundled TypeScript adapter resource"
    )
    license_path = _require_regular(root, Path("LICENSE"), "license file")
    notices_path = _require_regular(
        root, Path("THIRD-PARTY-NOTICES.txt"), "third-party notices"
    )

    binary_bytes = binary_path.read_bytes()
    _validate_binary(binary_bytes, target)
    adapter_bytes = adapter_path.read_bytes()
    license_bytes = license_path.read_bytes()
    notices_bytes = notices_path.read_bytes()
    main_js_path = templates / "main.js"
    if not main_js_path.is_file():
        raise RuntimeError(f"missing npm template: {main_js_path}")
    main_js_bytes = main_js_path.read_bytes()

    standalone_entries = {
        exe_name: (binary_bytes, 0o755),
        "adapter/main.js": (adapter_bytes, 0o644),
        "LICENSE": (license_bytes, 0o644),
        "THIRD-PARTY-NOTICES.txt": (notices_bytes, 0o644),
    }
    main_entries = {
        "package/package.json": (_manifest_bytes(_main_manifest(version, templates)), 0o644),
        "package/main.js": (main_js_bytes, 0o755),
        "package/LICENSE": (license_bytes, 0o644),
        "package/THIRD-PARTY-NOTICES.txt": (notices_bytes, 0o644),
    }
    platform_entries = {
        "package/package.json": (
            _manifest_bytes(_platform_manifest(target, version, templates)),
            0o644,
        ),
        f"package/{exe_name}": (binary_bytes, 0o755),
        "package/adapter/main.js": (adapter_bytes, 0o644),
        "package/LICENSE": (license_bytes, 0o644),
        "package/THIRD-PARTY-NOTICES.txt": (notices_bytes, 0o644),
    }

    dist = root / "dist"
    zip_path = dist / f"pi-aot-{target}.zip"
    npm_dist = dist / "npm"
    main_tgz = npm_dist / f"pi-aot-{version}.tgz"
    platform_tgz = npm_dist / f"pi-aot-{target}-{version}.tgz"

    _write_zip(zip_path, standalone_entries)
    _write_checksum(zip_path)
    _write_tgz(main_tgz, main_entries)
    _write_checksum(main_tgz)
    _write_tgz(platform_tgz, platform_entries)
    _write_checksum(platform_tgz)
    return zip_path
