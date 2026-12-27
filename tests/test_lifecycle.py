import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import ci.lifecycle as lifecycle


class LifecycleTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        home = Path(tmp.name).resolve()
        self.agent = home / 'agent'
        self.agent.mkdir()
        self.settings = self.agent / 'settings.json'
        self.settings.write_text('{}')
        self.official = home / 'official'
        self.official.write_bytes(b'fixture')
        self.active = home / 'state/profiles/fixture/active.json'
        self.active.parent.mkdir(parents=True)
        self.active.write_text(json.dumps({'current': 'approved'}))
        self.env = {
            'HOME': str(home), 'USERPROFILE': str(home), 'PI_AOT_HOME': str(home / 'state'),
            'PI_CODING_AGENT_DIR': str(self.agent), 'GITHUB_ACTIONS': 'true',
            'RUNNER_ENVIRONMENT': 'github-hosted',
        }
        self.args = (home / 'manager', self.official, self.agent, self.env, home / 'work')
        self.clone = self.agent / 'git/fixture/prompts/lifecycle.md'
        self.consent = self.active.with_name('consent.json')
        self.consent.write_text('{}')
        self.status = 'Compiled build active\n\nNothing to do. More with --verbose.\n'
        self.registered = True
        self.update = True
        self.pending = False
        self.restored = False

    def run_fixture(self, argv, **kwargs):
        out = ''
        if argv[0] == 'systemctl':
            out = 'pi-aot-daily.timer active' if self.registered else ''
        elif argv[0] == self.args[0]:
            match argv[1:]:
                case ['run', '--', 'install', _]:
                    self.clone.parent.mkdir(parents=True)
                    self.clone.write_text('first\n')
                case ['run', '--', 'update', '--extension', _]:
                    if self.update:
                        self.clone.write_text('second\n')
                case ['run', '--', 'remove', _]:
                    self.clone.unlink()
                case ['rollback']:
                    current = 'older' if self.restored else None
                    self.active.write_text(json.dumps({'current': current, 'previous': 'approved'}))
                    out = ('Previous build restored\n  Build       older\n\nDone.\n' if self.restored
                           else 'Using official Pi\n  It no longer matches.\n\nRun pi-aot rebuild.\n')
                case ['status']:
                    out = self.status
                case ['uninstall']:
                    self.active.unlink()
                    self.consent.unlink(missing_ok=True)
                    self.active.parent.rmdir()
                    self.registered = False
                case _:
                    self.fail(argv)
        return subprocess.CompletedProcess(argv, 0, out, '')

    def verify(self):
        def rebuild(manager, root, env, *, line):
            self.assertTrue(line)
            self.assertFalse(self.consent.exists(), 'the rebuild must ask again')
            if self.pending:
                self.active.write_text('{"current":null}')
            else:
                self.active.write_text('{"current":"approved"}')

        with patch.object(lifecycle.sys, 'platform', 'linux'), patch.object(
            subprocess, 'run', side_effect=self.run_fixture
        ), patch.object(lifecycle, 'verify_shim_path', side_effect=lambda *args: args[-1](self.env)), \
                patch.object(lifecycle, 'verify_damage') as damage, \
                patch.object(lifecycle, 'rebuild', side_effect=rebuild) as interactive:
            lifecycle.verify_lifecycle(*self.args)
            damage.assert_called_once()
            interactive.assert_called_once()

    def test_hosted_only(self):
        self.env['RUNNER_ENVIRONMENT'] = 'self-hosted'
        with patch.object(subprocess, 'run') as run, self.assertRaises(RuntimeError):
            lifecycle.verify_lifecycle(*self.args)
        run.assert_not_called()

    def test_success(self):
        self.verify()
        self.assertFalse(self.registered)

    def test_restored_build(self):
        self.restored = True
        self.verify()

    def test_status_needing_action(self):
        for status in ('Compiled build active\n\nRun pi-aot rebuild.\n',
                       'Compiled build on hold\n\nNothing to do.\n', 'Nothing to do.\nCompiled build active\n'):
            self.status = status
            with self.subTest(status=status), self.assertRaisesRegex(RuntimeError, 'initial profile'):
                self.verify()

    def test_noop_update(self):
        self.update = False
        with self.assertRaisesRegex(RuntimeError, 'update'):
            self.verify()

    def test_unapproved_rebuild(self):
        self.pending = True
        with self.assertRaisesRegex(RuntimeError, 'rebuild'):
            self.verify()

    def test_missing_scheduler(self):
        self.registered = False
        with self.assertRaisesRegex(RuntimeError, 'scheduler'):
            self.verify()


# A stand-in manager. BREAK names the one thing it does wrong.
MANAGER = r'''
import os, pathlib, sys
state, fault = pathlib.Path(os.environ['PI_AOT_HOME']), os.environ.get('BREAK')
rc = pathlib.Path(os.environ['HOME'], '.bashrc')
shim, record = state / 'bin/pi', state / 'shim-path.json'
block = f'\n# pi-aot shim PATH\nPATH="{shim.parent}:$PATH"\n# end pi-aot shim PATH\n'.encode()
if sys.argv[1:] == ['shim', 'install']:
    if shim.exists():
        if fault == 'repeat':
            rc.write_bytes(rc.read_bytes() + block)
        print('Shim already installed\n\n' + ('Open a new terminal' if fault == 'notice' else 'Nothing changed.'))
    else:
        shim.parent.mkdir(parents=True, exist_ok=True)
        shim.write_text('#!/bin/sh\necho 1.2.3\n')
        shim.chmod(0o700)
        record.write_text('{}')
        if fault != 'path':
            rc.write_bytes(rc.read_bytes() + block)
        print('Shim installed\n\nPATH updated\n\nOpen a new terminal, then run pi.')
else:
    shim.unlink()
    record.unlink()
    if fault != 'remove':
        rc.write_bytes(rc.read_bytes().replace(block, b'\n' if fault == 'newline' else b''))
    if fault == 'mode':
        rc.chmod(0o600)
    print('Shim removed\n\nPATH entry removed\n\nDone.')
'''


@unittest.skipUnless(sys.platform == 'linux', 'uses bash on Linux')
class ShimPathTests(unittest.TestCase):
    def verify(self, **extra):
        with tempfile.TemporaryDirectory(prefix='shim path ') as tmp:
            root = Path(tmp).resolve()
            manager, official = root / 'manager', root / 'official/pi'
            manager.write_text(f'#!{sys.executable}\n{MANAGER}')
            official.parent.mkdir()
            official.write_text('#!/bin/sh\necho 1.2.3\n')
            for file in (manager, official):
                file.chmod(0o700)
            env = {'HOME': str(root), 'PI_AOT_HOME': str(root / 'state'), 'GITHUB_ACTIONS': 'true',
                   'RUNNER_ENVIRONMENT': 'github-hosted',
                   'PATH': os.pathsep.join([str(official.parent), os.defpath]), **extra}

            def run(*args, env=env, **options):
                return subprocess.run(list(args), cwd=root, env=env, check=True, timeout=30, text=True,
                                      stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                      stderr=subprocess.DEVNULL, **options).stdout

            removals = []

            def uninstall(child):
                removals.append(child['SHELL'])
                run(manager, 'uninstall', env=child)

            lifecycle.verify_shim_path(manager, official, env, run, uninstall)
            self.assertEqual(removals, ['/bin/bash'])

    def test_round_trip(self):
        self.verify()

    def test_faults(self):
        for fault, message in (('path', 'new terminal'), ('repeat', 'second shim install'),
                               ('notice', 'repeated its notice'), ('remove', 'did not restore'),
                               ('newline', 'did not restore'), ('mode', 'did not restore')):
            with self.subTest(fault=fault), self.assertRaisesRegex(RuntimeError, message):
                self.verify(BREAK=fault)

    def test_refuses_real_home_and_other_hosts(self):
        with self.assertRaisesRegex(RuntimeError, 'disposable'):
            self.verify(RUNNER_ENVIRONMENT='self-hosted')
        with patch.object(lifecycle.Path, 'home', return_value=Path('/nonexistent')), \
                self.assertRaisesRegex(RuntimeError, 'synthetic home'):
            self.verify(HOME='/nonexistent')
