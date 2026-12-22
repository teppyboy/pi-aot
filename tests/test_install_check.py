import hashlib
import json
import platform
import subprocess
import tempfile
import unittest
import zipfile
from pathlib import Path

from ci import install_check


class InstallCheck(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(prefix="bootstrap test ")
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def test_windows_staging_preserves_installer_pin_and_avoids_hkcu(self):
        archive = self.root / 'pi-aot-windows-x64.zip'
        archive.touch()
        Path(str(archive) + '.sha256').touch()
        stage = self.root / 'stage'
        script = install_check._stage(archive, 'a' * 64, stage, 'ps1')
        self.assertNotIn('::CurrentUser', script)
        self.assertIn(hashlib.sha256((stage / 'install.ps1').read_bytes()).hexdigest(), script)
        registry = (stage / 'targets.json').read_bytes()
        latest = json.loads((stage / 'latest').read_bytes())
        self.assertEqual(latest['assets'][0]['digest'], 'sha256:' + 'a' * 64)
        self.assertEqual(json.loads(registry)['targets']['windows-x64'],
                         {'qualified': False, 'experimental': True, 'sha256': 'a' * 64})

    @unittest.skipUnless(platform.system() in ('Linux', 'Darwin'), 'Unix bootstrap')
    def test_reinstall_and_reject_wrong_digest(self):
        arch = 'arm64' if platform.machine() in ('aarch64', 'arm64') else 'x64'
        archive = self.root / f'pi-aot-{platform.system().lower()}-{arch}.zip'
        with zipfile.ZipFile(archive, 'w') as package:
            for name in ('pi-aot', 'adapter/main.js', 'LICENSE', 'THIRD-PARTY-NOTICES.txt'):
                package.writestr(name, 'synthetic')
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        Path(str(archive) + '.sha256').write_text(f'{digest}  {archive.name}\n')
        manager = install_check.install(archive, digest, self.root / 'ok', {})
        self.assertEqual(manager.read_text(), 'synthetic')
        self.assertEqual((self.root / 'ok/home/.profile').read_text().count('# pi-aot PATH'), 1)
        with self.assertRaises(subprocess.CalledProcessError):
            install_check.install(archive, '0' * 64, self.root / 'bad', {})
