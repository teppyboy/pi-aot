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
import sys, tty
line, wanted = sys.argv[1] == 'line', sys.argv[2]
with open('/dev/tty', 'r+b', buffering=0) as term:
    if not line:
        tty.setraw(term)
    term.write(b'Run this test? [y/N] ' if line else
               '\\x1b[36m\u25c6\\x1b[39m  Run this test?\\r\\n\u2502  \u25cb Yes \\x1b[2m / \\x1b[0m\u25cf No \\r\\n'.encode())
    assert term.read(1) == b'y'
    if line:
        assert term.read(1) == b'\\n'
exit(wanted == 'fail')
'''
            def run(source, *args, **options):
                return session._unix([sys.executable, '-c', source, *args], Path(tmp), {'HOME': tmp}, **options)

            run(code, 'line', '', line=True)
            run(code, 'widget', '')
            for source, args in ((code, ('widget', 'fail')), ('pass', ()), ('print("Run this test?")', ()),
                                 ('exit(1)', ())):
                with self.assertRaises(RuntimeError):
                    run(source, *args)

    def test_prompt_forms(self):
        framed = '\u25c6  Run this test?' + ' ' * 100 + '\u2502  \u25cb Yes  / \u25cf No'
        self.assertTrue(session._asked(framed, False))
        self.assertTrue(session._asked('Run this test? [y/N]    ', True))
        self.assertFalse(session._asked(framed, True))
        self.assertFalse(session._asked('Run this test? [y/N] ', False))
        self.assertFalse(session._asked(framed.partition('/')[0], False))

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
        final = 'Build active. 25 extensions compiled in, 16.9s'
        session._ready(f'Compiled Pi 9.1s\r\n{final}\r\n'.encode(), plain=True)
        session._ready(f'\x1b[2K\r\u2502\r\n\u2514  {final}\r\n\x1b[?25h'.encode(), plain=False)
        for output in ('', final.replace('active', 'already active'), final.replace('25', '0'),
                       final.replace(' 25 extensions compiled in,', ''), f'{final}\nmore',
                       'Not activated. Test declined, 3.2s', f'Extensions {final}'):
            for plain in (True, False):
                with self.subTest(output=output, plain=plain), self.assertRaises(RuntimeError):
                    session._ready(output.encode(), plain=plain)
        for output, plain in ((f'\x1b[2K{final}', True), (f'\u2514  {final}', True), (f'\u2514  \x1b[1;32m{final}', False)):
            with self.subTest(output=output), self.assertRaises(RuntimeError):
                session._ready(output.encode(), plain=plain)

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
