#!/usr/bin/env python3
"""Run a command on its own terminal and answer the permission question, if it asks."""
import argparse
import errno
import os
import pty
import re
import select
import sys
import termios
import time

if sys.platform == "win32":
    raise SystemExit("needs a Unix terminal")

ESCAPE = re.compile(rb"\x1b\[[0-?]*[ -/]*[@-~]")
LINE = re.compile(rb"Run this test\? \[y/N\] ")
# Wait for the choices: the question is drawn before them.
WIDGET = re.compile(rb"Run this test\?\s.*?Yes\s+/\s.*?No", re.S)

parser = argparse.ArgumentParser()
parser.add_argument("--input", help="answer; a newline is the Enter key")
parser.add_argument("--early", default="", help="typed before the command starts")
parser.add_argument("--size", default="80x24", help="COLUMNSxROWS")
parser.add_argument("command", nargs="+")
args = parser.parse_args()
columns, rows = map(int, args.size.split("x"))

ready, go = os.pipe()
pid, fd = pty.fork()
if pid == 0:
    os.close(go)
    termios.tcsetwinsize(0, (rows, columns))
    os.read(ready, 1)
    os.close(ready)
    os.execvp(args.command[0], args.command)  # noqa: S606
os.close(ready)
os.write(fd, args.early.encode())
os.close(go)

answer = args.input
out = bytearray()
status = None
while True:
    if not select.select([fd], [], [], 0.2)[0]:
        # A background child can keep the terminal open after the command exits.
        done, code = os.waitpid(pid, os.WNOHANG)
        if done:
            status = code
            break
        continue
    try:
        chunk = os.read(fd, 4096)
    except OSError as exc:
        if exc.errno != errno.EIO:
            raise
        # No terminal is open now. A redirected command may still open /dev/tty to ask.
        done, code = os.waitpid(pid, os.WNOHANG)
        if done:
            status = code
            break
        time.sleep(0.02)
        continue
    if not chunk:
        break
    out.extend(chunk)
    if answer is not None:
        seen = ESCAPE.sub(b"", out[-16384:])
        line = LINE.search(seen)
        if line or WIDGET.search(seen):
            keys = answer.replace("\n", "\r") or "\r"
            if line and keys[-1] not in "\r\x03\x04":
                keys += "\r"
            os.write(fd, keys.encode())
            answer = None
if status is None:
    _, status = os.waitpid(pid, 0)
sys.stdout.buffer.write(bytes(out))
sys.stdout.buffer.flush()
if os.WIFEXITED(status):
    raise SystemExit(os.WEXITSTATUS(status))
raise SystemExit(128 + os.WTERMSIG(status))
