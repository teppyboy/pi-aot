"""Destructive final checks for a disposable hosted qualification profile."""

import json
import subprocess
import sys
from pathlib import Path

from ci.managed import local_act, require_disposable
from ci.native_session import rebuild


def _scheduled(run):
    if sys.platform == 'linux':
        listing = run('systemctl', '--user', 'list-units', '--type=timer',
                      '--state=active', '--plain', '--no-legend', '--no-pager')
        files = run('systemctl', '--user', 'list-unit-files', '--type=timer',
                    '--no-legend', '--no-pager')
        timer = 'pi-aot-daily.timer'
        if (timer in listing.split()) != (timer in files.split()):
            raise RuntimeError('incomplete scheduler registration or cleanup')
        return timer in listing.split()
    if sys.platform == 'darwin':
        return 'dev.pi-aot.daily' in run('launchctl', 'list').split()
    if sys.platform == 'win32':
        query = "Get-ScheduledTask -TaskPath '\\' -ErrorAction Stop | Select-Object -ExpandProperty TaskName"
        return 'pi-aot-daily' in run('powershell.exe', '-NoProfile', '-Command', query).splitlines()
    raise RuntimeError('unsupported scheduler')


def verify_lifecycle(manager: Path, official: Path, agent: Path, env: dict, root: Path):
    require_disposable(env)
    if agent != Path(env['PI_CODING_AGENT_DIR']) or not agent.is_absolute():
        raise RuntimeError('unexpected agent directory')
    root.mkdir(parents=True, exist_ok=True)
    state = Path(env['PI_AOT_HOME'])
    active, = (state / 'profiles').glob('*/active.json')
    settings = agent / 'settings.json'
    original = official.read_bytes()

    # Pi parses a hosted source; Git can only fetch from this local fixture.
    source = 'git:fixture.invalid/ci/prompts'
    repo = root / 'ci/prompts.git'
    git_env = dict(env, GIT_ALLOW_PROTOCOL='file', GIT_TERMINAL_PROMPT='0',
                   GIT_CONFIG_COUNT='1', GIT_CONFIG_VALUE_0='https://fixture.invalid/',
                   GIT_CONFIG_KEY_0=f'url.{root.as_uri()}/.insteadOf')

    def run(*args):
        return subprocess.run(list(args), cwd=root, env=git_env, check=True, timeout=900,
                              stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                              text=True, encoding='utf-8', errors='replace').stdout

    def commit(version):
        prompt.write_text(version + '\n', encoding='utf-8')
        run('git', '-C', repo, 'add', 'prompts/lifecycle.md')
        run('git', '-C', repo, '-c', 'user.name=Fixture', '-c', 'user.email=ci@example.invalid',
            'commit', '-m', version)

    def read_active():
        try:
            return json.loads(active.read_text(encoding='utf-8'))
        except (OSError, ValueError) as exc:
            raise RuntimeError('cannot read active profile') from exc

    def ready(stage):
        status = run(manager, 'status')
        current = read_active()['current']
        if not current or 'recovery: none' not in status.splitlines():
            raise RuntimeError(f'{stage}: missing active generation or validation pending')
        return current

    def scheduled():
        if local_act(env):
            unit = Path(env['HOME']) / '.config/systemd/user/pi-aot-daily.timer'
            link = unit.parent / 'timers.target.wants' / unit.name
            if unit.exists() != link.is_symlink():
                raise RuntimeError('incomplete offline timer registration')
            return link.is_symlink() and link.resolve(strict=True) == unit
        return _scheduled(run)

    if not scheduled():
        raise RuntimeError('scheduler registration missing')
    ready('initial profile')
    run('git', 'init', '-b', 'main', repo)
    prompt = repo / 'prompts/lifecycle.md'
    prompt.parent.mkdir(parents=True)
    commit('first')
    run(manager, 'run', '--', 'install', source)
    clones = list((agent / 'git').rglob('prompts/lifecycle.md'))
    if len(clones) != 1 or clones[0].read_text(encoding='utf-8') != 'first\n':
        raise RuntimeError('Pi did not install the fixture')
    commit('second')
    run(manager, 'run', '--', 'update', '--extension', source)
    if clones[0].read_text(encoding='utf-8') != 'second\n':
        raise RuntimeError('Pi did not update the fixture')
    run(manager, 'run', '--', 'remove', source)
    if clones[0].exists():
        raise RuntimeError('Pi did not remove the fixture')

    expected = ready('after package removal')
    result = run(manager, 'rollback').strip()
    record = read_active()
    if record['current'] is None:
        if not result.endswith('using official Pi'):
            raise RuntimeError('rollback did not select official Pi')
    elif record['previous'] != expected or result != f"rolled back to generation {record['current']}":
        raise RuntimeError('rollback did not restore the previous generation')
    rebuild(manager, root, git_env, require_prompt=False)
    ready('rebuild')

    saved = settings.read_bytes()
    run(manager, 'uninstall')
    if scheduled():
        raise RuntimeError('scheduler registration survived uninstall')
    if active.parent.exists() or official.read_bytes() != original or settings.read_bytes() != saved:
        raise RuntimeError('uninstall left profile state or changed Pi')
    run(official, '--version')
