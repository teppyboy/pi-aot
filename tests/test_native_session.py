import http.client
import json
import os
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from ci import native_session as session


class NativeSession(unittest.TestCase):
    @unittest.skipUnless(os.name == 'posix', 'Unix PTY')
    def test_controlling_terminal(self):
        with tempfile.TemporaryDirectory() as tmp:
            code = '''
import os
with open('/dev/tty', 'wb', buffering=0) as tty:
    tty.write(b'Approve this probe? [y/N] ')
with open('/dev/tty') as tty:
    assert tty.readline() == 'y\\n'
'''
            session._unix([sys.executable, '-c', code], Path(tmp), {'HOME': tmp})
            with self.assertRaises(RuntimeError):
                session._unix([sys.executable, '-c', 'pass'], Path(tmp), {'HOME': tmp})
            session._unix([sys.executable, '-c', code], Path(tmp), {'HOME': tmp}, require_prompt=False)
            session._unix([sys.executable, '-c', 'pass'], Path(tmp), {'HOME': tmp}, require_prompt=False)
            with self.assertRaises(RuntimeError):
                session._unix([sys.executable, '-c', 'exit(1)'], Path(tmp), {'HOME': tmp}, require_prompt=False)

    def test_session_with_synthetic_rpc(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            agent = root / 'agent'
            env = {'PI_CODING_AGENT_DIR': str(agent), 'PATH': ''}

            def rpc(command, child, cwd):
                data = json.loads((cwd / 'fixture/registration.json').read_bytes())
                Path(child['PI_AOT_BENCH_REGISTRATION_FILE']).write_text(json.dumps({'tools': data['tools']}))
                if command[1:] == ['run', '--']:
                    paths = [str((cwd / e['source']).resolve()) for e in data['entries']]
                    Path(child['PI_AOT_BENCH_LAUNCH_FILE']).write_text(json.dumps({
                        'mode': 'aot', 'artifact': '0' * 64, 'embedded': paths}))
                    Path(child['PI_AOT_BENCH_DISPATCH_FILE']).write_text('\n'.join(map(json.dumps, paths)))
                url = json.loads((agent / 'models.json').read_bytes())['providers']['local']['baseUrl']
                for last, expected in [({'role': 'user'}, 'call_native'),
                                       ({'role': 'tool', 'tool_call_id': 'call_native',
                                         'content': 'latency_min: 13.00 ms'}, 'native ')]:
                    conn = http.client.HTTPConnection(url.split('/')[2], timeout=5)
                    conn.request('POST', '/v1/chat/completions', json.dumps({
                        'stream': True, 'model': 'deterministic', 'messages': [last],
                        'tools': [{'function': {'name': 'latency_min'}}]}))
                    reply = conn.getresponse()
                    self.assertEqual(reply.status, 200)
                    self.assertIn(expected, reply.read().decode())
                    conn.close()
                return [{'name': name, 'source': 'extension'} for name in data['commands']]

            with patch.object(session, '_rpc', rpc), patch.object(session, 'rebuild'):
                session.verify_session(root / 'manager', root / 'official', agent, env, root)

    def test_native_result(self):
        session._ready(b'Validate\r\nReady  25 embedded  1.2s\r\n')
        for output in (b'', b'Pending  25 embedded', b'Ready', b'\x1b[32mReady  25 embedded'):
            with self.assertRaises(RuntimeError):
                session._ready(output)

    def test_dispatch_requires_every_factory_once(self):
        paths = [str(Path('agent', str(i))) for i in range(25)]
        session._dispatch(paths, paths[::-1])
        for wrong in ([], paths[:-1], paths + paths[:1], paths[1:] + paths[1:2]):
            with self.assertRaises(ValueError):
                session._dispatch(paths, wrong)

    def test_tool_and_stream(self):
        tool = {'toolName': 'latency_min', 'toolCallId': 'call_native'}
        events = [{'type': 'tool_execution_start', **tool},
                  {'type': 'tool_execution_end', **tool, 'isError': False,
                   'result': {'content': [{'type': 'text', 'text': 'latency_min: 13.00 ms'}]}},
                  *[{'type': 'message_update', 'assistantMessageEvent':
                     {'type': 'text_delta', 'delta': part}} for part in ('native ', 'ok')]]
        session._trace(events)
        for index in range(len(events)):
            with self.assertRaises(ValueError):
                session._trace(events[:index] + events[index + 1:])
        events[1]['isError'] = True
        with self.assertRaises(ValueError):
            session._trace(events)
