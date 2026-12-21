import hashlib
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

from release.host_check import inspect_archive
from tests.test_package import TARGETS, _exe_name, _executable_bytes


class HostCheckTests(unittest.TestCase):
    def test_host_and_archive_must_agree(self):
        with tempfile.TemporaryDirectory() as tmp:
            for target in TARGETS:
                with self.subTest(target=target), patch('release.host_check.current_target', return_value=target):
                    path = Path(tmp) / f'pi-aot-{target}.zip'
                    for binary in (target, target.replace('x64', 'arm64') if 'x64' in target else target.replace('arm64', 'x64')):
                        with zipfile.ZipFile(path, 'w') as z:
                            z.writestr(_exe_name(target), _executable_bytes(binary))
                            for name in ('adapter/main.js', 'LICENSE', 'THIRD-PARTY-NOTICES.txt'):
                                z.writestr(name, 'fixture')
                        digest = hashlib.sha256(path.read_bytes()).hexdigest()
                        if binary == target:
                            self.assertEqual(inspect_archive(path, digest), target)
                            with self.assertRaisesRegex(ValueError, 'digest'):
                                inspect_archive(path, '0' * 64)
                        else:
                            with self.assertRaisesRegex(ValueError, 'target mismatch'):
                                inspect_archive(path, digest)
