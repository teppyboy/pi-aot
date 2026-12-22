import base64
import hashlib
import io
import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from ci import managed


class ManagedCI(unittest.TestCase):
    def setUp(self):
        temp = self.enterContext(tempfile.TemporaryDirectory())
        self.root = Path(temp).resolve() / 'managed pi'
        self.env = {'HOME': temp, 'USERPROFILE': temp, 'PATH': temp}
        self.enterContext(patch.dict(os.environ, GITHUB_ACTIONS='true', RUNNER_ENVIRONMENT='github-hosted'))
        self.fetch = self.enterContext(patch.object(managed, '_fetch', return_value=io.BytesIO(b'fixture')))
        self.metadata = {
            'name': '@earendil-works/pi-coding-agent', 'version': '1.11.0',
            'dist': {'integrity': 'sha512-' + base64.b64encode(hashlib.sha512(b'fixture').digest()).decode(),
                     'tarball': 'https://registry.npmjs.org/@earendil-works/pi-coding-agent/-/pi-coding-agent-1.11.0.tgz'},
        }
        self.real_run = subprocess.run
        self.command = self.enterContext(patch.object(managed.subprocess, 'run'))

    def test_refuses_local_and_nonempty(self):
        with patch.dict(os.environ, RUNNER_ENVIRONMENT='self-hosted'), self.assertRaises(RuntimeError):
            managed.provision(self.root, self.env, self.metadata)
        self.assertFalse(self.root.exists())
        self.root.mkdir(mode=0o700)
        (self.root / 'existing').touch()
        with self.assertRaises(ValueError):
            managed.provision(self.root, self.env, self.metadata)
        self.fetch.assert_not_called()

    def test_resolve_latest(self):
        self.fetch.return_value = io.BytesIO(json.dumps(self.metadata).encode())
        self.assertEqual(managed.latest(), self.metadata)
        self.assertTrue(self.fetch.call_args.args[0].endswith('/latest'))

    def test_rejects_unsafe_metadata(self):
        for key, bad in [('version', '../bad'), ('name', 'wrong'), ('dist', {}),
                         ('dist', {**self.metadata['dist'], 'tarball': 'https://example.invalid/file'}),
                         ('dist', {**self.metadata['dist'], 'integrity': 'sha512-short'})]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                managed.validate({**self.metadata, key: bad})
        self.fetch.assert_not_called()

    def test_rejects_bad_archive_before_npm(self):
        self.fetch.return_value = io.BytesIO(b'bad')
        with self.assertRaisesRegex(ValueError, 'integrity'):
            managed.provision(self.root, self.env, self.metadata)
        self.command.assert_not_called()

    def fake_install(self, args, *, cwd, env, **kwargs):
        self.assertTrue(kwargs['check'])
        if '--version' in args:
            return managed.subprocess.CompletedProcess(args, 0, self.version)
        self.assertIn('--ignore-scripts', args)
        self.assertEqual(Path(args[-1]).read_bytes(), b'fixture')
        self.assertEqual(cwd, self.root / 'install/releases/1.11.0')
        shim = cwd / 'node_modules/.bin' / ('pi.cmd' if os.name == 'nt' else 'pi')
        shim.parent.mkdir(parents=True)
        shim.touch(mode=0o700)

    def provision(self, version):
        self.command.side_effect = self.fake_install
        self.version = version
        return managed.provision(self.root, self.env, self.metadata)

    def test_wrapper_and_marker(self):
        wrapper = self.provision('1.11.0\n')
        self.assertTrue(wrapper.is_file())
        self.assertEqual(self.env['PATH'].split(os.pathsep)[0], str(self.root / 'bin'))
        install = self.root / 'install'
        self.assertEqual((install / 'current-version').read_text().strip(), '1.11.0')
        marker = json.loads((install / 'managed-install.json').read_bytes())
        self.assertEqual(marker['entrypoint'], {'type': 'script', 'path': str(wrapper)})
        self.assertEqual(marker['layout'], 'releases-v1')
        self.assertEqual(self.command.call_args.args[0], [str(wrapper), '--version'])

    @unittest.skipIf(os.name == 'nt', 'POSIX launcher')
    def test_launcher_forwards_to_current_native_shim(self):
        wrapper = self.provision('1.11.0')
        install = self.root / 'install'
        shim = install / 'releases/1.11.0/node_modules/.bin/pi'
        shim.write_text('#!/bin/sh\necho "$PI_MANAGED_INSTALL_ROOT:$#:$1"\n')
        result = self.real_run([wrapper, 'two words'], env={**self.env, 'PATH': os.defpath},
                               check=True, text=True, capture_output=True)
        self.assertEqual(result.stdout.strip(), f'{install}:1:two words')

    def test_wrong_version_does_not_change_path(self):
        before = self.env.copy()
        with self.assertRaisesRegex(ValueError, 'version'):
            self.provision('1.10.1')
        self.assertEqual(self.env, before)
