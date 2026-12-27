import json
import subprocess
import time
import unittest

from support import PI_VERSION, build_result, sandbox, screen


class FixtureContractTests(unittest.TestCase):
    def test_isolate(self):
        with sandbox() as s:
            before = {p for p in s.root.rglob("*") if p.is_file()}
            proc = s.run([str(s.wrapper), "echo", "--flag"])
            self.assertEqual(proc.returncode, 42, msg=proc.stdout + proc.stderr)
            after = {p for p in s.root.rglob("*") if p.is_file()}
            written = after - before
            self.assertTrue(written, "upstream echo child wrote nothing")
            for path in written:
                self.assertTrue(
                    path.is_relative_to(s.home),
                    f"write escaped temp home: {path}",
                )
            record = s.home / ".pi-fixture" / "echo.out"
            self.assertTrue(record.is_file(), "missing echo record")
            self.assertIn("echo --flag", record.read_text())
            self.assertEqual(s.env()["HOME"], str(s.home))

    def test_path_isolation(self):
        import shutil
        with sandbox() as s:
            env = s.env()
            self.assertEqual(shutil.which("pi", path=env["PATH"]), str(s.wrapper))
            self.assertEqual(shutil.which("bun", path=env["PATH"]), str(s.bun))
            self.assertNotIn("NODE_OPTIONS", env)
            self.assertTrue(env["XDG_DATA_HOME"].startswith(str(s.home)))

    def test_surface(self):
        with sandbox() as s:
            self.assertEqual(s.fixture_sources["wrapper"].read_bytes(), s.wrapper_bytes)
            self.assertEqual(s.current_version.read_text().strip(), "1.10.0")
            package = json.loads((s.package_root / "package.json").read_text())
            self.assertEqual(package["version"], PI_VERSION)
            self.assertEqual(package["version"], "1.10.0")
            self.assertTrue((s.export_html / "template.css").is_file())
            self.assertTrue((s.export_html / "template.js").is_file())
            for asset in s.worker_assets.values():
                self.assertTrue(asset.is_file(), f"missing worker asset {asset}")
            for name, path in s.conflicting_dependencies.items():
                self.assertTrue(path.is_dir(), f"missing dependency {name}")
            versions = {
                "a": "1.0.0",
                "b": "2.0.0",
                "hoisted": "3.0.0",
            }
            for name, version in versions.items():
                text = (s.conflicting_dependencies[name] / "index.js").read_text()
                self.assertIn(version, text)
            self.assertNotEqual(s.agent("a"), s.agent("b"))
            self.assertEqual(s.env(agent="b")["PI_CODING_AGENT_DIR"], str(s.agent("b")))
            for kind, sentinel in s.sentinels.items():
                self.assertTrue(sentinel.is_file(), f"missing {kind} sentinel")
                self.assertIn("writeFileSync", sentinel.read_text())

            revision = s.run([str(s.bun), "--revision"])
            self.assertEqual(revision.returncode, 0, revision.stderr)
            self.assertEqual(revision.stdout.strip(), "1.5.1-canary.1+bf1961009")
            failed = s.run(
                [str(s.bun), "build"],
                FAKE_BUN_STEP="compile",
                FAKE_BUN_FAIL="compile",
            )
            self.assertEqual(failed.returncode, 77)
            self.assertIn("failed at compile", failed.stderr)
            proc = subprocess.Popen(
                [str(s.bun), "build"],
                cwd=s.work,
                env=s.env(
                    FAKE_BUN_STEP="package",
                    FAKE_BUN_BARRIER="package",
                    FAKE_BUN_BARRIER_TIMEOUT="10",
                ),
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            try:
                entered = s.barrier_dir / "entered-package"
                deadline = time.time() + 5
                while not entered.exists() and time.time() < deadline:
                    time.sleep(0.02)
                self.assertTrue(entered.exists(), "fake bun barrier was not entered")
                self.assertIsNone(proc.poll(), "fake bun passed an unreleased barrier")
                s.release_barrier("package")
                out, err = proc.communicate(timeout=5)
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()
            self.assertEqual(proc.returncode, 0, out + err)

            tty = s.run(
                [str(s.mock_tty), "--", "sh", "-c", "test -t 0 && printf tty"]
            )
            self.assertEqual(tty.returncode, 0, tty.stderr)
            self.assertIn("tty", tty.stdout)
            size = s.run([str(s.mock_tty), "--size", "45x12", "--input", "y", "--", "sh", "-c", "stty size"])
            self.assertEqual(size.stdout.strip(), "12 45")
            ask = "stty size >/dev/null; sleep .1; printf 'Run this test? [y/N] '; read answer; echo got=$answer"
            for answer, expected in (("y", "got=y"), ("\n", "got="), ("\x04", "got=")):
                asked = s.run([str(s.mock_tty), "--input", answer, "--", "sh", "-c", ask])
                self.assertTrue(asked.stdout.rstrip().endswith(expected), asked.stdout)
            early = s.run([str(s.mock_tty), "--early", "typed\n", "--", "sh", "-c", "read answer; echo got=$answer"])
            self.assertIn("got=typed", early.stdout)

            rpc = s.run(
                [str(s.rpc_provider)],
                input='{"jsonrpc":"2.0","id":1,"method":"get_state"}\n',
            )
            self.assertEqual(rpc.returncode, 0, rpc.stderr)
            reply = json.loads(rpc.stdout)
            self.assertEqual(reply["id"], 1)
            self.assertTrue(reply["result"]["deterministic"])
            self.assertEqual(reply["result"]["method"], "get_state")
            logged = (s.home / ".pi-fixture" / "rpc.jsonl").read_text()
            self.assertIn("get_state", logged)

    def test_screen_model(self):
        self.assertEqual(screen("\u25d2 work\r\n\x1b[1A\r\x1b[2Kdone\x1b[0m\r\nend", 20), ["done", "end"])
        self.assertEqual(screen("abcdef", 4), ["abcd", "ef"])
        self.assertEqual(screen("abcdef\x1b[1A\r\x1b[J", 4), [""])
        self.assertEqual(screen("\u6f22\u5b57x", 4), ["\u6f22\u5b57", "x"])
        for output in ("\x1b[2J", "\x1b]0;title\x07", "\x07"):
            with self.assertRaises(AssertionError):
                screen(output, 20)

    def test_build_result(self):
        final = "Not activated. Test declined, 1m 05s"
        self.assertEqual(build_result(f"Compiled Pi 0.4s\n{final}\n"), ("Not activated", "Test declined"))
        for text in ("", f"{final}\nmore", f"{final}\n{final}", "Not activated. Test declined"):
            with self.assertRaises(AssertionError):
                build_result(text)


if __name__ == "__main__":
    unittest.main()
