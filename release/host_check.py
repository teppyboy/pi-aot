"""Check the supplied standalone ZIP on its target host without running it."""

import argparse
import hashlib
import sys
import zipfile
from pathlib import Path

if __name__ == '__main__':
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from ci.check import current_target
from release.evidence import assemble
from release.package import _exe_name, _validate_binary
from release.qualify import qualify


def inspect_archive(path: Path, expected: str) -> str:
    target = current_target()
    if not target or path.name != f'pi-aot-{target}.zip':
        raise ValueError(f'expected standalone ZIP for native host {target or "unknown"}')
    with path.open('rb') as stream:
        if hashlib.file_digest(stream, 'sha256').hexdigest() != expected:
            raise ValueError('archive digest does not match trusted SHA-256')
        stream.seek(0)
        with zipfile.ZipFile(stream) as archive:
            exe = _exe_name(target)
            names = [exe, 'adapter/main.js', 'LICENSE', 'THIRD-PARTY-NOTICES.txt']
            if sorted(archive.namelist()) != sorted(names) or any(
                not 0 < item.file_size <= 256 * 1024**2 for item in archive.infolist()
            ):
                raise ValueError('invalid standalone archive layout or size')
            _validate_binary(archive.read(exe), target)
            if archive.testzip():
                raise ValueError('corrupt archive member')
    return target


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('archive', type=Path)
    parser.add_argument('sha256', help='independently trusted archive SHA-256')
    parser.add_argument('--evidence', type=Path, help='completed private run directory')
    args = parser.parse_args()
    try:
        target = inspect_archive(args.archive, args.sha256)
        if args.evidence is None:
            print(f'{target}: archive preflight passed; NOT qualification')
            return 0
        record = assemble(args.evidence)
        if record['target'] != target or record['artifact']['sha256'] != args.sha256 or not qualify(record):
            raise ValueError('qualification evidence does not match this host and ZIP')
    except (OSError, ValueError, zipfile.BadZipFile, RuntimeError) as exc:
        print(f'host check failed: {exc}', file=sys.stderr)
        return 1
    print(f'{target}: qualification evidence verified for {args.sha256}')
    return 0


if __name__ == '__main__':
    sys.exit(main())
