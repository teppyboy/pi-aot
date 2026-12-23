import hashlib
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import ci.candidate as candidate
import ci.native_gate as native_gate


class ReleaseGate(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.sha = 'a' * 40
        for target in candidate.TARGETS:
            folder = self.root / ('tested-' + target)
            folder.mkdir()
            (folder / 'pi.json').write_text(json.dumps({
                'name': '@earendil-works/pi-coding-agent', 'version': '1.10.0',
                'dist': {'integrity': 'sha512-' + 'A' * 86 + '==',
                         'tarball': 'https://registry.npmjs.org/@earendil-works/pi-coding-agent/-/pi-coding-agent-1.10.0.tgz'}}))
            archive = folder / f'pi-aot-{target}.zip'
            archive.write_bytes(target.encode())
            digest = hashlib.sha256(target.encode()).hexdigest()
            archive.with_suffix('.zip.sha256').write_text(f'{digest}  {archive.name}\n')
            (folder / 'receipt.json').write_text(json.dumps({
                'revision': self.sha, 'target': target, 'sha256': digest}))

    def test_requires_all_six_same_revision_and_exact_bytes(self):
        self.assertEqual(set(native_gate.collect(self.root, self.sha)), set(candidate.TARGETS))
        with self.assertRaises(ValueError):
            native_gate.collect(self.root, 'b' * 40)
        path = self.root / 'tested-windows-arm64/pi-aot-windows-arm64.zip'
        path.write_bytes(b'changed')
        with self.assertRaises(ValueError):
            native_gate.collect(self.root, self.sha)
        path.unlink()
        with self.assertRaises(OSError):
            native_gate.collect(self.root, self.sha)

    def test_mixed_pi_archives_rejected(self):
        (self.root / 'tested-windows-x64/pi.json').write_text('{}')
        with self.assertRaisesRegex(ValueError, 'Pi package mismatch'):
            native_gate.collect(self.root, self.sha)

    def test_local_act_requires_isolation_and_opt_in(self):
        from ci.managed import local_act
        env = {'ACT': 'true', 'PI_AOT_ACT_LOCAL': '1'}
        with patch.object(Path, 'is_file', return_value=True), patch.object(Path, 'exists', return_value=False):
            self.assertTrue(local_act(env))
            self.assertFalse(local_act({'ACT': 'true'}))
        with patch.object(Path, 'is_file', return_value=True), patch.object(Path, 'exists', return_value=True):
            self.assertFalse(local_act(env))

    def test_local_host_refused(self):
        with patch.dict('os.environ', {}, clear=True), self.assertRaises(RuntimeError):
            native_gate.run()

    def test_promotion_needs_gate_and_all_registry_pins(self):
        from test_qualify import make_record

        digests = native_gate.collect(self.root, self.sha)
        target = 'linux-x64'
        archive = self.root / 'tested-linux-x64/pi-aot-linux-x64.zip'
        registry = self.root / 'release/targets.json'
        registry.parent.mkdir()
        targets = {t: {'sha256': h} for t, h in digests.items()}
        targets[target].update(qualified=True, revision=self.sha)
        registry.write_text(json.dumps({'schema': 1, 'targets': targets}))
        record = make_record()
        record['evidence'] = {'revision': self.sha}
        record['artifact']['sha256'] = record['acceptance']['artifactSha256'] = digests[target]
        for row in record['gate']['rows']:
            if row['variant'] != 'node':
                row['artifact'] = digests[target]
        self.assertFalse(candidate.can_promote(target, record, self.root, archive))
        pi = native_gate._read(archive.parent / 'pi.json')
        (self.root / 'native-gate.json').write_text(json.dumps({
            'revision': self.sha, 'archives': digests, 'pi': pi}))
        self.assertTrue(candidate.can_promote(target, record, self.root, archive))
        targets['windows-x64']['sha256'] = '0' * 64
        registry.write_text(json.dumps({'schema': 1, 'targets': targets}))
        self.assertFalse(candidate.can_promote(target, record, self.root, archive))

    def test_setup_auth_is_not_inherited_by_pi(self):
        env = {'PATH': 'fixture'}
        with patch.dict('os.environ', {'PI_AOT_CI_TOKEN': 'fixture'}), patch('subprocess.run') as run:
            native_gate.setup(self.root / 'manager', self.root, env, local=False)
            self.assertEqual(run.call_args.kwargs['input'], b'fixture')
            self.assertNotIn('PI_AOT_CI_TOKEN', run.call_args.kwargs['env'])
            self.assertEqual(env, {'PATH': 'fixture'})
            native_gate.setup(self.root / 'manager', self.root, env, local=True)
            self.assertEqual(run.call_args.kwargs['input'], b'')

    def test_no_evidence_no_promotion(self):
        self.assertNotEqual(candidate.promote('linux-x64'), 0)

    def test_workflow_blocks_partial_matrix(self):
        workflows = Path(__file__).resolve().parents[1] / '.github/workflows'
        check = (workflows / 'check.yml').read_text()
        native = (workflows / 'experimental.yml').read_text()
        self.assertIn('needs: [check, validate, runtime]', check)
        self.assertIn('uses: ./.github/workflows/experimental.yml', check)
        self.assertIn('workflow_call:', native)
        self.assertNotIn('continue-on-error', native + check)
        self.assertIn('fail-fast: false', native)
        for target in candidate.TARGETS:
            self.assertEqual(native.count('target: ' + target + ','), 1)
        self.assertLess(native.index('python -m ci.native_gate'), native.index('name: tested-'))
