import hashlib
import shutil
from pathlib import Path

FIXTURES = Path(__file__).resolve().parent / "fixtures"
META_FILES = ("LICENSE", "README.md", "manifest.json", "provenance.json", "registration.json")


def content_digest(root: Path) -> str:
    root = Path(root)
    digest = hashlib.sha256()
    files = sorted(
        (path for path in root.rglob("*") if path.is_file()),
        key=lambda path: path.relative_to(root).as_posix(),
    )
    for path in files:
        relative = path.relative_to(root).as_posix().encode("utf-8")
        data = path.read_bytes()
        digest.update(str(len(relative)).encode("ascii") + b":" + relative + b":")
        digest.update(str(len(data)).encode("ascii") + b":" + data)
    return digest.hexdigest()


def materialize(root: Path) -> str:
    root = Path(root)
    if root.exists():
        if not root.is_dir() or any(root.iterdir()):
            raise FileExistsError(f"materialize target must be empty: {root}")
    else:
        root.mkdir(parents=True)

    tree = FIXTURES / "tree"
    for source in sorted(tree.rglob("*")):
        relative = source.relative_to(tree)
        target = root / relative
        if source.is_dir():
            target.mkdir(parents=True, exist_ok=True)
        elif source.is_file():
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, target)
            target.chmod(source.stat().st_mode & 0o777)
        else:
            raise ValueError(f"unsupported fixture entry: {source}")

    for name in META_FILES:
        source = FIXTURES / name
        target = root / name
        shutil.copyfile(source, target)
        target.chmod(source.stat().st_mode & 0o777)

    return content_digest(root)
