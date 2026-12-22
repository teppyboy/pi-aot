"""Provision a disposable managed Pi for opt-in GitHub-hosted CI only."""

import base64
import hashlib
import json
import os
import re
import shutil
import subprocess
from contextlib import contextmanager
from http.client import HTTPSConnection
from pathlib import Path

PACKAGE = '@earendil-works/pi-coding-agent'
REGISTRY = 'https://registry.npmjs.org'


@contextmanager
def _fetch(path):
    connection = HTTPSConnection('registry.npmjs.org', timeout=60)
    try:
        connection.request('GET', path)
        with connection.getresponse() as response:
            if response.status != 200:
                raise RuntimeError(f'npm returned HTTP {response.status}')
            yield response
    finally:
        connection.close()


def validate(metadata):
    try:
        version = metadata['version']
        dist = metadata['dist']
        if (metadata['name'] != PACKAGE or not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', version)
                or dist['tarball'] != f'{REGISTRY}/{PACKAGE}/-/pi-coding-agent-{version}.tgz'
                or not re.fullmatch(r'sha512-[A-Za-z0-9+/]{86}==', dist['integrity'])):
            raise ValueError('unexpected npm Pi metadata')
        return version, dist['tarball'], base64.b64decode(dist['integrity'][7:], validate=True)
    except (KeyError, TypeError) as exc:
        raise ValueError('invalid npm Pi metadata') from exc


def latest():
    with _fetch('/@earendil-works%2fpi-coding-agent/latest') as response:
        try:
            metadata = json.load(response)
        except ValueError as exc:
            raise ValueError('invalid npm response') from exc
    version, url, digest = validate(metadata)
    print(f'Testing {PACKAGE}@latest: {version}')
    return {'name': PACKAGE, 'version': version, 'dist': {
        'tarball': url, 'integrity': 'sha512-' + base64.b64encode(digest).decode()}}


UNIX = '''#!/bin/sh
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
install=../install
PI_MANAGED_INSTALL_ROOT=$(CDPATH= cd -- "$here/$install" && pwd)
export PI_MANAGED_INSTALL_ROOT
IFS= read -r version < "$PI_MANAGED_INSTALL_ROOT/current-version"
case "$version" in ''|.|..|*[!0-9a-zA-Z._+-]*) exit 1;; esac
exec "$PI_MANAGED_INSTALL_ROOT/releases/$version/node_modules/.bin/pi" "$@"
'''

WINDOWS = '''const fs = require('node:fs');
const path = require('node:path');
const root = path.resolve(__dirname, '../install');
const version = fs.readFileSync(path.join(root, 'current-version'), 'utf8').trim();
if (!/^[0-9A-Za-z._+-]+$/.test(version) || version === '.' || version === '..') process.exit(1);
const pkg = path.join(root, 'releases', version, 'node_modules/@earendil-works/pi-coding-agent');
const {bin} = JSON.parse(fs.readFileSync(path.join(pkg, 'package.json'), 'utf8'));
const cli = path.resolve(pkg, typeof bin === 'string' ? bin : bin.pi);
const relative = path.relative(pkg, cli);
if (relative.startsWith('..') || path.isAbsolute(relative) || !fs.statSync(cli).isFile()) process.exit(1);
process.env.PI_MANAGED_INSTALL_ROOT = root;
const child = require('node:child_process').spawnSync(process.execPath, [cli, ...process.argv.slice(2)], {stdio: 'inherit'});
if (child.error) throw child.error;
process.exit(child.status ?? 1);
'''


def local_act(env):
    return (env.get('ACT') == 'true' and env.get('PI_AOT_ACT_LOCAL') == '1'
            and Path('/.dockerenv').is_file() and not Path('/var/run/docker.sock').exists())


def require_disposable(env):
    if env.get('GITHUB_ACTIONS') != 'true' or not (
        env.get('RUNNER_ENVIRONMENT') == 'github-hosted' or local_act(env)
    ):
        raise RuntimeError('requires a disposable GitHub-hosted runner or isolated act container')


def provision(root: Path, env: dict[str, str], metadata: dict) -> Path:
    require_disposable(os.environ)
    if not root.is_absolute() or root.is_symlink():
        raise ValueError('expected an absolute private directory')
    root.mkdir(mode=0o700, exist_ok=True)
    if any(root.iterdir()) or (os.name != 'nt' and root.stat().st_mode & 0o077):
        raise ValueError('expected an empty private directory')

    install = root / 'install'
    version, url, digest = validate(metadata)
    release = install / 'releases' / version
    release.mkdir(parents=True)
    archive = root / 'pi.tgz'
    with _fetch(url.removeprefix(REGISTRY)) as response, archive.open('wb') as out:
        shutil.copyfileobj(response, out)
    with archive.open('rb') as stream:
        if hashlib.file_digest(stream, 'sha512').digest() != digest:
            raise ValueError('Pi archive integrity mismatch')

    windows = os.name == 'nt'
    npm = 'npm.cmd' if windows else 'npm'
    subprocess.run([npm, 'install', '--ignore-scripts', '--no-audit', '--no-fund', '--prefix',
                    str(release), '--cache', str(root / 'cache'), str(archive)],
                   cwd=release, env=env, check=True, timeout=600)
    name = 'pi.cmd' if windows else 'pi'
    shim = release / 'node_modules/.bin' / name
    try:
        executable = os.access(shim, os.X_OK)
    except OSError as exc:
        raise ValueError('cannot inspect npm Pi shim') from exc
    if not shim.is_file() or not executable:
        raise ValueError('missing native npm Pi shim')
    wrapper = root / 'bin' / name
    wrapper.parent.mkdir()
    if windows:
        wrapper.with_name('pi-launcher.js').write_text(WINDOWS, encoding='utf-8')
        wrapper.write_text('@node "%~dp0pi-launcher.js" %*\n', encoding='ascii')
    else:
        wrapper.write_text(UNIX, encoding='ascii')
        wrapper.chmod(0o700)
    (install / 'current-version').write_text(version + '\n', encoding='ascii')
    marker = {'kind': 'pi-managed-install', 'schemaVersion': 1, 'layout': 'releases-v1',
              'entrypoint': {'type': 'script', 'path': str(wrapper)}}
    (install / 'managed-install.json').write_text(json.dumps(marker), encoding='utf-8')
    path = str(wrapper.parent) + os.pathsep + env['PATH']
    result = subprocess.run([str(wrapper), '--version'], cwd=root, env={**env, 'PATH': path},
                            check=True, stdout=subprocess.PIPE, text=True, timeout=60)
    if result.stdout.strip() != version:
        raise ValueError('unexpected managed Pi version')
    env['PATH'] = path
    return wrapper
