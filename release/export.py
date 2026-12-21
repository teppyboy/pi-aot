import argparse
import fnmatch
import gzip
import io
import json
import os
import re
import stat
import subprocess
import sys
import tarfile
import tempfile
import zipfile
from pathlib import Path, PurePosixPath, PureWindowsPath

RESULT_KEYS = {
    "runId",
    "seed",
    "round",
    "block",
    "warmup",
    "variant",
    "phase",
    "target",
    "pi",
    "bun",
    "adapter",
    "artifact",
    "fixtureHash",
    "profileHash",
    "registrationHash",
    "launcher",
    "rpcMs",
    "cpuMs",
    "peakRssBytes",
    "mainPssBytes",
    "treePssBytes",
    "binaryBytes",
    "phaseMs",
    "error",
}
VARIANTS = {"node", "core-aot", "embedded-aot"}
PHASES = {"warm", "cold", "full-build", "js-cache", "binary-hit", "launch-overhead"}
STRING_KEYS = {
    "runId",
    "target",
    "pi",
    "bun",
    "adapter",
    "artifact",
    "fixtureHash",
    "profileHash",
    "registrationHash",
    "launcher",
}
NUMBER_KEYS = {
    "rpcMs",
    "cpuMs",
    "peakRssBytes",
    "mainPssBytes",
    "treePssBytes",
    "binaryBytes",
    "phaseMs",
}
BLOCKED_SUFFIXES = {
    ".bin",
    ".class",
    ".dll",
    ".dmg",
    ".dylib",
    ".exe",
    ".jar",
    ".jks",
    ".keystore",
    ".msi",
    ".node",
    ".o",
    ".p12",
    ".pem",
    ".pfx",
    ".pyc",
    ".so",
    ".sys",
    ".wasm",
}
BLOCKED_NAMES = {
    ".env",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
    "id_rsa",
}
BINARY_MAGICS = (
    b"\x7fELF",
    b"MZ",
    b"\xfe\xed\xfa\xce",
    b"\xce\xfa\xed\xfe",
    b"\xfe\xed\xfa\xcf",
    b"\xcf\xfa\xed\xfe",
    b"\xca\xfe\xba\xbe",
    b"\xbe\xba\xfe\xca",
    b"\x00asm",
)
ARCHIVE_SUFFIXES = (".tgz", ".tar.gz", ".tar.bz2", ".tar.xz", ".zip", ".tar", ".gz")
MAX_ARCHIVE_DEPTH = 4

_PERSONAL = re.compile(
    rb"(?:^|/)(?:ho" + rb"me|Use" + rb"rs)/[^/\s\"'`]+/"
    rb"|(?<![A-Za-z])[A-Za-z]:[\\/]Us" + rb"ers[\\/][^\\/\s\"'`]+"
    rb"|(?:^|/)ro" + rb"ot/"
)
_PRIVATE_KEY = re.compile(
    rb"-----BE" + rb"GIN [A-Z0-9 ]*" + rb"PRIV" + rb"ATE KEY-----"
    rb"|-----BE" + rb"GIN PGP PRIV" + rb"ATE KEY BLOCK-----"
)
_TOKEN = re.compile(
    rb"AK" + rb"IA[0-9A-Z]{16}"
    rb"|gh" + rb"[pousr]_[A-Za-z0-9]{20,}"
    rb"|xo" + rb"x[baprs]-[A-Za-z0-9-]{10,}"
    rb"|sk" + rb"-[A-Za-z0-9]{20,}"
)
_SECRET_ASSIGN = re.compile(
    rb"(?i)(?:api[_-]?key|sec" + rb"ret|tok" + rb"en|pass" + rb"word)"
    rb"\s*[:=]\s*[\"'][^\"'\n]{8,}"
)
_SESSION_NAME = re.compile(
    r"^(?:session|sessions|transcript|conversation|history)(?:[._-]|$)", re.I
)


def load_allowlist(root):
    path = Path(root) / "release" / "allowlist.txt"
    if not path.is_file():
        path = Path(__file__).with_name("allowlist.txt")
    return _patterns(path.read_text(encoding="utf-8"))


def _patterns(text):
    patterns = []
    for line in text.splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            patterns.append(line)
    return patterns


def is_allowed(rel, patterns):
    rel = rel.replace("\\", "/")
    while rel.startswith("./"):
        rel = rel[2:]
    allowed = False
    for pattern in patterns:
        if pattern.startswith("!"):
            if fnmatch.fnmatchcase(rel, pattern[1:]):
                allowed = False
        elif fnmatch.fnmatchcase(rel, pattern):
            allowed = True
    return allowed


def _personal_findings(rel, data):
    return [f"{rel}: personal path"] if _PERSONAL.search(data) else []


def _key_findings(rel, data):
    if _PRIVATE_KEY.search(data) or _TOKEN.search(data) or _SECRET_ASSIGN.search(data):
        return [f"{rel}: key"]
    return []


def _path_findings(rel):
    findings = []
    path = PurePosixPath(rel)
    parts = [part for part in path.parts if part not in ("", ".")]
    if not parts:
        return findings
    lower = [part.lower() for part in parts]
    name = lower[-1]
    if any(
        part in {"sessions", ".context", ".ssh", ".gnupg"}
        for part in lower
    ) or _SESSION_NAME.match(name):
        findings.append(f"{rel}: session")
    if (
        name in BLOCKED_NAMES
        or name.startswith(".env.")
        or any(name.endswith(suffix) or f"{suffix}." in name for suffix in BLOCKED_SUFFIXES)
        or any(part in {".ssh", ".gnupg", ".aws"} for part in lower)
    ):
        findings.append(f"{rel}: key")
    if _PERSONAL.search(rel.encode("utf-8", "surrogateescape")):
        findings.append(f"{rel}: personal path")
    return findings


def _is_archive(rel, data):
    name = PurePosixPath(rel).name.lower()
    if name.endswith((".zip", ".jar")) or data.startswith(b"PK\x03\x04"):
        return "zip"
    if (
        name.endswith((".tar", ".tgz", ".tar.gz", ".tar.bz2", ".tar.xz"))
        or (len(data) > 262 and data[257:262] == b"ustar")
    ):
        return "tar"
    if name.endswith(".gz"):
        return "gz"
    return None


def _is_binary(rel, data):
    name = PurePosixPath(rel).name.lower()
    if any(name.endswith(suffix) or f"{suffix}." in name for suffix in BLOCKED_SUFFIXES):
        return True
    if any(data.startswith(magic) for magic in BINARY_MAGICS):
        return True
    return b"\x00" in data[:4096] and not data.startswith(b"\x00asm")


def _jsonl_schema_errors(data):
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError:
        return ["not utf-8"]
    lines = [line for line in text.splitlines() if line.strip()]
    if not lines:
        return ["empty"]
    errors = []
    for index, line in enumerate(lines, 1):
        try:
            row = json.loads(line)
        except (ValueError, TypeError):
            errors.append(f"line {index} invalid JSON")
            continue
        if not isinstance(row, dict):
            errors.append(f"line {index} not an object")
            continue
        keys = set(row)
        if keys != RESULT_KEYS:
            missing = len(RESULT_KEYS - keys)
            extra = len(keys - RESULT_KEYS)
            errors.append(f"line {index} keys missing {missing} extra {extra}")
        if row.get("variant") not in VARIANTS:
            errors.append(f"line {index} variant")
        if row.get("phase") not in PHASES:
            errors.append(f"line {index} phase")
        if not isinstance(row.get("warmup"), bool):
            errors.append(f"line {index} warmup")
        for key in ("seed", "round", "block"):
            value = row.get(key)
            if not isinstance(value, int) or isinstance(value, bool):
                errors.append(f"line {index} {key}")
        for key in STRING_KEYS:
            if not isinstance(row.get(key), str):
                errors.append(f"line {index} {key}")
        if "error" in row and row["error"] is not None and not isinstance(row["error"], str):
            errors.append(f"line {index} error")
        for key in NUMBER_KEYS:
            value = row.get(key)
            if not isinstance(value, (int, float)) or isinstance(value, bool):
                errors.append(f"line {index} {key}")
        if errors:
            break
    return errors


def _unsafe_member(name):
    path = PureWindowsPath(name)
    return bool(path.anchor or ".." in path.parts)


def _scan_payload(rel, data, patterns, depth=0):
    findings = set(_path_findings(rel))
    if depth > MAX_ARCHIVE_DEPTH:
        findings.add(f"{rel}: archive nesting too deep")
        return findings
    kind = _is_archive(rel, data)
    if kind == "zip":
        try:
            with zipfile.ZipFile(io.BytesIO(data)) as archive:
                for info in sorted(archive.infolist(), key=lambda item: item.filename):
                    mode = stat.S_IFMT(info.external_attr >> 16)
                    if _unsafe_member(info.filename) or mode not in (0, stat.S_IFREG, stat.S_IFDIR):
                        findings.add(f"{rel}!/{info.filename}: unsafe archive member")
                        continue
                    if info.is_dir():
                        findings.update(_path_findings(f"{rel}!/{info.filename}"))
                        continue
                    member_rel = info.filename
                    findings.update(
                        _scan_payload(
                            f"{rel}!/{member_rel}",
                            archive.read(info),
                            patterns,
                            depth + 1,
                        )
                    )
        except (zipfile.BadZipFile, OSError, RuntimeError, ValueError):
            findings.add(f"{rel}: unreadable archive")
        return findings
    if kind == "tar":
        try:
            with tarfile.open(fileobj=io.BytesIO(data), mode="r:*") as archive:
                for info in sorted(archive.getmembers(), key=lambda item: item.name):
                    if _unsafe_member(info.name):
                        findings.add(f"{rel}!/{info.name}: unsafe archive member")
                        continue
                    if info.isdir():
                        findings.update(_path_findings(f"{rel}!/{info.name}"))
                        continue
                    if not info.isfile():
                        findings.add(f"{rel}!/{info.name}: unsafe archive member")
                        continue
                    stream = archive.extractfile(info)
                    if stream is None:
                        findings.add(f"{rel}!/{info.name}: unreadable archive member")
                        continue
                    findings.update(
                        _scan_payload(
                            f"{rel}!/{info.name}",
                            stream.read(),
                            patterns,
                            depth + 1,
                        )
                    )
        except (tarfile.TarError, OSError, EOFError, ValueError):
            findings.add(f"{rel}: unreadable archive")
        return findings
    if kind == "gz":
        try:
            inner = gzip.decompress(data)
        except (OSError, EOFError, ValueError):
            findings.add(f"{rel}: unreadable archive")
            return findings
        inner_name = rel[:-3] if rel.lower().endswith(".gz") else rel
        findings.update(_scan_payload(inner_name, inner, patterns, depth + 1))
        return findings
    if _is_binary(rel, data):
        findings.add(f"{rel}: binary")
        return findings
    findings.update(_personal_findings(rel, data))
    findings.update(_key_findings(rel, data))
    if rel.lower().endswith(".jsonl"):
        member = rel.rsplit("!/", 1)[-1]
        if not is_allowed(member, patterns):
            findings.add(f"{rel}: unapproved JSONL")
        else:
            errors = _jsonl_schema_errors(data)
            if errors:
                findings.add(f"{rel}: invalid JSONL schema ({errors[0]})")
    return findings


def audit(root):
    root = Path(root)
    if not root.is_dir():
        return [f"{root}: not a directory"]
    patterns = load_allowlist(root)
    findings = set()
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = sorted(name for name in dirnames if name != ".git")
        base = Path(dirpath)
        for dirname in dirnames:
            rel = (base / dirname).relative_to(root).as_posix()
            findings.update(_path_findings(rel))
        for filename in sorted(name for name in filenames if name != ".git"):
            path = base / filename
            rel = path.relative_to(root).as_posix()
            if path.is_symlink():
                findings.add(f"{rel}: symlink")
                continue
            try:
                data = path.read_bytes()
            except OSError:
                findings.add(f"{rel}: unreadable")
                continue
            findings.update(_scan_payload(rel, data, patterns))
    return sorted(findings)


def _git(repo, args):
    proc = subprocess.run(
        ["git", "-C", str(repo), *args],
        capture_output=True,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"git failed: {' '.join(args)}")
    return proc.stdout


def export_tracked(repo, staging):
    repo = Path(repo).resolve()
    staging = Path(staging).resolve()
    if staging == repo or staging.is_relative_to(repo):
        raise ValueError("staging must be outside the repository")
    for parent in (staging, *staging.parents):
        if (parent / ".git").exists():
            raise ValueError("staging must be outside Git")
    if staging.exists():
        if not staging.is_dir() or any(staging.iterdir()):
            raise ValueError("staging must be a clean directory")
    else:
        staging.mkdir(parents=True)
    tracked = {}
    for record in _git(repo, ["ls-files", "--stage", "-z"]).split(b"\0"):
        if not record:
            continue
        header, name = record.split(b"\t", 1)
        mode, oid, stage = header.decode().split()
        if stage != "0":
            raise ValueError("unmerged Git index")
        tracked[name.decode()] = (mode, oid)
    def blob(rel):
        mode, oid = tracked[rel]
        if mode not in {"100644", "100755"} or _unsafe_member(rel):
            raise ValueError(f"unsafe tracked file: {rel}")
        return _git(repo, ["cat-file", "blob", oid])

    if "release/allowlist.txt" not in tracked:
        raise ValueError("missing tracked allowlist")
    patterns = _patterns(blob("release/allowlist.txt").decode())
    exported = []
    with tempfile.TemporaryDirectory(dir=staging.parent) as tmp:
        for rel in sorted(tracked):
            if not is_allowed(rel, patterns):
                continue
            target = Path(tmp) / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(blob(rel))
            if tracked[rel][0] == "100755":
                target.chmod(0o755)
            exported.append(rel)
        findings = audit(Path(tmp))
        if findings:
            raise ValueError("privacy audit failed: " + "; ".join(findings))
        for child in Path(tmp).iterdir():
            child.rename(staging / child.name)
    return exported


def audit_history(repo):
    repo = Path(repo).resolve()
    patterns = load_allowlist(repo)
    raw = _git(repo, ["rev-list", "--objects", "--all"])
    objects = []
    for line in raw.splitlines():
        oid, _, path = line.partition(b" ")
        if path:
            objects.append(
                (
                    oid.decode("ascii"),
                    path.decode("utf-8", "replace"),
                )
            )
    blob_cache = {}
    findings = set()
    for oid, path in objects:
        if oid not in blob_cache:
            proc = subprocess.run(
                ["git", "-C", str(repo), "cat-file", "blob", oid],
                capture_output=True,
            )
            if proc.returncode != 0:
                blob_cache[oid] = None
            else:
                blob_cache[oid] = proc.stdout
        data = blob_cache[oid]
        if data is None:
            continue
        for finding in _scan_payload(path, data, patterns):
            findings.add(f"history:{finding}")
    return sorted(findings)


def main(argv=None):
    parser = argparse.ArgumentParser(prog="export.py")
    sub = parser.add_subparsers(dest="command", required=True)
    audit_parser = sub.add_parser("audit")
    audit_parser.add_argument("root", type=Path)
    export_parser = sub.add_parser("export")
    export_parser.add_argument("--repo", type=Path, default=Path("."))
    export_parser.add_argument("--staging", type=Path, required=True)
    history_parser = sub.add_parser("history")
    history_parser.add_argument("--repo", type=Path, default=Path("."))
    args = parser.parse_args(argv)
    try:
        if args.command == "audit":
            findings = audit(args.root)
        elif args.command == "export":
            exported = export_tracked(args.repo, args.staging)
            print(f"exported {len(exported)} tracked files to {args.staging}")
            return 0
        else:
            findings = audit_history(args.repo)
    except (ValueError, RuntimeError) as exc:
        print(str(exc), file=sys.stderr)
        return 2
    for finding in findings:
        print(finding)
    return 1 if findings else 0


if __name__ == "__main__":
    raise SystemExit(main())
