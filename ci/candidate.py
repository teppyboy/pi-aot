import argparse
import hashlib
import json
import os
import stat
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
if __name__ == "__main__":
    sys.path.insert(0, str(ROOT))

from release import export as export_module  # noqa: E402
from release import license as license_module  # noqa: E402
from release import package as package_module  # noqa: E402
from release import qualify as qualify_module  # noqa: E402

TARGETS = package_module.TARGETS
NOTICES = "THIRD-PARTY-NOTICES.txt"


def _regular(path, label):
    path = Path(path)
    try:
        info = path.lstat()
    except FileNotFoundError:
        raise ValueError(f"missing {label}: {path}") from None
    if stat.S_ISLNK(info.st_mode) or not stat.S_ISREG(info.st_mode):
        raise ValueError(f"{label} must be a regular file: {path}")
    if info.st_size == 0:
        raise ValueError(f"empty {label}: {path}")
    return path


def _read_registry(root):
    path = Path(root) / "release" / "targets.json"
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    if not isinstance(data, dict) or type(data.get("schema")) is not int:
        return {}
    if data.get("schema") != 1:
        return {}
    targets = data.get("targets")
    return targets if isinstance(targets, dict) else {}


def _sha256_file(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _promotion_block_reason(target, record, root, archive):
    if not isinstance(target, str) or target not in TARGETS:
        return "unsupported target"
    entry = _read_registry(root).get(target)
    if not isinstance(entry, dict) or entry.get("qualified") is not True:
        return "target is not qualified"
    try:
        valid = qualify_module.qualify(record)
    except Exception:
        valid = False
    if not valid:
        return "qualification evidence is missing or invalid"
    if not isinstance(record, dict) or record.get("target") != target:
        return "qualification evidence target mismatch"
    if entry.get("sha256") != record["artifact"]["sha256"]:
        return "qualification evidence does not match the registered archive"
    if archive is None:
        return "tested release candidate archive required"
    from ci.native_gate import collect

    archive = Path(archive)
    revision = entry.get("revision")
    evidence = record.get("evidence")
    if not isinstance(evidence, dict) or not revision or evidence.get("revision") != revision:
        return "qualification revision mismatch"
    bundle = archive.parent.parent
    expected = bundle / f"tested-{target}" / f"pi-aot-{target}.zip"
    if archive != expected:
        return "expected archive from the release-gate bundle"
    try:
        report = json.loads((bundle / "native-gate.json").read_bytes())
        digests = collect(bundle, revision)
        tested_pi = json.loads((archive.parent / 'pi.json').read_bytes())
        if tested_pi['version'] != record['pi']['version']:
            return "qualification used a different Pi version"
    except (OSError, TypeError, ValueError):
        return "missing or invalid six-target native results"
    if report != {"revision": revision, "archives": digests, "pi": tested_pi}:
        return "native results do not match the release gate"
    registry = _read_registry(root)
    if any(not isinstance(registry.get(t), dict) or registry[t].get("sha256") != digest
           for t, digest in digests.items()):
        return "tested archives do not match the registered release"
    return None


def can_promote(target, record, root=ROOT, archive=None):
    return _promotion_block_reason(target, record, root, archive) is None


def promote(target, record_path=None, root=ROOT, archive=None):
    if target not in TARGETS:
        print(f"unsupported target: {target}", file=sys.stderr)
        return 2
    record = None
    if record_path is not None:
        try:
            record = json.loads(Path(record_path).read_text(encoding="utf-8"))
        except (OSError, ValueError):
            print(
                "promotion blocked: qualification evidence is unreadable",
                file=sys.stderr,
            )
            return 1
    reason = _promotion_block_reason(target, record, root, archive)
    if reason is not None:
        print(f"promotion blocked: {reason}", file=sys.stderr)
        return 1
    print(f"promotion eligible: {target}")
    return 0


def _rust_host():
    version = subprocess.check_output(["rustc", "-vV"], text=True, timeout=30)
    for line in version.splitlines():
        if line.startswith("host: "):
            return line.removeprefix("host: ")
    raise ValueError("cannot determine native Cargo target")


def _cargo_notice_text(checkout):
    try:
        proc = subprocess.run(
            ["cargo", "metadata", "--locked", "--offline", "--format-version", "1",
             "--filter-platform", _rust_host()],
            cwd=str(checkout),
            capture_output=True,
            text=True,
            timeout=120,
        )
    except (OSError, subprocess.SubprocessError):
        raise ValueError("cannot collect genuine dependency license sources") from None
    if proc.returncode != 0:
        raise ValueError("cannot collect genuine dependency license sources")
    try:
        metadata = json.loads(proc.stdout)
    except ValueError:
        raise ValueError("invalid cargo metadata for license sources") from None
    packages = metadata.get("packages") if isinstance(metadata, dict) else None
    if not isinstance(packages, list):
        raise ValueError("cargo metadata lacks package license sources")
    chunks = []
    for package in sorted(
        (item for item in packages if isinstance(item, dict)),
        key=lambda item: (str(item.get("name")), str(item.get("version"))),
    ):
        name = package.get("name")
        version = package.get("version")
        if name == "pi-aot":
            continue
        manifest = package.get("manifest_path")
        if not isinstance(manifest, str) or not manifest:
            raise ValueError(f"missing manifest for cargo package {name} {version}")
        directory = Path(manifest).parent
        candidates = []
        license_file = package.get("license_file")
        if isinstance(license_file, str) and license_file:
            candidates.append(directory / license_file)
        if directory.is_dir():
            for entry in sorted(directory.iterdir()):
                if entry.name.upper().startswith(
                    ("LICENSE", "COPYING", "NOTICE", "UNLICENSE")
                ):
                    candidates.append(entry)
        seen = set()
        files = []
        for candidate in candidates:
            key = str(candidate)
            if key in seen:
                continue
            seen.add(key)
            files.append(_regular(candidate, f"license source for {name} {version}"))
        if not files:
            raise ValueError(
                f"missing genuine license source for cargo package {name} {version}"
            )
        texts = []
        for path in files:
            body = path.read_bytes().decode("utf-8", "replace")
            texts.append(f"--- {path.name} ---\n{body.rstrip()}\n")
        expression = package.get("license") or "see accompanying license texts"
        chunks.append(
            f"{name} {version} ({expression})\n\n" + "\n".join(texts)
        )
    if not chunks:
        raise ValueError("no genuine third-party license sources found")
    return "\n".join(chunks)


def _notices_bytes(checkout):
    checkout = Path(checkout)
    notices = checkout / NOTICES
    if notices.exists() or notices.is_symlink():
        return _regular(notices, "third-party notices").read_bytes()
    license_path = _regular(checkout / "LICENSE", "project license")
    project_license = license_path.read_bytes().decode("utf-8", "replace")
    cargo_notices = _cargo_notice_text(checkout)
    header = (
        "Pi AOT third-party notices assembled from the project license and "
        "local Cargo package license sources.\n\n"
    )
    body = (
        header
        + "Original pi-aot project license:\n\n"
        + project_license.rstrip()
        + "\n\nThird-party dependency licenses:\n\n"
        + cargo_notices
    )
    return body.encode("utf-8")


def _allocate_output_root(output_root):
    if output_root is None:
        configured = os.environ.get("PI_AOT_CANDIDATE_OUT")
        if configured:
            output_root = Path(configured)
        else:
            return Path(tempfile.mkdtemp(prefix="pi-aot-candidate-"))
    path = Path(output_root)
    if path.is_symlink():
        raise ValueError("candidate output must not be a symlink")
    if path.exists():
        if not path.is_dir() or any(path.iterdir()):
            raise ValueError(
                "candidate output root must be a new or empty directory: "
                f"{path}"
            )
    else:
        path.mkdir(parents=True, mode=0o700)
    os.chmod(path, 0o700)
    return path


def stage_candidate(
    target, repo_root=ROOT, output_root=None, binary=None, adapter=None
):
    if target not in TARGETS:
        raise ValueError(f"unsupported target: {target}")
    repo_root = Path(repo_root)
    out = _allocate_output_root(output_root)
    exe = "pi-aot.exe" if target.startswith("windows-") else "pi-aot"
    checkout = out / "checkout"
    exported = export_module.export_tracked(repo_root, checkout)
    findings = export_module.audit(checkout)
    if findings:
        raise ValueError("privacy audit failed: " + "; ".join(findings))
    license_findings = license_module.check_licenses(checkout)
    if license_findings:
        raise ValueError("license check failed: " + "; ".join(license_findings))

    if binary is None:
        subprocess.run(
            ["cargo", "build", "--release", "--locked", "--offline",
             "--target-dir", str(out.resolve() / "build")],
            cwd=checkout, check=True, timeout=900,
        )
        binary = out / "build" / "release" / exe
    if adapter is None:
        adapter = out / "main.js"
        subprocess.run(
            ["bun", "build", "adapter/main.ts", "--target=bun", f"--outfile={adapter.resolve()}"],
            cwd=checkout, check=True, timeout=120,
        )
    binary = _regular(binary, "target executable")
    adapter = _regular(adapter, "bundled adapter resource")
    target_bin = checkout / "bin" / exe
    target_bin.parent.mkdir(parents=True, exist_ok=True)
    target_bin.write_bytes(binary.read_bytes())
    target_bin.chmod(0o755)
    adapter_path = checkout / "adapter" / "main.js"
    adapter_path.parent.mkdir(parents=True, exist_ok=True)
    adapter_path.write_bytes(adapter.read_bytes())
    adapter_path.chmod(0o644)
    notices_path = checkout / NOTICES
    notices_path.write_bytes(_notices_bytes(checkout))
    notices_path.chmod(0o644)

    zip_path = package_module.pack(target, checkout, templates=checkout / "npm")
    artifacts = []
    for path in sorted((checkout / "dist").rglob("*")):
        if path.is_file():
            artifacts.append(
                {
                    "path": path.relative_to(checkout).as_posix(),
                    "sha256": _sha256_file(path),
                    "bytes": path.stat().st_size,
                }
            )
    entry = _read_registry(repo_root).get(target)
    qualified = (isinstance(entry, dict) and entry.get("qualified") is True
                 and entry.get("sha256") == _sha256_file(zip_path))
    evidence = {
        "schema": 1,
        "target": target,
        "qualified": qualified,
        "promotion_allowed": False,
        "evidence_scope": "private-local-staging",
        "exported_files": len(exported),
        "audit_findings": [],
        "license_findings": [],
        "artifact": {
            "file": zip_path.name,
            "sha256": _sha256_file(zip_path),
        },
        "artifacts": artifacts,
    }
    evidence_path = out / "evidence.json"
    evidence_path.write_text(
        json.dumps(evidence, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )
    evidence_path.chmod(0o600)
    return {**evidence, "evidence_path": str(evidence_path)}


def candidate(target):
    if target not in TARGETS:
        print(f"unsupported target: {target}", file=sys.stderr)
        return 2
    try:
        evidence = stage_candidate(target)
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"candidate staging failed: {error}", file=sys.stderr)
        return 1
    evidence_path = Path(evidence["evidence_path"])
    dist = evidence_path.parent / "checkout" / "dist"
    print(f"staged {target} local artifacts in {dist}")
    print(f"private evidence: {evidence_path}")
    print(f"qualified={str(evidence['qualified']).lower()} promotion=blocked")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(prog="candidate.py")
    parser.add_argument("target")
    parser.add_argument("--promote", action="store_true")
    parser.add_argument("--record", type=Path, default=None)
    parser.add_argument("--archive", type=Path)
    args = parser.parse_args(argv)
    if args.promote:
        return promote(args.target, record_path=args.record, archive=args.archive)
    if args.archive is not None:
        parser.error("--archive requires --promote")
    if args.record is not None:
        print("--record requires --promote", file=sys.stderr)
        return 2
    return candidate(args.target)


if __name__ == "__main__":
    raise SystemExit(main())
