import hashlib
import json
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


def _metrics(root: Path) -> None:
    expressions = {
        'min': 'Math.min(...samples)',
        'max': 'Math.max(...samples)',
        'mean': 'samples.reduce((sum, n) => sum + n, 0) / samples.length',
        'median': '[...samples].sort((a, b) => a - b)[Math.floor(samples.length / 2)]',
        'range': 'Math.max(...samples) - Math.min(...samples)',
    }
    paths = [root / name for name in (
        'manifest.json', 'provenance.json', 'agent/settings.json')]
    catalog, origins, config = [json.loads(p.read_bytes()) for p in paths]
    for metric in ('latency', 'memory', 'traffic', 'queue'):
        for operation, expression in expressions.items():
            name = f'{metric}_{operation}'
            spec = f'./extensions/{name}.ts'
            source = root / 'agent' / spec
            source.write_bytes(f'''import data from "../metrics/{metric}.json";
import {{ report }} from "../metrics/report.ts";

export default function {name}(pi: Parameters<typeof report>[0]) {{
  const {{ samples, unit }} = data;
  report(pi, "{name}", {expression}, unit);
}}
'''.encode())
            config['extensions'].append(spec)
            record = {'id': name, 'source': 'original', 'license': 'MIT', 'version': '1.0.0',
                      'path': source.relative_to(root).as_posix()}
            origins['sources'].append(record)
            catalog['loose'].append(dict(record, kind='loose', name=name, spec=spec,
                                         resources=[f'../metrics/{metric}.json']))
    for path, data in zip(paths, (catalog, origins, config), strict=True):
        path.write_bytes((json.dumps(data, indent=2) + '\n').encode())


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

    _metrics(root)
    return content_digest(root)
