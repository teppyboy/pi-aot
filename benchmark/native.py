"""Prepare a candidate release in a private, disposable Linux x64 workspace.

The operator supplies trusted independent archive and Bun executable digests,
a trusted Node executable and an immutable disposable managed Pi install root.
The archive must come from this checkout's build (adapter version follows Cargo).
Checksums bind bytes to those inputs, not to a publisher. Never use a live install.
"""

import hashlib
import json
import os
import platform
import re
import stat
import subprocess
import tomllib
import zipfile
from pathlib import Path

_FILES = {'pi-aot', 'adapter/main.js', 'LICENSE', 'THIRD-PARTY-NOTICES.txt'}
_PATHS = {'archive', 'node', 'upstream', 'compiler'}
_PACKAGE = '@earendil-works/pi-coding-agent'


def _object(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError('duplicate JSON field')
    return obj


def _read_json(path):
    try:
        return json.loads(path.read_bytes(), object_pairs_hook=_object)
    except (OSError, ValueError) as exc:
        raise ValueError('unreadable native configuration or Pi metadata') from exc


def _check_elf(header):
    if (len(header) < 64 or not header.startswith(b'\x7fELF\x02\x01\x01')
            or header[16:20] not in (b'\x02\x00\x3e\x00', b'\x03\x00\x3e\x00')):
        raise ValueError('expected x86-64 ELF executable')


def valid_version(value):
    return isinstance(value, str) and re.fullmatch(r'(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}', value) is not None


def _required(path):
    if path.resolve() != path or not path.is_file() or not path.stat().st_size:
        raise ValueError('missing or linked managed Pi input')


def managed_package(install):
    marker = install / 'current-version'
    _required(marker)
    version = marker.read_text(encoding='ascii').strip()
    if not valid_version(version):
        raise ValueError('invalid managed Pi version')
    package = install / 'releases' / version / 'node_modules' / _PACKAGE
    manifest = package / 'package.json'
    _required(manifest)
    info = _read_json(manifest)
    if not isinstance(info, dict) or info.get('name') != _PACKAGE or info.get('version') != version:
        raise ValueError('managed Pi package does not match current-version')
    return version, package


def _managed(install):
    version, package = managed_package(install)
    for path in (package / 'dist/bundle/cli.js', package / 'dist/bun/cli.js'):
        _required(path)
    return version


def _unpack(archive, digest, stage):
    with archive.open('rb') as stream:
        if hashlib.file_digest(stream, 'sha256').hexdigest() != digest:
            raise ValueError('archive checksum mismatch')
        with zipfile.ZipFile(stream) as bundle:
            if sorted(bundle.namelist()) != sorted(_FILES) or any(
                stat.S_IFMT(item.external_attr >> 16) not in (0, stat.S_IFREG)
                or item.orig_filename != item.filename or item.flag_bits & 1
                or not 0 < item.file_size <= 256 * 1024 * 1024
                for item in bundle.infolist()
            ):
                raise ValueError('unsafe standalone archive')
            for name in sorted(_FILES):
                data = bundle.read(name)
                if name == 'pi-aot':
                    _check_elf(data)
                (stage / name).write_bytes(data)
    (stage / 'pi-aot').chmod(0o700)


def prepare(config: Path, root: Path) -> dict:
    if platform.system() != 'Linux' or platform.machine() != 'x86_64':
        raise ValueError('native qualification requires Linux x64')
    inputs = _read_json(config)
    if (not isinstance(inputs, dict) or inputs.keys() != _PATHS | {'sha256', 'compilerSha256'}
            or not all(isinstance(value, str) for value in inputs.values())):
        raise ValueError('invalid native configuration')
    paths = {key: Path(inputs[key]) for key in _PATHS}
    for key, path in paths.items():
        if not path.is_absolute() or path.resolve() != path:
            raise ValueError(f'expected absolute unlinked {key} path')
        if key != 'upstream' and not path.is_file():
            raise ValueError(f'expected regular {key} file')
    pi = _managed(paths['upstream'])
    for key in ('node', 'compiler'):
        try:
            if not os.access(paths[key], os.X_OK):
                raise ValueError(f'{key} is not executable')
            with paths[key].open('rb') as stream:
                _check_elf(stream.read(64))
                if key == 'compiler':
                    stream.seek(0)
                    if hashlib.file_digest(stream, 'sha256').hexdigest() != inputs['compilerSha256']:
                        raise ValueError('compiler checksum mismatch')
        except OSError as exc:
            raise ValueError(f'unreadable {key}') from exc

    stage = root.resolve() / 'native'
    stage.mkdir(mode=0o700, parents=True)
    (stage / 'adapter').mkdir()
    try:
        _unpack(paths['archive'], inputs['sha256'], stage)
    except zipfile.BadZipFile as exc:
        raise ValueError('invalid standalone archive') from exc

    def probe(key, *args):
        result = subprocess.run([paths[key], *args], cwd=stage, env={'HOME': str(stage)},
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=15)
        if result.returncode:
            raise ValueError(f'{key} probe failed')
        return result.stdout.decode().strip()

    if not re.fullmatch(r'v\d+\.\d+\.\d+', probe('node', '--version')):
        raise ValueError('expected Node version')
    revision = probe('compiler', '--revision')
    if not re.fullmatch(r'\d+\.\d+\.\d+-canary\.\d+\+[0-9a-f]+', revision):
        raise ValueError('expected Bun Canary revision')
    cargo = Path(__file__).resolve().parents[1] / 'Cargo.toml'
    version = tomllib.loads(cargo.read_text())['package']['version']
    return {
        'launcher': str(stage / 'pi-aot'), 'node': inputs['node'], 'upstream': inputs['upstream'],
        'compiler': inputs['compiler'], 'compilerSha256': inputs['compilerSha256'],
        'pi': pi, 'artifact': inputs['sha256'], 'bun': revision, 'adapter': version,
    }
