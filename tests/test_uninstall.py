import json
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
