import hashlib
import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class BootstrapTests(unittest.TestCase):
    def setUp(self):
        targets = json.loads((ROOT / 'release/targets.json').read_bytes())['targets']
        self.latest = json.dumps({'tag_name': 'v12.34.56', 'draft': False, 'prerelease': False,
            'assets': [{'name': f'pi-aot-{target}.zip', 'digest': 'sha256:' + record['sha256']}
                       for target, record in targets.items()]})
    @unittest.skipUnless(os.name == 'posix', 'requires sh')
    def test_unix_downloads(self):
        script = (ROOT / 'install/get.sh').read_text()
        mocks = '''
uname() { case "$1" in -s) echo "$OS" ;; -m) echo "$MACHINE" ;; esac; }
curl() {
    case "$4" in
        */releases/latest) printf '%s' "$LATEST" > "$6" ;;
        */v12.34.56/install/install.sh|*/v12.34.56/release/targets.json) cp "${6#"$tmp/"}" "$6" ;;
        *) echo "$4"; return 1 ;;
    esac
}
'''
        for system, machine, target in [('Darwin', 'arm64', 'darwin-arm64'),
                                         ('Darwin', 'x86_64', 'darwin-x64'),
                                         ('Linux', 'aarch64', 'linux-arm64'),
                                         ('Linux', 'x86_64', 'linux-x64')]:
            with self.subTest(target=target), tempfile.TemporaryDirectory() as home:
                tty = Path(home) / 'tty'
                for answer in ('n', 'y', None):
                    if answer is None:
                        tty.unlink()
                    else:
                        tty.write_text(answer + '\n')
                    result = subprocess.run(
                        ['sh'], input=mocks + script.replace('/dev/tty', str(tty)),
                        cwd=ROOT, env={'HOME': home, 'OS': system, 'MACHINE': machine, 'LATEST': self.latest,
                                       'PATH': os.environ['PATH']}, capture_output=True, text=True)
                    if answer == 'y':
                        self.assertIn(f'/download/v12.34.56/pi-aot-{target}.zip', result.stdout, result.stderr)
                    else:
                        self.assertNotEqual(result.returncode, 0)
                        self.assertEqual(result.stdout, '')

    @unittest.skipUnless(os.name == 'posix', 'requires sh')
    def test_unix_shell_path(self):
        script = (ROOT / 'install/get.sh').read_text()
        mocks = '''
uname() { case "$1" in -s) echo "$OS" ;; -m) echo x86_64 ;; esac; }
curl() {
    case "$4" in
        */releases/latest) printf '%s' "$LATEST" > "$6" ;;
        */v12.34.56/install/install.sh|*/v12.34.56/release/targets.json) cp "${6#"$tmp/"}" "$6" ;;
        *) : ;;
    esac
}
sh() { return "$STATUS"; }
'''
        for shell, system, file in [('bash', 'Linux', '.bashrc'),
                                    ('bash', 'Darwin', '.bash_profile'),
                                    ('zsh', 'Darwin', '.zshrc'),
                                    ('fish', 'Linux', '.config/fish/config.fish'),
                                    ('ksh', 'Linux', '.profile'),
                                    ('sh', 'Linux', '.profile')]:
            with self.subTest(shell=shell, system=system), tempfile.TemporaryDirectory() as tmp:
                home = Path(tmp) / "space ' $(false)"
                home.mkdir()
                rc = home / file
                if shell != 'fish':
                    rc.write_text('# keep')
                env = {'HOME': str(home), 'SHELL': '/bin/' + shell, 'LATEST': self.latest, 'OS': system,
                       'PATH': os.environ['PATH']}
                for attempt, status in enumerate((1, 0, 0)):
                    result = subprocess.run(['sh', '-s', '--', '--experimental'], cwd=ROOT,
                                            input=mocks + script, env=dict(env, STATUS=str(status)),
                                            capture_output=True, text=True)
                    self.assertEqual(result.returncode, status, result.stderr)
                    if status:
                        self.assertEqual(rc.read_text() if rc.exists() else '',
                                         '' if shell == 'fish' else '# keep')
                    else:
                        self.assertEqual('new terminal' in result.stdout, attempt == 1)
                body = rc.read_text()
                self.assertEqual(body.count('# pi-aot'), 1)
                if shell == 'fish':
                    self.assertIn('fish_add_path "$HOME/.local/opt/pi-aot/bin"', body)
                else:
                    self.assertTrue(body.startswith('# keep\n'))
                    path = subprocess.check_output(['sh', '-c', '. "$1"; . "$1"; printf %s "$PATH"',
                                                    'sh', str(rc)], env=env, text=True)
                    self.assertEqual(path, f'{home}/.local/opt/pi-aot/bin:{env["PATH"]}')
                rc.unlink()
                # A link into a dotfiles checkout is followed; a broken one is reported.
                real = Path(tmp) / 'dotfiles'
                rc.symlink_to(real)
                for present in (False, True):
                    if present:
                        real.write_text('# mine')
                    result = subprocess.run(['sh', '-s', '--', '--experimental'], cwd=ROOT,
                                            input=mocks + script, env=dict(env, STATUS='0'), check=True,
                                            capture_output=True, text=True)
                    self.assertEqual('manually' in result.stdout, not present)
                    self.assertEqual(real.exists(), present)
                self.assertTrue(rc.is_symlink())
                self.assertIn('# mine\n# pi-aot PATH\n', real.read_text())
                rc.unlink()
                active = dict(env, STATUS='0', PATH=f'{home}/.local/opt/pi-aot/bin:{env["PATH"]}')
                result = subprocess.run(['sh', '-s', '--', '--experimental'], cwd=ROOT,
                                        input=mocks + script, env=active, check=True,
                                        capture_output=True, text=True)
                self.assertNotIn('new terminal', result.stdout)
                self.assertFalse(rc.exists())

    @unittest.skipUnless(os.name == 'posix', 'requires sh')
    def test_reject_wrong_release_before_archive_download(self):
        script = (ROOT / 'install/get.sh').read_text()
        mocks = '''
uname() { case "$1" in -s) echo Linux ;; -m) echo x86_64 ;; esac; }
curl() {
    case "$4" in
        */releases/latest) printf '%s' "$LATEST" > "$6" ;;
        */install/install.sh|*/release/targets.json) cp "${6#"$tmp/"}" "$6" ;;
        *) echo download; return 1 ;;
    esac
}
'''
        for change in ({'draft': True}, {'prerelease': True}, {'tag_name': '../main'},
                       {'assets': [{'name': 'pi-aot-linux-x64.zip', 'digest': 'sha256:' + '0' * 64}]}):
            with self.subTest(change=change), tempfile.TemporaryDirectory() as home:
                latest = json.dumps({**json.loads(self.latest), **change})
                result = subprocess.run(['sh', '-s', '--', '--experimental'], input=mocks + script, cwd=ROOT, text=True,
                                        env={'HOME': home, 'PATH': os.environ['PATH'], 'LATEST': latest},
                                        capture_output=True)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, '')

    def test_release_scripts_and_checksum_pins(self):
        guide = (ROOT / 'README.md').read_text(encoding='utf-8')
        allowed = (ROOT / 'release/allowlist.txt').read_text().splitlines()
        for suffix in ('sh', 'ps1'):
            script = f'install/get.{suffix}'
            self.assertIn(script, allowed)
            self.assertIn(f'raw.githubusercontent.com/teppyboy/pi-aot/main/{script}', guide)
            body = (ROOT / script).read_text(encoding='utf-8')
            data = (ROOT / f'install/install.{suffix}').read_bytes().replace(b'\r\n', b'\n')
            self.assertIn(hashlib.sha256(data).hexdigest(), body)
            self.assertIn('/releases/latest', body)
            self.assertNotRegex(body, r'/download/v[0-9]')
