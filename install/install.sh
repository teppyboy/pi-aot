#!/bin/sh
set -eu

usage() {
  printf 'usage: sh install.sh --prefix DIR [--assets DIR] [--experimental [--sha256 HEX]]\n'
}

die() {
  printf 'install.sh: %s\n' "$*" >&2
  exit 1
}

prefix=
assets=.
experimental=no
sha256=
while [ "$#" -gt 0 ]; do
  case "$1" in
    --prefix)
      [ "$#" -ge 2 ] || die "--prefix requires a directory"
      prefix=$2
      shift 2
      ;;
    --prefix=*)
      prefix=${1#*=}
      shift
      ;;
    --assets)
      [ "$#" -ge 2 ] || die "--assets requires a directory"
      assets=$2
      shift 2
      ;;
    --assets=*)
      assets=${1#*=}
      shift
      ;;
    --experimental)
      experimental=yes
      shift
      ;;
    --sha256|--sha256=*)
      if [ "$1" = --sha256 ]; then
        [ "$#" -ge 2 ] || die "--sha256 requires HEX"
        shift
        sha256=$1
      else
        sha256=${1#*=}
      fi
      [ -n "$sha256" ] || die "--sha256 requires HEX"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      die "unknown argument: $1"
      ;;
  esac
done
[ -n "$prefix" ] || die "--prefix is required"
[ -n "$assets" ] || die "--assets requires a directory"

os=$(uname -s)
case "$os" in
  Linux) os=linux ;;
  Darwin) os=darwin ;;
  *) die "unsupported operating system: $os" ;;
esac
arch=$(uname -m)
case "$arch" in
  x86_64|amd64) arch=x64 ;;
  arm64|aarch64) arch=arm64 ;;
  *) die "unsupported architecture: $arch" ;;
esac
target="$os-$arch"
name="pi-aot-$target.zip"
archive="$assets/$name"
checksum="$archive.sha256"

[ -f "$archive" ] || die "missing archive: $archive"
[ -f "$checksum" ] || die "missing checksum: $checksum"

command -v python3 >/dev/null 2>&1 || die "python3 is required"
python3 -I - "$0" "$prefix" "$archive" "$target" "$experimental" "$sha256" <<'PY'
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import sys
import tempfile
import zipfile

script, prefix, archive, target, experimental, supplied = sys.argv[1:]
archive = Path(archive)
registry = Path(script).resolve().parent.parent / "release/targets.json"
records = json.loads(registry.read_text())
record = records["targets"].get(target, {})
opted_in = (experimental == "yes" and record.get("qualified") is False
            and record.get("experimental") is True)
if records.get("schema") != 1 or not (record.get("qualified") is True or opted_in):
    sys.exit(f"install.sh: unqualified target: {target}")
expected = record.get("sha256")
if supplied and not opted_in:
    sys.exit("install.sh: --sha256 requires --experimental on an experimental target")
if opted_in:
    if (supplied or expected is None) and not re.fullmatch(r"[0-9a-fA-F]{64}", supplied):
        sys.exit("install.sh: provide an independently trusted --sha256 HEX (64 hex digits)")
    if expected is None:
        expected = supplied.lower()
    elif supplied and supplied.lower() != expected:
        sys.exit("install.sh: --sha256 conflicts with registry checksum")

files = ("adapter/main.js", "LICENSE", "THIRD-PARTY-NOTICES.txt", "pi-aot")
# macOS aliases /tmp and /var. Resolve ancestors, not the install destination.
destination = Path(prefix).absolute()
bin_dir = destination.parent.resolve() / destination.name / "bin"
marker = bin_dir / ".pi-aot-install.json"
for path in (*bin_dir.parents, bin_dir, bin_dir / "adapter", marker):
    if path.is_symlink():
        sys.exit(f"install.sh: symlink refused: {path}")
owned = json.loads(marker.read_text()) if marker.exists() else {}
for name in files:
    dest = bin_dir / name
    if dest.is_symlink() or (dest.exists() and (not dest.is_file() or
            owned.get(name) != hashlib.sha256(dest.read_bytes()).hexdigest())):
        sys.exit(f"install.sh: refusing foreign or modified file: {dest}")

with archive.open("rb") as stream:
    digest = hashlib.sha256()
    for block in iter(lambda: stream.read(1024 * 1024), b""):
        digest.update(block)
    checksum = Path(str(archive) + ".sha256").read_text().rstrip("\n")
    if digest.hexdigest() != expected or checksum != f"{digest.hexdigest()}  {archive.name}":
        sys.exit("install.sh: checksum mismatch")
    with zipfile.ZipFile(stream) as package:
        if sorted(package.namelist()) != sorted(files) or any(
            stat.S_IFMT(item.external_attr >> 16) not in (0, stat.S_IFREG)
            for item in package.infolist()
        ):
            sys.exit("install.sh: unsafe archive contents")
        bin_dir.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=bin_dir) as tmp:
            stage = Path(tmp)
            (stage / "adapter").mkdir()
            hashes = {}
            for name in files:
                data = package.read(name)
                hashes[name] = hashlib.sha256(data).hexdigest()
                (stage / name).write_bytes(data)
                (stage / name).chmod(0o755 if name == "pi-aot" else 0o644)
            (stage / marker.name).write_text(json.dumps(hashes))
            (bin_dir / "adapter").mkdir(exist_ok=True)
            replaced = []
            try:
                for name in (*files, marker.name):
                    dest = bin_dir / name
                    backup = stage / (dest.name + ".old") if dest.exists() else None
                    if backup:
                        os.link(dest, backup)
                    os.replace(stage / name, dest)
                    replaced.append((dest, backup))
            except OSError:
                for dest, backup in reversed(replaced):
                    if backup:
                        os.replace(backup, dest)
                    else:
                        dest.unlink()
                raise
print(f"Installed pi-aot ({target}) to {bin_dir}")
PY
