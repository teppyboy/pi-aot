import hashlib
import io
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from queue import Queue
from unittest.mock import patch

from benchmark import fixture, gate, measure, run


@unittest.skipUnless(sys.platform == 'linux', 'requires procfs')
class DirectEvidence(unittest.TestCase):
    def test_heavy_profile(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fixture.materialize(root)
            expected = json.loads((root / 'registration.json').read_bytes())
            self.assertEqual(len({e['source'] for e in expected['entries']}), 25)
            self.assertEqual(len(set(expected['tools'])), 25)
            self.assertEqual(len(set(expected['commands'])), 25)
            settings = json.loads((root / 'agent/settings.json').read_bytes())
            self.assertEqual([e['source'] for e in expected['entries'][3:]],
                             ['agent/' + p.removeprefix('./') for p in settings['extensions']])

    def test_pinned_corpus_is_reproducible(self):
        for _ in range(2):
            with tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                self.assertEqual(fixture.materialize(root), gate.FIXTURE_HASH)
                self.assertEqual(fixture.content_digest(root / 'agent'), gate.PROFILE_HASH)

    def test_prepared_commands_use_owned_links(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            corpus = root / 'fixture'
            fixture.materialize(corpus)
            (root / 'current-version').write_text('1.10.0')
            for name in ('node', 'manager'):
                (root / name).write_text(name)
            inputs = {
                'pi': '1.10.0', 'upstream': tmp, 'node': str(root / 'node'), 'launcher': str(root / 'manager'),
                'compiler': 'compiler', 'compilerSha256': 'c' * 64, 'artifact': 'a' * 64,
                'adapter': '1', 'bun': 'canary',
            }

            def manager(argv, *, env, **kwargs):
                state = Path(env['PI_AOT_HOME'])
                profile, = (state / 'profiles').iterdir()
                current = 'b' * 64
                directory = profile / 'generations' / current
                binary = directory / 'app'
                if argv[1:] == ['shim', 'install']:
                    (state / 'bin').mkdir()
                    (state / 'bin/pi').symlink_to(binary)
                    return
                self.assertEqual(argv[1:], ['setup', '--upstream', tmp])
                directory.mkdir(parents=True)
                binary.write_bytes(b'fixture')
                (profile / 'active.json').write_text(json.dumps({'current': current}))
                entries = []
                if env['PI_AOT_BENCH_VARIANT'] == 'embedded-aot':
                    for entry in json.loads((corpus / 'registration.json').read_bytes())['entries']:
                        entries.append({'source': str(state.parent / entry['source']), 'bundle': 'js'})
                snapshot = {
                    'entries': entries, 'adapter_version': '1-direct.1',
                    'compiler': json.loads((profile / 'compiler.json').read_bytes()),
                }
                generation = {
                    'id': current, 'checksums': {'app': run._sha256_file(binary)},
                    'candidate': {'executable': str(binary), 'snapshot': snapshot},
                }
                (directory / '.pi-aot-generation.json').write_text(json.dumps({'generation': generation}))

            with patch.object(run.subprocess, 'run', side_effect=manager) as calls:
                variants = run.build_variants(root, corpus, 173, 1, inputs)
            self.assertEqual(calls.call_count, 4)
            for name, spec in variants.items():
                self.assertEqual(spec['adapter'], '1-direct.1')
                if name != 'node':
                    self.assertEqual(spec['command'][:3], [str(root / 'variants' / name / 'state/bin/pi'),
                                                          '--mode', 'rpc'])
                    self.assertEqual(Path(spec['command'][0]).resolve(), Path(spec['binary']))

    def test_direct_requires_actual_factory_dispatch(self):
        with tempfile.TemporaryDirectory() as tmp:
            registration = Path(tmp) / 'registration'
            dispatch = Path(tmp) / 'dispatch'
            registration.write_text(json.dumps({'pid': os.getpid(), 'tools': ['tool']}))
            env = {'PI_AOT_BENCH_REGISTRATION_FILE': str(registration),
                   'PI_AOT_BENCH_DISPATCH_FILE': str(dispatch)}
            lines = Queue()
            lines.put((0, json.dumps({'id': 'measure-commands', 'type': 'response',
                                      'command': 'get_commands', 'success': True,
                                      'data': {'commands': []}})))
            args = (io.BytesIO(), lines, 1, env, {'commands': [], 'tools': ['tool']},
                    ['entry'], os.getpid(), Path('/proc/self/exe'))
            with self.assertRaisesRegex(ValueError, 'factory dispatch'):
                measure._observe_registration(*args)
            dispatch.write_text('"entry"\n')
            with patch.object(measure.time, 'monotonic', return_value=0):
                _, observed, _ = measure._observe_registration(*args)
            self.assertEqual(observed['dispatched'], ['entry'])

    def test_only_prepared_root_process_without_fallback(self):
        pid = os.getpid()
        binary = Path('/proc/self/exe').resolve()
        with binary.open('rb') as stream:
            digest = hashlib.file_digest(stream, 'sha256').hexdigest()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            env = {f'PI_AOT_BENCH_{key}_FILE': str(root / key)
                   for key in ('FALLBACK', 'LAUNCH')}
            def observe(writer=pid, executable=binary):
                return measure._native_digest(pid, writer, executable, env)
            self.assertEqual(observe(), digest)
            with self.assertRaises(ValueError):
                observe(pid + 1)
            wrong = root / 'wrong'
            wrong.write_bytes(binary.read_bytes())
            with self.assertRaises(ValueError):
                observe(executable=wrong)
            for marker in env.values():
                Path(marker).touch()
                with self.assertRaises(ValueError):
                    observe()
                Path(marker).unlink()
