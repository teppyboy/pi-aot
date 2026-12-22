import platform
import re
import shlex
import subprocess
import sys
from pathlib import Path

TARGETS = (
    "linux-x64",
    "linux-arm64",
    "darwin-x64",
    "darwin-arm64",
    "windows-x64",
    "windows-arm64",
)
ALLOWED_PROGRAMS = frozenset({"cargo", "bun", "python3", "rustup"})
REQUIRED_COMMANDS = (
    "cargo fmt --check",
    "cargo clippy --locked --all-targets -- -D warnings",
    "cargo build --release --locked",
    "cargo test --locked",
    "bun test ./adapter",
    "python3 -m unittest discover -s tests -v",
)
PINNED_ACTION = re.compile(
    r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@(?:[0-9a-f]{40}|v?\d+\.\d+\.\d+(?:[-+][\w.-]+)?)$"
)
PUBLISH = re.compile(
    r"(?i)\bpublish\b|\bdeploy\b|upload-release|gh release create|twine upload|docker push"
)
SECRET = re.compile(r"(?i)\bsecrets\s*(?:\.|:)\s*[A-Za-z0-9_-]+|secrets\.\w+")
WRITE_PERMISSION = re.compile(
    r"(?i)contents\s*:\s*write|permissions\s*:\s*write-all"
)


def validate_workflow(text: str) -> list[str]:
    findings = []
    for match in re.finditer(r"uses:\s*(\S+)", text):
        ref = match.group(1).strip("\"'")
        if ref != "./.github/workflows/experimental.yml" and not PINNED_ACTION.match(ref):
            findings.append(f"unpinned action: {ref}")
    if "pull_request:" not in text:
        findings.append("missing pull_request trigger")
    if not re.search(r"(?m)^\s*contents:\s*read\s*$", text):
        findings.append("missing read-only permissions")
    if WRITE_PERMISSION.search(text):
        findings.append("write permissions are forbidden")
    if SECRET.search(text):
        findings.append("production secrets must not be used on pull requests")
    if PUBLISH.search(text):
        findings.append("publish step is forbidden in check workflow")
    for command in REQUIRED_COMMANDS:
        if command not in text:
            findings.append(f"missing check command: {command}")
    python = re.search(r"python-version:\s*[\"']?(\d+)\.(\d+)\.(\d+)", text)
    if python is None:
        findings.append("python version is not pinned")
    elif (int(python.group(1)), int(python.group(2))) < (3, 11):
        findings.append("python version must be at least 3.11")
    if not re.search(
        r"bun-version:\s*[\"']?\d+\.\d+\.\d+[A-Za-z0-9.+-]*", text
    ):
        findings.append("bun version is not pinned")
    if not re.search(
        r"rustup toolchain install\s+[\"']?\d+\.\d+\.\d+[\"']?", text
    ):
        findings.append("rust toolchain version is not pinned")
    if "matrix:" not in text:
        findings.append("missing native target matrix")
    for target in TARGETS:
        if not re.search(rf"(?m)^\s*-\s*target:\s*{re.escape(target)}\s*$", text):
            findings.append(f"missing native matrix target: {target}")
    if "ci/check.py --target" not in text:
        findings.append("missing native target validation step")
    return findings


def _indent(line: str) -> int:
    return len(line) - len(line.lstrip(" "))


def run_scripts(text: str, job: str) -> list[str]:
    lines = text.splitlines()
    start = None
    for index, line in enumerate(lines):
        if re.match(rf"^  {re.escape(job)}:\s*$", line):
            start = index
            break
    if start is None:
        return []
    end = len(lines)
    for index in range(start + 1, len(lines)):
        line = lines[index]
        if line.strip() and not line.lstrip().startswith("#") and _indent(line) <= 2:
            end = index
            break
    scripts = []
    index = start + 1
    while index < end:
        line = lines[index]
        match = re.match(r"^(\s*)(?:-\s+)?run:\s*(.*)$", line)
        if match is None:
            index += 1
            continue
        base = len(match.group(1))
        value = match.group(2).strip()
        if value in ("|", ">", "|-", ">-", ""):
            body = []
            cursor = index + 1
            while cursor < end:
                raw = lines[cursor]
                if raw.strip() and _indent(raw) <= base:
                    break
                body.append(raw)
                cursor += 1
            content = [row for row in body if row.strip()]
            if content:
                margin = min(_indent(row) for row in content)
                body = [row[margin:] if row.strip() else "" for row in body]
                scripts.append("\n".join(body) + "\n")
            index = cursor
        else:
            scripts.append(value + "\n")
            index += 1
    return scripts


def check(root: Path) -> int:
    root = Path(root)
    path = root / ".github" / "workflows" / "check.yml"
    if not path.is_file():
        print(f"missing workflow: {path}", file=sys.stderr)
        return 1
    text = path.read_text(encoding="utf-8")
    findings = validate_workflow(text)
    if findings:
        for finding in findings:
            print(finding, file=sys.stderr)
        return 1
    scripts = run_scripts(text, "check")
    if not scripts:
        print("no check job commands found", file=sys.stderr)
        return 1
    for script in scripts:
        for command in script.splitlines():
            if not command.strip() or command.lstrip().startswith("#"):
                continue
            argv = shlex.split(command)
            # CI provisions its runner; local checks must not install or switch toolchains.
            if argv and argv[0] == "rustup":
                continue
            if not argv or argv[0] not in ALLOWED_PROGRAMS:
                print(f"unsupported check command: {command}", file=sys.stderr)
                return 1
            proc = subprocess.run(argv, cwd=root)
            if proc.returncode != 0:
                return proc.returncode if proc.returncode > 0 else 1
    return 0


def current_target() -> str | None:
    system = platform.system().lower()
    machine = platform.machine().lower()
    return {
        ("linux", "x86_64"): "linux-x64",
        ("linux", "aarch64"): "linux-arm64",
        ("linux", "arm64"): "linux-arm64",
        ("darwin", "x86_64"): "darwin-x64",
        ("darwin", "arm64"): "darwin-arm64",
        ("windows", "amd64"): "windows-x64",
        ("windows", "x86_64"): "windows-x64",
        ("windows", "arm64"): "windows-arm64",
    }.get((system, machine))


def check_target(expected: str) -> int:
    actual = current_target()
    if actual != expected:
        print(
            f"UNSUPPORTED target {expected}: native host is {actual or 'unknown'}; "
            "not counted as a pass",
            flush=True,
        )
        return 1
    print(f"native target {expected} verified", flush=True)
    return 0


def main(argv: list[str]) -> int:
    if len(argv) == 2 and argv[0] == "--target":
        return check_target(argv[1])
    if argv:
        print("usage: python3 ci/check.py [--target TARGET]", file=sys.stderr)
        return 2
    return check(Path(__file__).resolve().parents[1])


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
