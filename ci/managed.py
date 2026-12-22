"""Provision a disposable managed Pi for opt-in GitHub-hosted CI only."""

import base64
import hashlib
import json
import os
import shutil
import subprocess
from pathlib import Path
from urllib.request import urlopen

VERSION = '1.10.0'
URL = f'https://registry.npmjs.org/@earendil-works/pi-coding-agent/-/pi-coding-agent-{VERSION}.tgz'
# dist.integrity from the official npm version record, checked before npm sees the archive.
SHA512 = b'9300XHCA+1ZeRH8QeDhA2JVKhDhRAtyUZ5/goIzDMy0dfmNH+K4/wtLZczrSy10KyULW3c2a6E8XLmHqr6rArg=='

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


def provision(root: Path, env: dict[str, str]) -> Path:
    if os.getenv('GITHUB_ACTIONS') != 'true' or os.getenv('RUNNER_ENVIRONMENT') != 'github-hosted':
        raise RuntimeError('managed Pi requires a GitHub-hosted runner')
    if not root.is_absolute() or root.is_symlink():
        raise ValueError('expected an absolute private directory')
    root.mkdir(mode=0o700, exist_ok=True)
    if any(root.iterdir()) or (os.name != 'nt' and root.stat().st_mode & 0o077):
        raise ValueError('expected an empty private directory')

    install = root / 'install'
    release = install / 'releases' / VERSION
    release.mkdir(parents=True)
    archive = root / 'pi.tgz'
    with urlopen(URL, timeout=60) as response, archive.open('wb') as out:
        shutil.copyfileobj(response, out)
    with archive.open('rb') as stream:
        if hashlib.file_digest(stream, 'sha512').digest() != base64.b64decode(SHA512):
            raise ValueError('Pi archive integrity mismatch')

    windows = os.name == 'nt'
    npm = 'npm.cmd' if windows else 'npm'
    subprocess.run([npm, 'install', '--ignore-scripts', '--no-audit', '--no-fund', '--prefix',
                    str(release), '--cache', str(root / 'cache'), str(archive)],
                   cwd=release, env=env, check=True, timeout=600)
    name = 'pi.cmd' if windows else 'pi'
    shim = release / 'node_modules/.bin' / name
    if not shim.is_file() or not os.access(shim, os.X_OK):
        raise ValueError('missing native npm Pi shim')
    wrapper = root / 'bin' / name
    wrapper.parent.mkdir()
    if windows:
        wrapper.with_name('pi-launcher.js').write_text(WINDOWS, encoding='utf-8')
        wrapper.write_text('@node "%~dp0pi-launcher.js" %*\n', encoding='ascii')
    else:
        wrapper.write_text(UNIX, encoding='ascii')
        wrapper.chmod(0o700)
    (install / 'current-version').write_text(VERSION + '\n', encoding='ascii')
    marker = {'kind': 'pi-managed-install', 'schemaVersion': 1, 'layout': 'releases-v1',
              'entrypoint': {'type': 'script', 'path': str(wrapper)}}
    (install / 'managed-install.json').write_text(json.dumps(marker), encoding='utf-8')
    path = str(wrapper.parent) + os.pathsep + env['PATH']
    result = subprocess.run([str(wrapper), '--version'], cwd=root, env={**env, 'PATH': path},
                            check=True, stdout=subprocess.PIPE, text=True, timeout=60)
    if result.stdout.strip() != VERSION:
        raise ValueError('unexpected managed Pi version')
    env['PATH'] = path
    return wrapper
