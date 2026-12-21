import hashlib
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


class BootstrapTests(unittest.TestCase):
    @unittest.skipUnless(os.name == 'posix', 'requires sh')
    def test_unix_downloads(self):
        script = (ROOT / 'install/get.sh').read_text()
        mocks = '''
uname() { case "$1" in -s) echo "$OS" ;; -m) echo "$MACHINE" ;; esac; }
curl() {
    case "$4" in
        */install/install.sh|*/release/targets.json) cp "${6#"$tmp/"}" "$6" ;;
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
                        cwd=ROOT, env={'HOME': home, 'OS': system, 'MACHINE': machine,
                                       'PATH': os.environ['PATH']}, capture_output=True, text=True)
                    if target == 'linux-x64' or answer == 'y':
                        self.assertIn(f'/pi-aot-{target}.zip', result.stdout, result.stderr)
                    else:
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
            for file in (f'install/install.{suffix}', 'release/targets.json'):
                data = (ROOT / file).read_bytes().replace(b'\r\n', b'\n')
                self.assertIn(hashlib.sha256(data).hexdigest(), body)
