#!/usr/bin/env python3
import errno
import os
import pty
import select
import sys

args = sys.argv[1:]
if "--" not in args:
    raise SystemExit("usage: mock_tty.py [--input TEXT] -- CMD [ARGS...]")
sep = args.index("--")
opts, cmd = args[:sep], args[sep + 1:]
input_text = ""
i = 0
while i < len(opts):
    if opts[i] == "--input" and i + 1 < len(opts):
        input_text = opts[i + 1]
        i += 2
    else:
        raise SystemExit(f"unknown option: {opts[i]}")
pid, fd = pty.fork()
if pid == 0:
    os.execvp(cmd[0], cmd)  # noqa: S606
if input_text:
    os.write(fd, (input_text + "\n").encode())
out = bytearray()
while True:
    try:
        readable, _, _ = select.select([fd], [], [], 0.2)
        if not readable:
            done, _ = os.waitpid(pid, os.WNOHANG)
            if done:
                break
            continue
        chunk = os.read(fd, 4096)
        if not chunk:
            break
        out.extend(chunk)
    except OSError as exc:
        if exc.errno == errno.EIO:
            break
        raise
_, status = os.waitpid(pid, 0)
sys.stdout.buffer.write(bytes(out))
sys.stdout.buffer.flush()
if os.WIFEXITED(status):
    raise SystemExit(os.WEXITSTATUS(status))
raise SystemExit(128 + os.WTERMSIG(status))
