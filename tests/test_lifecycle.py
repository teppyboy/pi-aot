import json
import subprocess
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
        self.registered = True
        self.update = True
        self.pending = False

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
                    self.active.write_text('{"current":null}')
                    out = 'previous generation no longer matches current inputs; using official Pi'
                case ['status']:
                    out = 'holds: generation=false compiler=false\npending: none (fixture)\nrecovery: none\n'
                case ['uninstall']:
                    self.active.unlink()
                    self.active.parent.rmdir()
                    self.registered = False
                case _:
                    self.fail(argv)
        return subprocess.CompletedProcess(argv, 0, out, '')

    def verify(self):
        def rebuild(manager, root, env, *, require_prompt):
            self.assertFalse(require_prompt)
            if not self.pending:
                self.active.write_text('{"current":"approved"}')

        with patch.object(lifecycle.sys, 'platform', 'linux'), patch.object(
            subprocess, 'run', side_effect=self.run_fixture
        ), patch.object(lifecycle, 'rebuild', side_effect=rebuild) as interactive:
            lifecycle.verify_lifecycle(*self.args)
            interactive.assert_called_once()

    def test_hosted_only(self):
        self.env['RUNNER_ENVIRONMENT'] = 'self-hosted'
        with patch.object(subprocess, 'run') as run, self.assertRaises(RuntimeError):
            lifecycle.verify_lifecycle(*self.args)
        run.assert_not_called()

    def test_success(self):
        self.verify()
        self.assertFalse(self.registered)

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
