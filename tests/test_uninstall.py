import json
import os
import subprocess
import unittest

from support import sandbox
from test_profiles import Harness


class UninstallTests(unittest.TestCase):
    def test_retry_after_foreign_scheduler_definition(self):
        with sandbox() as s:
            h = Harness(s)
            setup = h.setup("a")
            self.assertEqual(setup.returncode, 0, setup.stderr)
            profile = h.profile_state("a")
            registry = h.state_root() / "registry.json"
            task = s.home / ".config/systemd/user/pi-aot-daily.timer"
            original = task.read_bytes()
            task.write_bytes(b"foreign")
            cmd = [str(h.launcher), "uninstall"]
            self.assertNotEqual(s.run(cmd, agent="a").returncode, 0)
            self.assertEqual(task.read_bytes(), b"foreign")
            self.assertEqual(json.loads(registry.read_text())[0]["id"], profile.name)
            task.write_bytes(original)
            retry = s.run(cmd, agent="a")
            self.assertEqual(retry.returncode, 0, retry.stderr)
            self.assertFalse(task.exists())
            self.assertFalse(profile.exists())
            self.assertFalse(json.loads(registry.read_text()))

    def test_lease_then_interrupted_generation_removal(self):
        import fcntl

        with sandbox() as s:
            h = Harness(s)
            setup = h.setup("a")
            self.assertEqual(setup.returncode, 0, setup.stderr)
            profile = h.profile_state("a")
            generation = next((profile / "generations").iterdir())
            manifest = generation / ".pi-aot-generation.json"
            cmd = [str(h.launcher), "uninstall"]
            with manifest.open() as lease:
                fcntl.flock(lease, fcntl.LOCK_SH)
                blocked = s.run(cmd, agent="a")
                self.assertNotEqual(blocked.returncode, 0)
                self.assertIn("close active Pi sessions", blocked.stderr)
                self.assertTrue((profile / "active.json").exists())
            foreign = generation / "foreign.txt"
            foreign.write_text("keep")
            self.assertNotEqual(s.run(cmd, agent="a").returncode, 0)
            self.assertEqual(foreign.read_text(), "keep")
            self.assertTrue(manifest.is_file())
            foreign.unlink()
            retry = s.run(cmd, agent="a")
            self.assertEqual(retry.returncode, 0, retry.stderr)
            self.assertFalse(profile.exists())

    def test_unlink_staged_dependencies_without_following(self):
        with sandbox() as s:
            h = Harness(s)
            setup = h.setup("a")
            self.assertEqual(setup.returncode, 0, setup.stderr)
            stage = h.profile_state("a") / "stage"
            (stage / "dist/bun/PI_AOT_DIRECT_BOOTSTRAP_V1.js").write_text("// generated")
            dependency = s.root / "dependency"
            dependency.mkdir()
            sentinel = dependency / "user-file"
            sentinel.write_text("keep")
            (stage / "node_modules").symlink_to(dependency, target_is_directory=True)
            result = s.run([str(h.launcher), "uninstall"], agent="a")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(sentinel.read_text(), "keep")

    def test_nested_foreign_file_and_stale_sibling(self):
        with sandbox() as s:
            h = Harness(s)
            for agent in ("a", "b"):
                self.assertEqual(h.setup(agent).returncode, 0)
            foreign = h.profile_state("a") / "stage/src/foreign.txt"
            foreign.write_text("keep")
            cmd = [str(h.launcher), "uninstall"]
            self.assertNotEqual(s.run(cmd, agent="a").returncode, 0)
            self.assertEqual(foreign.read_text(), "keep")
            foreign.unlink()
            s.agent("b").rename(s.root / "gone")
            retry = s.run(cmd, agent="a")
            self.assertEqual(retry.returncode, 0, retry.stderr)

    def test_theme_only_owns_json(self):
        with sandbox() as s:
            h = Harness(s)
            upstream = s.package_root / "dist/modes/interactive/theme/theme.js"
            upstream.parent.mkdir(parents=True, exist_ok=True)
            upstream.write_text("// upstream")
            self.assertEqual(h.setup("a").returncode, 0)
            foreign = h.profile_state("a") / "stage/out/theme/theme.js"
            foreign.parent.mkdir(parents=True, exist_ok=True)
            foreign.write_text("keep")
            result = s.run([str(h.launcher), "uninstall"], agent="a")
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(foreign.read_text(), "keep")

    def test_remove_shim_without_upstream(self):
        with sandbox() as s:
            h = Harness(s)
            cmd = [str(h.launcher), "shim"]
            install = s.run([*cmd, "install"], agent="a")
            self.assertEqual(install.returncode, 0, install.stderr)
            s.install_root.rename(s.root / "gone")
            result = s.run([*cmd, "uninstall"], agent="a")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertFalse((h.state_root() / "bin/pi").exists())

    def test_shim_path(self):
        with sandbox() as s:
            h = Harness(s)
            self.assertEqual(h.setup("b").returncode, 0)
            startup = s.home / ".bashrc"
            shim = h.state_root() / "bin/pi"
            record = h.state_root() / "shim-path.json"
            launcher = b'# pi-aot PATH\nexport PATH="$HOME/.local/opt/pi-aot/bin:$PATH"\n'

            def manager(*args):
                proc = s.run([str(h.launcher), *args], agent="b")
                self.assertEqual((proc.returncode, proc.stderr), (0, ""))
                return proc.stdout.splitlines()

            def new_terminal():
                return subprocess.run(["bash", "-ic", "command -v pi"], cwd=s.work, env=s.env(),
                                      stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                      stderr=subprocess.DEVNULL, start_new_session=True,
                                      text=True, timeout=30).stdout.strip()

            for original in (None, b"", launcher + b"# no final newline"):
                for remove in (("shim", "uninstall"), ("uninstall",)):
                    with self.subTest(original=original, remove=remove):
                        startup.unlink(missing_ok=True)
                        if original is not None:
                            startup.write_bytes(original)
                            startup.chmod(0o640)
                        self.assertEqual(h.setup("b").returncode, 0)
                        first = manager("shim", "install")
                        self.assertIn("Shim installed", first)
                        self.assertIn("PATH updated", first)
                        self.assertIn("Open a new terminal", first[-1])
                        text = startup.read_bytes()
                        self.assertTrue(text.startswith(original or b""))
                        self.assertEqual(text.splitlines().count(b"# pi-aot shim PATH"), 1)
                        self.assertEqual(text.splitlines().count(b"# end pi-aot shim PATH"), 1)
                        self.assertTrue(record.is_file())
                        self.assertEqual(new_terminal(), str(shim))

                        again = manager("shim", "install")
                        self.assertIn("Shim already installed", again)
                        self.assertEqual(again[-1], "Nothing changed.")
                        self.assertNotIn("new terminal", "\n".join(again))
                        self.assertEqual(startup.read_bytes(), text)

                        removed = manager(*remove)
                        self.assertIn("Shim removed", removed)
                        self.assertIn("PATH entry removed", removed)
                        self.assertFalse(shim.exists() or record.exists())
                        self.assertEqual(startup.read_bytes() if startup.exists() else None, original)
                        if original is not None:
                            self.assertEqual(startup.stat().st_mode & 0o777, 0o640)
                        self.assertEqual(new_terminal(), str(s.wrapper))

            with self.subTest("the user's own entry"):
                self.assertEqual(h.setup("b").returncode, 0)
                own = f'export PATH="{shim.parent}:$PATH"\n'.encode()
                startup.write_bytes(own)
                active = {"PATH": os.pathsep.join([str(shim.parent), s.env()["PATH"]])}
                proc = s.run([str(h.launcher), "shim", "install"], agent="b", **active)
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertNotIn("PATH updated", proc.stdout)
                self.assertEqual(startup.read_bytes(), own)
                self.assertEqual(new_terminal(), str(shim))
                self.assertNotIn("PATH entry removed", manager("uninstall"))
                self.assertEqual(startup.read_bytes(), own)
                self.assertFalse(shim.exists())
