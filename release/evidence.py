"""Assemble per-target qualification evidence from a private run directory.

``root/manifest.json`` binds the target host, source revision, artifact and
input digests, signed-off audit, verification commands and raw row references.
Raw row files follow ``benchmark/run.py`` ``raw.jsonl`` rows. Every relative
path must stay inside ``root``; declared digests are recomputed and the gate
result is derived from the raw rows.
"""

import hashlib
import json
import re
import stat
import statistics
import sys
import zipfile
from datetime import datetime
from pathlib import Path, PurePosixPath, PureWindowsPath

if __name__ == "__main__":
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from benchmark.gate import evaluate
from benchmark.native import valid_version
from release.qualify import has_synthetic_data

TARGETS = {
    "linux-x64": ("linux", "x64"),
    "linux-arm64": ("linux", "arm64"),
    "darwin-x64": ("darwin", "x64"),
    "darwin-arm64": ("darwin", "arm64"),
    "windows-x64": ("windows", "x64"),
    "windows-arm64": ("windows", "arm64"),
}
VARIANTS = ("node", "core-aot", "embedded-aot")
SHA256 = re.compile(r"^[0-9a-f]{64}$")
REVISION = re.compile(r"^(?:[0-9a-f]{40}|[0-9a-f]{64})$")


def _dict(value, label):
    if not isinstance(value, dict):
        raise ValueError(f"{label} must be an object")
    return value


def _text(value, label):
    if not isinstance(value, str) or not value.strip():
        raise ValueError(f"{label} must be a non-empty string")
    return value


def _sha(value, label):
    if not isinstance(value, str) or not SHA256.fullmatch(value):
        raise ValueError(f"{label} must be a SHA-256 digest")
    return value


def _sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _file(root, value, label):
    rel = _text(value, label)
    if "\0" in rel or "\\" in rel or PurePosixPath(rel).is_absolute() or PureWindowsPath(rel).anchor:
        raise ValueError(f"{label}: invalid relative path")
    if any(part in ("", ".", "..") for part in rel.split("/")):
        raise ValueError(f"{label}: path traversal rejected")
    resolved_root = root.resolve()
    current = root
    info = None
    for part in rel.split("/"):
        current = current / part
        try:
            info = current.lstat()
        except OSError:
            raise ValueError(f"{label}: missing file: {rel}") from None
        if stat.S_ISLNK(info.st_mode):
            raise ValueError(f"{label}: symlink rejected: {rel}")
    if info is None or not stat.S_ISREG(info.st_mode):
        raise ValueError(f"{label}: not a regular file: {rel}")
    if not current.resolve().is_relative_to(resolved_root):
        raise ValueError(f"{label}: path escapes root: {rel}")
    return current, rel


def _verified(root, entry, label):
    entry = _dict(entry, label)
    path, rel = _file(root, entry.get("path"), f"{label} path")
    expected = _sha(entry.get("sha256"), f"{label} sha256")
    actual = _sha256(path)
    if actual != expected:
        raise ValueError(f"{label}: stale digest for {rel}")
    return rel, actual


def _passed(value, label):
    item = _dict(value, label)
    if item.get("passed") is not True:
        raise ValueError(f"{label} must have passed")
    return item


def assemble(root: Path) -> dict:
    root = Path(root)
    if not root.is_dir():
        raise ValueError("evidence root is not a directory")
    manifest_path, _ = _file(root, "manifest.json", "manifest")
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, ValueError) as exc:
        raise ValueError(f"cannot read manifest: {exc}") from None
    manifest = _dict(manifest, "manifest")

    if type(manifest.get("schema")) is not int or manifest["schema"] != 1:
        raise ValueError("manifest schema must be 1")
    if manifest.get("synthetic") is not False or has_synthetic_data(manifest):
        raise ValueError("synthetic or missing provenance cannot qualify")
    target = _text(manifest.get("target"), "target")
    if target not in TARGETS:
        raise ValueError(f"unsupported target: {target}")
    os_name, arch = TARGETS[target]
    revision = manifest.get("revision")
    if not isinstance(revision, str) or not REVISION.fullmatch(revision):
        raise ValueError("revision must be a 40 or 64 character hex digest")
    host = _dict(manifest.get("host"), "host")
    if host.get("os") != os_name or host.get("arch") != arch:
        raise ValueError("host does not match target platform")
    pi = _dict(manifest.get("pi"), "pi")
    if pi.get("layout") != "managed" or not valid_version(pi.get("version")):
        raise ValueError("pi must be the managed layout with a stable version")
    compiler = _dict(manifest.get("compiler"), "compiler")
    compiler_sha = _sha(compiler.get("digest"), "compiler digest")

    artifact = _dict(manifest.get("artifact"), "artifact")
    expected_file = f"pi-aot-{target}.zip"
    if artifact.get("target") != target or artifact.get("file") != expected_file:
        raise ValueError("artifact does not match target")
    artifact_sha = _sha(artifact.get("sha256"), "artifact sha256")
    artifact_rel, actual_artifact_sha = _verified(root, artifact, "artifact")
    if actual_artifact_sha != artifact_sha:
        raise ValueError("artifact digest mismatch")
    try:
        with zipfile.ZipFile(root / artifact_rel) as archive:
            member = "pi-aot.exe" if target.startswith("windows-") else "pi-aot"
            if archive.namelist().count(member) != 1:
                raise ValueError("missing or duplicate launcher")
            if archive.getinfo(member).file_size > 256 * 1024 * 1024:
                raise ValueError("oversized launcher")
            launcher_sha = hashlib.sha256(archive.read(member)).hexdigest()
    except zipfile.BadZipFile as exc:
        raise ValueError("invalid standalone archive") from exc
    if artifact_rel.rsplit("/", 1)[-1] != expected_file:
        raise ValueError("artifact path does not match artifact file")

    inputs = manifest.get("inputs")
    if not isinstance(inputs, list) or not inputs:
        raise ValueError("inputs must be a non-empty list")
    input_out = []
    seen_inputs = set()
    for index, item in enumerate(inputs):
        rel, digest = _verified(root, item, f"inputs[{index}]")
        if rel in seen_inputs:
            raise ValueError(f"duplicate input path: {rel}")
        seen_inputs.add(rel)
        input_out.append({"path": rel, "sha256": digest})
    input_out.sort(key=lambda item: item["path"])

    acceptance = _dict(manifest.get("acceptance"), "acceptance")
    if acceptance.get("passed") is not True:
        raise ValueError("acceptance must have passed")
    suite = _text(acceptance.get("suite"), "acceptance suite")
    if _sha(acceptance.get("artifactSha256"), "acceptance artifactSha256") != artifact_sha:
        raise ValueError("acceptance artifact digest does not match artifact")

    workers = _dict(manifest.get("workers"), "workers")
    for name in ("imageResize", "codemode"):
        _passed(workers.get(name), f"workers.{name}")
    fallback = _dict(manifest.get("fallback"), "fallback")
    _passed(fallback.get("launch"), "fallback.launch")

    audit = _dict(manifest.get("audit"), "audit")
    audit_rel, audit_sha = _verified(root, audit, "audit")
    signer = _text(audit.get("signedOffBy"), "audit signedOffBy")
    signed_at = _text(audit.get("signedOffAt"), "audit signedOffAt")
    try:
        moment = datetime.fromisoformat(signed_at)
    except ValueError:
        raise ValueError("audit signedOffAt must be ISO-8601") from None
    if moment.tzinfo is None:
        raise ValueError("audit signedOffAt must include a timezone")
    if audit.get("revision") != revision:
        raise ValueError("audit signoff is for a different revision")
    if _sha(audit.get("artifactSha256"), "audit artifactSha256") != artifact_sha:
        raise ValueError("audit signoff is for a different artifact")

    verification = manifest.get("verification")
    if not isinstance(verification, list) or not verification:
        raise ValueError("verification must be a non-empty list")
    verification_out = []
    for index, item in enumerate(verification):
        item = _dict(item, f"verification[{index}]")
        command = item.get("command")
        if (
            not isinstance(command, list)
            or not command
            or not all(isinstance(part, str) and part.strip() for part in command)
        ):
            raise ValueError(f"verification[{index}] command must be argv")
        exit_code = item.get("exitCode")
        if type(exit_code) is not int or exit_code != 0:
            raise ValueError(f"verification[{index}] did not succeed")
        verification_out.append({"command": list(command), "exitCode": 0})

    raw_entries = manifest.get("raw")
    if not isinstance(raw_entries, list) or not raw_entries:
        raise ValueError("raw must be a non-empty list")
    raw_out = []
    rows = []
    seen_raw = set()
    for index, item in enumerate(raw_entries):
        path, rel = _file(
            root, _dict(item, f"raw[{index}]").get("path"), f"raw[{index}] path"
        )
        digest = _sha(item.get("sha256"), f"raw[{index}] sha256")
        data = path.read_bytes()
        if hashlib.sha256(data).hexdigest() != digest:
            raise ValueError(f"raw[{index}]: stale digest for {rel}")
        if rel in seen_raw:
            raise ValueError(f"duplicate raw reference: {rel}")
        seen_raw.add(rel)
        try:
            text = data.decode("utf-8")
        except (OSError, UnicodeDecodeError) as exc:
            raise ValueError(f"cannot read raw rows {rel}: {exc}") from None
        for line_no, line in enumerate(text.splitlines(), 1):
            if not line.strip():
                continue
            try:
                row = json.loads(line)
            except ValueError:
                raise ValueError(f"{rel} line {line_no}: invalid JSON") from None
            if not isinstance(row, dict):
                raise ValueError(f"{rel} line {line_no}: row must be an object")
            rows.append(row)
        raw_out.append({"path": rel, "sha256": digest})

    if not rows:
        raise ValueError("raw rows are empty")
    if not evaluate(rows):
        raise ValueError("raw rows do not satisfy the benchmark gate")
    for row in rows:
        if row["native"]["compilerSha256"] != compiler_sha:
            raise ValueError("raw row compiler does not match manifest compiler digest")
        if row.get("target") != target:
            raise ValueError("raw row target does not match manifest target")
        if row.get("pi") != pi["version"]:
            raise ValueError("raw row pi version does not match manifest")
        if row["native"]["launcherSha256"] != launcher_sha:
            raise ValueError("raw launcher does not match archive")
        if row.get("variant") != "node" and row.get("artifact") != artifact_sha:
            raise ValueError("raw row artifact does not match manifest artifact digest")

    gate_rounds = []
    for round_no in sorted({row["round"] for row in rows if row["phase"] == "warm"}):
        medians = {}
        for variant in VARIANTS:
            values = [
                row["rpcMs"]
                for row in rows
                if row["phase"] == "warm"
                and row["round"] == round_no
                and row["variant"] == variant
                and not row["warmup"]
            ]
            median = statistics.median(values)
            if (
                isinstance(median, bool)
                or not isinstance(median, (int, float))
                or not 0 < median < 2**63
            ):
                raise ValueError(f"round {round_no} {variant} median is invalid")
            medians[variant] = median
        gate_rounds.append({"round": round_no, "passed": True, "medians": medians})
    if len(gate_rounds) != 2:
        raise ValueError("gate must contain two warm rounds")

    return {
        "schema": 1,
        "target": target,
        "synthetic": False,
        "host": {"os": os_name, "arch": arch},
        "pi": {"layout": "managed", "version": pi["version"]},
        "compiler": {"digest": compiler_sha},
        "artifact": {
            "target": target,
            "file": expected_file,
            "sha256": artifact_sha,
        },
        "acceptance": {
            "passed": True,
            "suite": suite,
            "artifactSha256": artifact_sha,
        },
        "workers": {
            "imageResize": {"passed": True},
            "codemode": {"passed": True},
        },
        "fallback": {"launch": {"passed": True}},
        "gate": {"rounds": gate_rounds, "rows": rows},
        "evidence": {
            "platform": {"os": os_name, "arch": arch},
            "revision": revision,
            "artifact": {"path": artifact_rel, "sha256": artifact_sha},
            "inputs": input_out,
            "compiler": {"digest": compiler_sha},
            "audit": {
                "path": audit_rel,
                "sha256": audit_sha,
                "signedOffBy": signer,
                "signedOffAt": signed_at,
                "revision": revision,
                "artifactSha256": artifact_sha,
            },
            "verification": verification_out,
            "raw": raw_out,
            "gate": {"passed": True},
        },
    }


def main(argv=None):
    args = sys.argv[1:] if argv is None else argv
    if len(args) != 1:
        print("usage: release/evidence.py <private-run-dir>", file=sys.stderr)
        return 2
    try:
        record = assemble(Path(args[0]))
    except (OSError, ValueError) as exc:
        print(f"evidence assembly failed: {exc}", file=sys.stderr)
        return 1
    print(json.dumps(record, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
