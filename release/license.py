import re
import tomllib
from pathlib import Path

FIXTURE_ROOTS = ("benchmark/fixtures", "tests/fixtures")
SECTIONS = (
    "original project code",
    "third-party notices",
    "fixture provenance inventory",
    "dependency license report",
)
PLACEHOLDERS = {"", "unknown", "unlicensed", "tbd", "planned", "proprietary", "none"}


def _heading_line(lines, title):
    for index, line in enumerate(lines):
        if line.startswith("## ") and title in line.lower():
            return index
    return None


def _section(text, title):
    lines = text.splitlines()
    start = _heading_line(lines, title)
    if start is None:
        return ""
    body = []
    for line in lines[start + 1 :]:
        if line.startswith("## "):
            break
        body.append(line)
    return "\n".join(body)


def _inventory(table):
    rows = {}
    for raw in table.splitlines():
        line = raw.strip()
        if not line.startswith("|") or not line.endswith("|"):
            continue
        cells = [cell.strip() for cell in line.strip("|").split("|")]
        if len(cells) != 4:
            continue
        path, origin, license_name, evidence = cells
        if path.lower() == "path" or set(path) <= {"-", ":", " "}:
            continue
        path = path.strip("`").strip()
        rows[path] = (origin, license_name, evidence)
    return rows


def _direct_crates(text):
    names = []
    section = None
    for raw in text.splitlines():
        line = raw.strip()
        if line.startswith("[") and line.endswith("]"):
            section = line[1:-1]
            continue
        if section is None or "dependencies" not in section:
            continue
        match = re.match(r"^([A-Za-z0-9_-]+)\s*=", line)
        if match:
            names.append(match.group(1))
    return names


def check_licenses(root: Path) -> list[str]:
    root = Path(root)
    findings = []

    license_path = root / "LICENSE"
    if not license_path.is_file():
        findings.append("missing LICENSE")
    else:
        body = " ".join(license_path.read_text(encoding="utf-8").split()).lower()
        for phrase in (
            "mit license",
            "permission is hereby granted, free of charge",
            'the software is provided "as is"',
        ):
            if phrase not in body:
                findings.append(f"LICENSE is missing MIT text: {phrase}")

    cargo = root / "Cargo.toml"
    if cargo.is_file():
        text = cargo.read_text(encoding="utf-8")
        if not re.search(r'^license\s*=\s*"MIT"\s*$', text, re.M):
            findings.append("Cargo.toml does not declare MIT")

    docs_path = root / "docs" / "licensing.md"
    if not docs_path.is_file():
        findings.append("missing docs/licensing.md")
        return sorted(findings)
    docs = docs_path.read_text(encoding="utf-8")
    lowered = docs.lower()
    for section in SECTIONS:
        if section not in lowered:
            findings.append(f"docs/licensing.md missing section: {section}")

    notices = _section(docs, "third-party notices").lower()
    for token in ("pi", "bun", "not relicensed", "historical"):
        if token not in notices:
            findings.append(f"third-party notices missing: {token}")

    table = _section(docs, "fixture provenance inventory")
    rows = _inventory(table)
    for path, (origin, license_name, evidence) in sorted(rows.items()):
        kind = origin.lower()
        cleaned_license = license_name.lower()
        cleaned_evidence = evidence.lower()
        if kind not in {"original", "third-party"}:
            findings.append(f"invalid provenance origin for {path}: {origin}")
        if cleaned_license in PLACEHOLDERS:
            findings.append(f"missing fixture license provenance: {path}")
        if cleaned_evidence in PLACEHOLDERS:
            findings.append(f"missing fixture provenance evidence: {path}")
        if kind == "third-party" and not re.search(
            r"https?://|sha256:[0-9a-f]{16,}", cleaned_evidence
        ):
            findings.append(f"third-party fixture lacks source evidence: {path}")

    for fixture_root in FIXTURE_ROOTS:
        directory = root / fixture_root
        if not directory.is_dir():
            continue
        for path in sorted(directory.rglob("*")):
            if path.is_file():
                relative = path.relative_to(root).as_posix()
                if relative not in rows:
                    findings.append(f"missing fixture provenance: {relative}")

    report = _section(docs, "dependency license report").lower()
    if cargo.is_file() and not report:
        findings.append("missing dependency license report")
    elif cargo.is_file():
        lock = root / "Cargo.lock"
        if not lock.is_file():
            return sorted(findings + ["missing Cargo.lock for dependency report"])
        packages = tomllib.loads(lock.read_text(encoding="utf-8"))["package"]
        direct = next(pkg for pkg in packages if pkg["name"] == "pi-aot")["dependencies"]
        for crate in _direct_crates(cargo.read_text(encoding="utf-8")):
            versions = [pkg["version"] for pkg in packages if pkg["name"] == crate
                        and (crate in direct or f"{crate} {pkg['version']}" in direct)]
            if len(versions) != 1 or f"| {crate} | {versions[0]} |" not in report:
                findings.append(f"dependency license report missing locked crate: {crate}")

    return sorted(set(findings))
