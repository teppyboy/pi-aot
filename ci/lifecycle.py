"""Destructive final checks for a disposable hosted qualification profile."""

import json
import os
import re
import subprocess
import sys
import time
from contextlib import contextmanager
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


@contextmanager
def _startup_file(env, shell, name):
    """Yield the environment, a reader for the PATH setting, and a new terminal's command."""
    home = Path(env['HOME'])
    if home == Path.home():
        raise RuntimeError('expected a synthetic home')
    file = home / name
    file.write_bytes(b'# keep')
    file.chmod(0o640)
    # macOS terminals start login shells.
    flags = '-lic' if sys.platform == 'darwin' else '-ic'
    child = dict(env, SHELL=shell)
    yield child, lambda: (file.read_bytes(), file.stat().st_mode), lambda command: ([shell, flags, command], child)
    file.unlink()


@contextmanager
def _registry(env):
    """The same for the real user PATH on Windows, restored whatever happens."""
    if sys.platform != 'win32':
        raise RuntimeError('Windows registry required')
    import winreg

    def value(root, key):
        with winreg.OpenKey(root, key) as handle:
            try:
                return winreg.QueryValueEx(handle, 'Path')
            except FileNotFoundError:
                return None

    def user():
        return value(winreg.HKEY_CURRENT_USER, 'Environment')

    def terminal(command):
        machine = value(winreg.HKEY_LOCAL_MACHINE, r'SYSTEM\CurrentControlSet\Control\Session Manager\Environment')
        path = [os.path.expandvars(item[0]) for item in (machine, user()) if item]
        # The job's own entries come last. They hold Node and official Pi, never the shim.
        return ['cmd.exe', '/d', '/c', command], dict(env, PATH=os.pathsep.join([*path, env['PATH']]))

    original = user()
    try:
        yield env, user, terminal
    finally:
        if user() != original:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, 'Environment', 0, winreg.KEY_SET_VALUE) as handle:
                if original is None:
                    winreg.DeleteValue(handle, 'Path')
                else:
                    winreg.SetValueEx(handle, 'Path', 0, original[1], original[0])


def verify_shim_path(manager, official, env, run, uninstall=None):
    """Install the shim, find it from a new terminal and undo it. `uninstall` ends the last round."""
    require_disposable(env)
    windows = sys.platform == 'win32'
    state = Path(env['PI_AOT_HOME'])
    shim = state / 'bin' / ('pi.exe' if windows else 'pi')
    record = state / 'shim-path.json'
    if windows:
        settings = [_registry(env)]
    elif sys.platform == 'darwin':
        settings = [_startup_file(env, '/bin/bash', '.bash_profile'), _startup_file(env, '/bin/zsh', '.zshrc')]
    else:
        settings = [_startup_file(env, '/bin/bash', '.bashrc')]
    version = run(official, '--version').strip()

    for index, setting in enumerate(settings):
        with setting as (child, read, terminal):
            def new_terminal(command):
                argv, fresh = terminal(command)
                return run(*argv, env=fresh, start_new_session=True).splitlines()

            def finds_shim():
                found = new_terminal('where pi' if windows else 'command -v pi')
                return bool(found) and os.path.normcase(found[0]) == os.path.normcase(shim)

            def install():
                output = run(manager, 'shim', 'install', env=child)
                if 'PATH updated' not in output.splitlines() or 'Open a new terminal' not in output:
                    raise RuntimeError(f'shim install did not report the PATH change: {output}')
                if not finds_shim() or new_terminal('pi --version')[-1:] != [version]:
                    raise RuntimeError('a new terminal does not run the shim')
                if windows:
                    # Git Bash sets HOME, and a real user has no PI_AOT_HOME.
                    fresh = {k: v for k, v in terminal('')[1].items() if k != 'PI_AOT_HOME'}
                    bash = Path(os.environ['ProgramFiles'], 'Git/bin/bash.exe')
                    found = run(bash, '-c', 'type -p pi; pi --version', env=fresh).splitlines()
                    if not found[0].endswith('/state/bin/pi') or found[-1] != version:
                        raise RuntimeError(f'Git Bash does not run the shim: {found}')

            def restored(original):
                if read() != original or record.exists() or shim.exists() or shim.is_symlink():
                    raise RuntimeError('shim removal did not restore PATH')
                if finds_shim():
                    raise RuntimeError('a new terminal still finds the removed shim')

            original = read()
            if shim.exists():
                raise RuntimeError('unexpected shim before installation')
            install()
            installed = read(), record.read_bytes()
            if installed[0] == original:
                raise RuntimeError('shim install did not change the PATH setting')
            again = run(manager, 'shim', 'install', env=child)
            if (read(), record.read_bytes()) != installed:
                raise RuntimeError('second shim install changed PATH')
            if again.splitlines()[-1] != 'Nothing changed.' or 'new terminal' in again:
                raise RuntimeError(f'second shim install repeated its notice: {again}')
            output = run(manager, 'shim', 'uninstall', env=child)
            if not {'Shim removed', 'PATH entry removed'} <= set(output.splitlines()):
                raise RuntimeError(f'shim uninstall did not report the removal: {output}')
            restored(original)
            if uninstall and index == len(settings) - 1:
                install()
                uninstall(child)
                restored(original)


def verify_damage(manager, part, env, root):
    """A launch must notice a changed build even when its size and write time look untouched."""
    def launch():
        return subprocess.run([manager, 'run', '--', '--version'], cwd=root, env=env, check=True, timeout=300,
                              stdin=subprocess.DEVNULL, capture_output=True, text=True, encoding='utf-8',
                              errors='replace').stderr

    time.sleep(2.5)  # Fresh files are not remembered yet.
    launch()
    before = part.stat()
    if 'pi-aot:' in launch():
        raise RuntimeError('unchanged build was not launched')
    with part.open('r+b') as file:
        file.seek(before.st_size // 2)
        byte = file.read(1)
        file.seek(before.st_size // 2)
        file.write(bytes([byte[0] ^ 1]))
    os.utime(part, ns=(before.st_atime_ns, before.st_mtime_ns))
    after = part.stat()
    if (after.st_size, after.st_mtime_ns) != (before.st_size, before.st_mtime_ns):
        raise RuntimeError('cannot hide the change from size and write time')
    if 'digest mismatch' not in launch():
        raise RuntimeError('a damaged build was launched')
    with part.open('r+b') as file:
        file.seek(before.st_size // 2)
        file.write(byte)
    if 'pi-aot:' in launch():
        raise RuntimeError('repaired build was not launched')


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

    def run(*args, env=git_env, **options):
        return subprocess.run(list(args), cwd=root, env=env, check=True, timeout=900,
                              stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                              text=True, encoding='utf-8', errors='replace', **options).stdout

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
        lines = run(manager, 'status').splitlines()
        current = read_active()['current']
        if not current or 'Compiled build active' not in lines or not lines[-1].startswith('Nothing to do.'):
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
    result = run(manager, 'rollback')
    record = read_active()
    if record['current'] is None:
        if 'Using official Pi' not in result.splitlines():
            raise RuntimeError('rollback did not select official Pi')
    elif (record['previous'] != expected or 'Previous build restored' not in result.splitlines()
          or not re.search(rf"(?m)^  Build +{re.escape(record['current'])}$", result)):
        raise RuntimeError('rollback did not restore the previous generation')
    # Withdraw the stored approval, so this rebuild has to ask again.
    (active.parent / 'consent.json').unlink(missing_ok=True)
    rebuild(manager, root, git_env, line=True)
    current = ready('rebuild')
    verify_damage(manager, active.parent / 'generations' / current / 'photon_rs_bg.wasm', git_env, root)

    saved = settings.read_bytes()
    verify_shim_path(manager, official, git_env, run, lambda child: run(manager, 'uninstall', env=child))
    if scheduled():
        raise RuntimeError('scheduler registration survived uninstall')
    if active.parent.exists() or official.read_bytes() != original or settings.read_bytes() != saved:
        raise RuntimeError('uninstall left profile state or changed Pi')
    run(official, '--version')
