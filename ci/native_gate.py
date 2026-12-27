"""Run the shipped manager on an ephemeral native host; never grant qualification."""
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

from ci.check import TARGETS, current_target
from ci.install_check import install
from ci.lifecycle import verify_lifecycle
from ci.managed import local_act, provision, require_disposable, validate
from ci.native_session import verify_session
from release.host_check import inspect_archive


def _read(path):
    try:
        return json.loads(path.read_bytes())
    except (OSError, ValueError) as exc:
        raise ValueError(f'Cannot read native evidence: {path.name}') from exc


def collect(root, revision):
    if not re.fullmatch('[a-f0-9]{40}', revision):
        raise ValueError('invalid build revision')
    pi = _read(root / 'tested-linux-x64/pi.json')
    validate(pi)
    digests = {}
    for target in TARGETS:
        folder = root / ('tested-' + target)
        archive = folder / f'pi-aot-{target}.zip'
        with archive.open('rb') as stream:
            digest = hashlib.file_digest(stream, 'sha256').hexdigest()
        if _read(folder / 'pi.json') != pi:
            raise ValueError(f'{target}: Pi package mismatch')
        receipt = _read(folder / 'receipt.json')
        if receipt != {'revision': revision, 'target': target, 'sha256': digest}:
            raise ValueError(f'{target}: missing or mismatched native test receipt')
        if archive.with_suffix('.zip.sha256').read_text() != f'{digest}  {archive.name}\n':
            raise ValueError(f'{target}: incorrect checksum file')
        digests[target] = digest
    return digests


def setup(manager, root, env, *, local):
    token = '' if local else os.environ.get('PI_AOT_CI_TOKEN', '')
    child = dict(env, PI_AOT_CI_TOKEN_STDIN='1') if token else env
    subprocess.run([manager, 'setup'], cwd=root, env=child, check=True, timeout=900,
                   input=token.encode())


def run():
    require_disposable(os.environ)
    local = local_act(os.environ)
    target = os.environ['TARGET']
    if current_target() != target or target not in TARGETS:
        raise RuntimeError('incorrect native runner')
    temp = Path(os.environ['RUNNER_TEMP']).resolve()
    out = temp / 'candidate'
    dist = out / 'checkout/dist'
    archive = dist / f'pi-aot-{target}.zip'
    digest = _read(out / 'evidence.json')['artifact']['sha256']
    if inspect_archive(archive, digest) != target:
        raise RuntimeError('incorrect candidate')
    with tempfile.TemporaryDirectory(dir=temp, prefix='native ') as workspace:
        root = Path(workspace)
        home, agent = root / 'home', root / 'agent'
        home.mkdir()
        agent.mkdir()
        keys = ('ACT', 'PI_AOT_ACT_LOCAL', 'PATH', 'SYSTEMROOT', 'COMSPEC', 'PATHEXT', 'WINDIR', 'PROCESSOR_ARCHITECTURE',
                'PROCESSOR_ARCHITEW6432', 'PROGRAMFILES', 'PROGRAMDATA', 'PSMODULEPATH',
                'LANG', 'XDG_RUNTIME_DIR', 'DBUS_SESSION_BUS_ADDRESS', 'GITHUB_ACTIONS', 'RUNNER_ENVIRONMENT')
        env = {k: os.environ[k] for k in keys if k in os.environ}
        env.update(HOME=str(home), USERPROFILE=str(home), LOCALAPPDATA=str(home / 'Local'),
                   APPDATA=str(home / 'Roaming'), TMP=str(root), TEMP=str(root), TMPDIR=str(root),
                   PI_CODING_AGENT_DIR=str(agent), PI_AOT_HOME=str(root / 'state'),
                   PI_SKIP_VERSION_CHECK='1', PYTHONUTF8='1', GIT_TERMINAL_PROMPT='0')
        if local:
            env['XDG_RUNTIME_DIR'] = str(root / 'runtime')
            (root / 'runtime').mkdir(mode=0o700)
            # Docker has no user bus. Verify the units and enable them offline only.
            tools = root / 'offline'
            tools.mkdir()
            systemctl = tools / 'systemctl'
            systemctl.write_text('''#!/bin/sh
set -eu
case "$*" in
    "--user daemon-reload")
        cd "$HOME/.config/systemd/user"
        exec systemd-analyze --user verify ./pi-aot-daily.service ./pi-aot-daily.timer ;;
    "--user enable --now pi-aot-daily.timer"|"--user disable --now pi-aot-daily.timer")
        exec /usr/bin/systemctl --user --no-reload "$2" "$4" ;;
    *) exit 1 ;;
esac
''')
            systemctl.chmod(0o700)
            env['PATH'] = str(tools) + os.pathsep + env['PATH']
        elif sys.platform == 'linux':
            # The already-running systemd user manager must see the same unit directory.
            env['XDG_CONFIG_HOME'] = str(Path.home() / '.config')
        print('Provision Pi and bootstrap candidate', flush=True)
        pi = _read(temp / 'adapter/pi.json')
        official = provision(root / 'managed', env, pi)
        manager = install(archive, digest, root / 'bootstrap', env)
        print('Check setup help and first activation', flush=True)
        help_text = subprocess.check_output([manager, 'setup', '--help'], cwd=root, env=env, timeout=15)
        state = Path(env['PI_AOT_HOME'])
        if b'Usage:' not in help_text or state.exists():
            raise RuntimeError('setup help performed work or returned no usage')
        setup(manager, root, env, local=local)
        active, = (state / 'profiles').glob('*/active.json')
        if not _read(active)['current'] or not (state / 'scheduler/ownership.json').is_file():
            raise RuntimeError('setup did not activate Pi or register the scheduler')
        print('Check 25 extensions, RPC, streaming and tool execution', flush=True)
        verify_session(manager, official, agent, env, root / 'session')
        print('Check package updates, rollback, rebuild, shim PATH and uninstall', flush=True)
        verify_lifecycle(manager, official, agent, env, root / 'lifecycle')
    if local:
        print('Local act only: no release receipt')
        return
    (dist / 'pi.json').write_text(json.dumps(pi))
    (dist / 'receipt.json').write_text(json.dumps({
        'revision': os.environ['GITHUB_SHA'], 'target': target, 'sha256': digest}))


if __name__ == '__main__':
    run()
