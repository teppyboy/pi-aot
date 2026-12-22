import hashlib
import json
import platform
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest.mock import patch

from benchmark.native import managed_package, prepare


@unittest.skipUnless(platform.system() == 'Linux' and platform.machine() == 'x86_64', 'Linux x64 only')
class NativeInputs(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.archive = self.root / 'pi-aot-linux-x64.zip'
        self.config = self.root / 'config.json'
        self.install = self.root / 'managed'
        self.package = self.install / 'releases/1.10.0/node_modules/@earendil-works/pi-coding-agent'
        for variant in ('bun', 'bundle'):
            entry = self.package / f'dist/{variant}/cli.js'
            entry.parent.mkdir(parents=True)
            entry.write_text('fixture')
        (self.install / 'current-version').write_text('1.10.0\n')
        (self.package / 'package.json').write_text(json.dumps({
            'name': '@earendil-works/pi-coding-agent', 'version': '1.10.0',
        }))
        # Header only. No fixture executable may run.
        elf = b'\x7fELF\x02\x01\x01' + bytes(9) + b'\x03\x00\x3e\x00' + bytes(44)
        for name in ('node', 'bun'):
            path = self.root / name
            path.write_bytes(elf)
            path.chmod(0o700)
        with zipfile.ZipFile(self.archive, 'w') as z:
            z.writestr('pi-aot', elf)
            for name in ('adapter/main.js', 'LICENSE', 'THIRD-PARTY-NOTICES.txt'):
                z.writestr(name, 'fixture')
        self.inputs = {
            'archive': str(self.archive), 'upstream': str(self.install),
            'node': str(self.root / 'node'), 'compiler': str(self.root / 'bun'),
            'compilerSha256': hashlib.sha256(elf).hexdigest(),
        }

    def reject(self, **changes):
        digest = hashlib.sha256(self.archive.read_bytes()).hexdigest()
        self.config.write_text(json.dumps({**self.inputs, 'sha256': digest, **changes}))
        with patch('subprocess.run') as probe, self.assertRaises(ValueError):
            prepare(self.config, self.root)
        probe.assert_not_called()

    def test_stages_exact_archive_without_executing_it(self):
        digest = hashlib.sha256(self.archive.read_bytes()).hexdigest()
        self.config.write_text(json.dumps({**self.inputs, 'sha256': digest}))
        with patch('subprocess.run') as probe:
            probe.return_value.returncode = 0
            probe.return_value.stdout.decode.side_effect = ['v24.0.0', '1.5.1-canary.1+bf1961009']
            result = prepare(self.config, self.root)
        self.assertEqual([call.args[0] for call in probe.call_args_list], [
            [self.root / 'node', '--version'], [self.root / 'bun', '--revision'],
        ])
        self.assertEqual(result['artifact'], digest)
        launcher = Path(result['launcher'])
        self.assertEqual(launcher.read_bytes(), (self.root / 'node').read_bytes())
        self.assertEqual((launcher.parent / 'adapter/main.js').read_text(), 'fixture')

    def test_version_must_match_package_before_probes(self):
        marker = self.install / 'current-version'
        for invalid in ('../1.10.0', str(self.root), 'latest', '1.10.0/..'):
            marker.write_text(invalid)
            with self.assertRaisesRegex(ValueError, 'invalid managed Pi version'):
                managed_package(self.install)
        marker.write_text('1.11.0\n')
        release = self.install / 'releases/1.11.0'
        self.package.parents[2].rename(release)
        self.reject()
        package = release / 'node_modules/@earendil-works/pi-coding-agent'
        (package / 'package.json').write_text(json.dumps({
            'name': '@earendil-works/pi-coding-agent', 'version': '1.11.0',
        }))
        self.assertEqual(managed_package(self.install), ('1.11.0', package))

    def test_reject_before_probes(self):
        for changes in ({'sha256': '0' * 64}, {'compilerSha256': '0' * 64},
                        {'node': 'node'}, {'argv': ['node']}, {'compiler': 1}):
            with self.subTest(changes=changes):
                self.reject(**changes)
        (self.install / 'current-version').write_text('1.11.0')
        self.reject()

    def test_reject_extra_member_even_with_matching_digest(self):
        with zipfile.ZipFile(self.archive, 'a') as z:
            z.writestr('../escape', 'fixture')
        self.reject()
        self.assertFalse((self.root / 'escape').exists())

    def test_reject_linked_entry(self):
        entry = self.package / 'dist/bundle/cli.js'
        entry.unlink()
        entry.symlink_to(self.config)
        self.reject()
