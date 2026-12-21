import re
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

GUIDES = ("README.md", "AGENTS.md", "CONTRIBUTING.md", "SECURITY.md")
ROOT_FILES = {
    "LICENSE",
    "Cargo.toml",
    "Cargo.lock",
    "README.md",
    "AGENTS.md",
    "CONTRIBUTING.md",
    "SECURITY.md",
}
REPO_PREFIXES = (
    "adapter/",
    "benchmark/",
    "contracts/",
    "docs/",
    "release/",
    "results-bolt/",
    "scheduler/",
    "src/",
    "systemd/",
    "tests/",
)
REQUIRED_SECTIONS = {
    "README.md": (
        "Install routes",
        "Profile setup",
        "CLI",
        "Trust",
        "Consent",
        "Recovery",
        "Legacy snapshot isolation",
        "Unsupported targets",
        "Uninstall",
        "Release gates",
    ),
    "AGENTS.md": ("Ownership boundaries",),
    "CONTRIBUTING.md": ("Contributor commands", "Adapter upgrade workflow"),
    "SECURITY.md": ("Trust boundaries",),
}
REQUIRED_COMMANDS = (
    "cargo fmt --check",
    "cargo clippy --locked --all-targets -- -D warnings",
    "cargo test --locked",
    "cargo build --release --locked",
    "bun test ./adapter",
    "python3 -m unittest discover -s tests -v",
)
OWNERSHIP_TERMS = ("installed pi", "historical", "private", "synthetic")


def _strip_fences(text):
    kept = []
    fenced = False
    for line in text.splitlines():
        if line.lstrip().startswith("```"):
            fenced = not fenced
            kept.append("")
            continue
        kept.append("" if fenced else line)
    return "\n".join(kept)


def repo_paths(text):
    body = _strip_fences(text)
    found = set()
    for link in re.findall(r"\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)", body):
        if re.match(r"^[a-z][a-z0-9+.-]*:", link, re.IGNORECASE) or link.startswith("#"):
            continue
        rel = link.split("#", 1)[0].split("?", 1)[0]
        if rel and not rel.startswith("/"):
            found.add(rel)
    for token in re.findall(r"`([^`\n]+)`", body):
        token = token.strip()
        if " " in token or token.startswith("/"):
            continue
        if token in ROOT_FILES or any(token.startswith(prefix) for prefix in REPO_PREFIXES):
            found.add(token)
    return sorted(found)


def _sections(text):
    sections = {}
    current = None
    for line in text.splitlines():
        if line.startswith("## "):
            current = line[3:].strip()
            sections[current] = []
        elif current is not None:
            sections[current].append(line)
    return {name: "\n".join(lines).strip() for name, lines in sections.items()}


def check_docs(root):
    findings = []
    texts = {}
    for name in GUIDES:
        path = root / name
        if not path.is_file():
            findings.append(f"missing guide: {name}")
            continue
        text = path.read_text(encoding="utf-8")
        if not text.strip():
            findings.append(f"empty guide: {name}")
            continue
        texts[name] = text
        if re.search(r"/(?:home|Users)/|[A-Za-z]:[\\/]Users[\\/]", text):
            findings.append(f"{name}: private absolute path in guide")
        for rel in repo_paths(text):
            if not (root / rel).exists():
                findings.append(f"{name}: missing referenced path: {rel}")
    for name, headings in REQUIRED_SECTIONS.items():
        text = texts.get(name)
        if text is None:
            continue
        sections = _sections(text)
        for heading in headings:
            if not sections.get(heading):
                findings.append(f"{name}: missing section: {heading}")
    agents = texts.get("AGENTS.md", "").lower()
    if agents:
        for term in OWNERSHIP_TERMS:
            if term not in agents:
                findings.append(f"AGENTS.md: ownership policy missing {term}")
    contributing = texts.get("CONTRIBUTING.md", "")
    for command in REQUIRED_COMMANDS:
        if command not in contributing:
            findings.append(f"CONTRIBUTING.md: missing contributor command: {command}")
    return findings


class GuidesContractTests(unittest.TestCase):
    def _copy_root(self, tmp):
        root = Path(tmp)
        for name in GUIDES:
            (root / name).write_text((ROOT / name).read_text(encoding="utf-8"), encoding="utf-8")
        for name in GUIDES:
            for rel in repo_paths((root / name).read_text(encoding="utf-8")):
                target = root / rel
                if target.exists():
                    continue
                if (ROOT / rel).is_dir():
                    target.mkdir(parents=True, exist_ok=True)
                else:
                    target.parent.mkdir(parents=True, exist_ok=True)
                    target.write_text("fixture\n", encoding="utf-8")
        return root

    def test_links(self):
        self.assertEqual(check_docs(ROOT), [])
        with tempfile.TemporaryDirectory() as tmp:
            root = self._copy_root(tmp)
            self.assertEqual(check_docs(root), [])
            fixture = root / "tests" / "fixtures" / "managed" / "launcher.sh"
            fixture.unlink()
            findings = check_docs(root)
            self.assertTrue(
                any("tests/fixtures/managed/launcher.sh" in item for item in findings),
                findings,
            )
        with tempfile.TemporaryDirectory() as tmp:
            root = self._copy_root(tmp)
            agents = root / "AGENTS.md"
            text = agents.read_text(encoding="utf-8")
            start = text.index("## Ownership boundaries")
            end = text.find("\n## ", start + 3)
            agents.write_text(text[:start] + (text[end:] if end != -1 else ""), encoding="utf-8")
            findings = check_docs(root)
            self.assertTrue(
                any("AGENTS.md" in item and "ownership" in item for item in findings),
                findings,
            )
        with tempfile.TemporaryDirectory() as tmp:
            root = self._copy_root(tmp)
            contributing = root / "CONTRIBUTING.md"
            text = contributing.read_text(encoding="utf-8")
            contributing.write_text(text.replace("cargo test --locked", "cargo test"), encoding="utf-8")
            findings = check_docs(root)
            self.assertTrue(
                any("contributor command: cargo test --locked" in item for item in findings),
                findings,
            )


if __name__ == "__main__":
    unittest.main()
