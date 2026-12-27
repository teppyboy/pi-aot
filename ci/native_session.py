"""Opt-in session check for a disposable, already enrolled CI profile."""
import contextlib
import errno
import json
import os
import queue
import re
import shutil
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

ESCAPE = re.compile(r'\x1b\[[0-?]*[ -/]*[@-~]')
COLOR = re.compile(rb'\x1b\[(?:[0-9;]*;)?(?:3[0-8]|4[0-8]|9[0-7]|10[0-7])(?:;[0-9;]*)?m')
LINE = re.compile(r'Run this test\? \[y/N\] ')
# The question is drawn before the choices, so wait for both.
WIDGET = re.compile(r'Run this test\?\s.*?Yes\s+/\s.*?No', re.S)
ACTIVE = re.compile(r'Build active\. [1-9]\d* extensions? compiled in, (?:\d+\.\ds|\d+m \d\ds)')
TOOL = 'latency_min'
RESULT = 'latency_min: 13.00 ms'
CALL = 'call_native'


def _asked(text, line):
    return (LINE if line else WIDGET).search(ESCAPE.sub('', text))


def _unix(command, root, env, *, line=False):
    if sys.platform == 'win32':
        raise RuntimeError('Unix terminal required')
    import pty
    import select
    import termios

    pid, fd = pty.fork()
    if not pid:
        try:
            termios.tcsetwinsize(0, (40, 100))
            os.chdir(root)
            os.execve(command[0], command, env)  # noqa: S606 - exec the verified manager directly
        finally:
            os._exit(127)
    deadline = time.monotonic() + 600
    tail = b''
    approved = False
    try:
        while select.select([fd], [], [], max(0, deadline - time.monotonic()))[0]:
            try:
                data = os.read(fd, 4096)
            except OSError as exc:
                if exc.errno != errno.EIO:
                    raise
                break
            if not data:
                break
            tail = tail[-16384:] + data
            if not approved and _asked(tail.decode(errors='replace'), line):
                os.write(fd, b'y\n' if line else b'y')
                approved = True
        else:
            raise TimeoutError('rebuild terminal timed out')
    except BaseException:
        with contextlib.suppress(ProcessLookupError):
            os.killpg(pid, 9)
        raise
    finally:
        os.close(fd)
        _, status = os.waitpid(pid, 0)
    if status or not approved:
        raise RuntimeError(f'rebuild failed or missing consent prompt: {status}: {tail[-2000:]!r}')
    return tail


def rebuild(manager, root, env, *, line=False):
    """Approve one rebuild in the framed prompt, or in the line prompt of a dumb terminal."""
    env = dict(env, NO_COLOR='1', TERM='dumb' if line else 'xterm-256color')
    if os.name != 'nt':
        env['LANG'] = 'C.UTF-8'
        _ready(_unix([manager, 'rebuild'], root, env, line=line), plain=line)
        return
    # A new console hides both the helper traceback and the manager's stderr.
    log = root / 'rebuild.log'
    with log.open('wb') as output:
        result = subprocess.run([sys.executable, __file__, manager, str(int(line))],
                                cwd=root, env=env, stdout=output, stderr=subprocess.STDOUT,
                                creationflags=subprocess.CREATE_NEW_CONSOLE, timeout=630)
    if result.returncode:
        raise RuntimeError(f'Windows rebuild failed: {log.read_bytes()[-4000:]!r}')
    _ready(log.read_bytes(), plain=True)


def _ready(output, *, plain):
    """Require activation as the last line. NO_COLOR is always set, and plain output has no codes."""
    if COLOR.search(output) or (plain and b'\x1b' in output):
        raise RuntimeError(f'unexpected terminal codes: {output[-2000:]!r}')
    lines = [line.strip() for line in ESCAPE.sub('', output.decode(errors='replace')).splitlines() if line.strip()]
    last = lines[-1] if lines else ''
    if not ACTIVE.fullmatch(last if plain else last.removeprefix('└').strip()):
        raise RuntimeError(f'expected an active build as the last line: {last!r}')


def _windows(manager, line):
    # Run in a fresh console, never inject input into the caller's console.
    if sys.platform != 'win32':
        raise RuntimeError('Windows console required')
    import ctypes as c
    import msvcrt
    from ctypes import wintypes as w

    kernel = c.WinDLL('kernel32', use_last_error=True)
    with contextlib.ExitStack() as stack:
        def handle(device):
            fd = os.open(device, os.O_RDWR)
            stack.callback(os.close, fd)
            return w.HANDLE(msvcrt.get_osfhandle(fd))

        output = handle('CONOUT$')
        source = handle('CONIN$')
        buf = c.create_unicode_buffer(65536)
        count = w.DWORD()
        proc = subprocess.Popen([manager, 'rebuild'], stdout=sys.stdout, stderr=sys.stderr)
        try:
            deadline = time.monotonic() + 600
            while proc.poll() is None and time.monotonic() < deadline:
                if not kernel.ReadConsoleOutputCharacterW(output, buf, len(buf), 0, c.byref(count)):
                    raise c.WinError(c.get_last_error())
                # Rows arrive as one string, padded with spaces to the console width.
                if _asked(buf[:count.value], line):
                    # INPUT_RECORD: KEY_EVENT, key down, repeat, VK/scan, UTF-16, modifiers.
                    import struct
                    typed = ((89, 121), (13, 13)) if line else ((89, 121),)
                    keys = b''.join(struct.pack('<H2xiHHHHI', 1, down, 1, vk, 0, ch, 0)
                                    for vk, ch in typed for down in (1, 0))
                    total = 2 * len(typed)
                    if not kernel.WriteConsoleInputW(source, keys, total, c.byref(count)) or count.value != total:
                        raise RuntimeError('console input failed')
                    if proc.wait(timeout=max(1, deadline - time.monotonic())):
                        raise RuntimeError('rebuild failed')
                    return
                time.sleep(.1)
            raise RuntimeError(f'missing Windows consent prompt (exit {proc.returncode})')
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()


class _Server(HTTPServer):
    turn = 0


class _Provider(BaseHTTPRequestHandler):
    def log_message(self, format, *args):
        pass

    def do_POST(self):
        self.connection.settimeout(10)
        try:
            size = int(self.headers.get('Content-Length', '0'))
            if not 0 < size <= 4_000_000:
                raise ValueError('invalid request size')
            body = json.loads(self.rfile.read(size))
        except (ValueError, TimeoutError):
            self.send_error(400)
            return
        assert isinstance(self.server, _Server)
        turn = self.server.turn
        self.server.turn += 1
        last = body['messages'][-1]
        if (self.path != '/v1/chat/completions' or body.get('stream') is not True
                or body['model'] != 'deterministic' or turn not in (0, 1)
                or not any(t['function']['name'] == TOOL for t in body['tools'])
                or (turn == 0 and last['role'] != 'user')
                or (turn == 1 and (last['role'] != 'tool' or last['tool_call_id'] != CALL
                                   or RESULT not in last['content']))):
            self.send_error(400)
            return
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        call = {'index': 0, 'id': CALL, 'type': 'function',
                'function': {'name': TOOL, 'arguments': '{}'}}
        deltas = [{'content': 'native '}, {'content': 'ok'}] if turn else [{'tool_calls': [call]}]
        for delta in [{'role': 'assistant'}, *deltas, {}]:
            finish = None if delta else ('stop' if turn else 'tool_calls')
            chunk = {'id': f'chatcmpl-{turn}', 'object': 'chat.completion.chunk', 'created': 1,
                     'model': 'deterministic', 'choices': [{'index': 0, 'delta': delta, 'finish_reason': finish}]}
            self.wfile.write(f'data: {json.dumps(chunk)}\n\n'.encode())
        self.wfile.write(b'data: [DONE]\n\n')


def _trace(events):
    trace = []
    for event in events:
        kind = event['type']
        update = event.get('assistantMessageEvent', {})
        if (kind == 'error' or update.get('type') == 'error'
                or event.get('message', {}).get('stopReason') in ('aborted', 'error')):
            raise ValueError('RPC stream failed')
        if kind in ('tool_execution_start', 'tool_execution_end'):
            trace.append((kind, event['toolName'], event['toolCallId']))
            if kind == 'tool_execution_end' and (event.get('isError') is not False or
                    event['result']['content'] != [{'type': 'text', 'text': RESULT}]):
                raise ValueError('wrong fixture tool result')
        if kind == 'message_update' and update.get('type') == 'text_delta':
            trace.append(update['delta'])
    if trace != [('tool_execution_start', TOOL, CALL), ('tool_execution_end', TOOL, CALL), 'native ', 'ok']:
        raise ValueError('missing tool execution or streaming reply')


def _dispatch(expected, actual):
    def paths(items):
        return sorted(os.path.normcase(p.removeprefix('\\\\?\\')) for p in items)
    if len(set(expected)) != 25 or paths(expected) != paths(actual):
        raise ValueError('wrong embedded fixture dispatch')


def _rpc(command, env, root):
    args = ['--mode', 'rpc', '--no-session', '--no-context-files', '--no-skills',
            '--offline', '--model', 'local/deterministic']
    proc = subprocess.Popen([*command, *args], cwd=root, env=env, stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE, start_new_session=os.name != 'nt')
    assert proc.stdin and proc.stdout
    commands = []
    lines = queue.Queue()
    deadline = time.monotonic() + 120

    def read():
        assert proc.stdout
        for line in proc.stdout:
            lines.put(line)
        lines.put(None)

    def receive():
        raw = lines.get(timeout=max(0, deadline - time.monotonic()))
        if not raw:
            raise RuntimeError('unexpected RPC EOF')
        try:
            return json.loads(raw)
        except ValueError as exc:
            raise ValueError('non-JSON RPC stdout') from exc

    events = []
    try:
        threading.Thread(target=read, daemon=True).start()
        for name in ('get_state', 'get_commands', 'prompt'):
            request = {'id': name, 'type': name}
            if name == 'prompt':
                request['message'] = 'Report minimum latency'
            proc.stdin.write(json.dumps(request).encode() + b'\n')
            proc.stdin.flush()
            while True:
                event = receive()
                if event['type'] == 'response':
                    if event['id'] != name or event['command'] != name or event['success'] is not True:
                        raise ValueError(f'invalid {name} response')
                    break
                events.append(event)
            if name == 'get_state' and event['data']['model']['id'] != 'deterministic':
                raise ValueError('wrong RPC model')
            if name == 'get_commands':
                commands = event['data']['commands']
        while not any(e['type'] == 'agent_end' for e in events):
            events.append(receive())
        _trace(events)
        proc.stdin.close()
        if proc.wait(timeout=15):
            raise RuntimeError('RPC exited unsuccessfully')
        return commands
    finally:
        if proc.poll() is None:
            if os.name == 'nt':
                subprocess.run(['taskkill', '/F', '/T', '/PID', str(proc.pid)], timeout=10)
            else:
                os.killpg(proc.pid, 9)
            proc.wait(timeout=10)
        proc.stdin.close()
        proc.stdout.close()


def verify_session(manager: Path, official: Path, agent: Path, env: dict, root: Path):
    from benchmark.fixture import materialize

    if agent.is_symlink() or agent.resolve() != Path(env['PI_CODING_AGENT_DIR']).resolve():
        raise ValueError('unexpected agent directory')
    agent.mkdir(exist_ok=True, parents=True)
    if any((agent / name).exists() for name in ('extensions', 'packages', 'settings.json')):
        raise ValueError('expected an empty synthetic extension profile')
    fixture = root / 'fixture'
    if materialize(fixture) != 'a4a6d173633ba45a614aef9b249ce57a38a46e0566c9ce43e1605e9fc4cb83fb':
        raise ValueError('fixture bytes differ from the reviewed extension corpus')
    try:
        expected = json.loads((fixture / 'registration.json').read_bytes())
    except (OSError, ValueError) as exc:
        raise RuntimeError('cannot read fixture registration') from exc
    for source in (fixture / 'agent').iterdir():
        target = agent / source.name
        if target.is_symlink():
            raise ValueError('unexpected fixture symlink')
        if source.is_dir():
            if target.exists() and any(target.iterdir()):
                raise ValueError('nonempty fixture destination')
            shutil.copytree(source, target, dirs_exist_ok=True)
        else:
            shutil.copyfile(source, target)
    entries = [str((agent / Path(e['source']).relative_to('agent')).resolve(strict=True))
               for e in expected['entries']]
    with _Server(('127.0.0.1', 0), _Provider) as provider:
        models = agent / 'models.json'
        models.write_bytes(models.read_bytes().replace(b'127.0.0.1:1/', f'127.0.0.1:{provider.server_port}/'.encode()))
        rebuild(manager, root, env)
        threading.Thread(target=provider.serve_forever, daemon=True).start()
        try:
            baseline = None
            node = shutil.which('node', path=env['PATH'])
            original = [node, official] if official.suffix == '.js' and node else [official]
            for name, command in [('official', original), ('aot', [manager, 'run', '--'])]:
                registration = root / f'{name}.json'
                launch = root / f'{name}-launch.json'
                dispatch = root / f'{name}-dispatch.jsonl'
                child = dict(env, PI_AOT_BENCH_REGISTRATION_FILE=str(registration),
                             PI_AOT_BENCH_LAUNCH_FILE=str(launch), PI_AOT_BENCH_DISPATCH_FILE=str(dispatch))
                provider.turn = 0
                if name == 'aot':
                    child['PI_AOT_TRACE'] = '1'
                commands = _rpc(command, child, root)
                if provider.turn != 2:
                    raise ValueError('expected two local provider turns')
                tools = json.loads(registration.read_bytes())['tools']
                names = [c['name'] for c in commands if c['source'] == 'extension']
                for key, observed in [('tools', tools), ('commands', names)]:
                    if len(set(observed)) != len(observed) or not set(expected[key]) <= set(observed):
                        raise ValueError(f'invalid fixture {key}')
                observed = tools, [(c['name'], c['source']) for c in commands]
                if name == 'official':
                    if launch.exists() or dispatch.exists():
                        raise ValueError('official baseline used AOT')
                    baseline = observed
                else:
                    if observed != baseline:
                        raise ValueError('registration differs from official Pi')
                    report = json.loads(launch.read_bytes())
                    if report['mode'] != 'aot' or not re.fullmatch('[0-9a-f]{64}', report['artifact']):
                        raise ValueError('missing AOT selection')
                    _dispatch(entries, report['embedded'])
                    _dispatch(entries, [json.loads(line) for line in dispatch.read_bytes().splitlines()])
        finally:
            provider.shutdown()


if __name__ == '__main__' and os.name == 'nt':
    _windows(sys.argv[1], bool(int(sys.argv[2])))
