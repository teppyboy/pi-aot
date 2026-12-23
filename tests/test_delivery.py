import base64
import contextlib
import hashlib
import http.server
import importlib.util
import io
import json
import os
import platform
import shlex
import shutil
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import threading
import tomllib
import unittest
import urllib.parse
from pathlib import Path
from typing import Any
from unittest import mock

import support
from support import sandbox

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from benchmark.native import managed_package  # noqa: E402

_package_spec = importlib.util.spec_from_file_location(
    "pi_aot_package", ROOT / "release" / "package.py"
)
assert _package_spec is not None and _package_spec.loader is not None
_package_module = importlib.util.module_from_spec(_package_spec)
_package_spec.loader.exec_module(_package_module)
pack = _package_module.pack

NATIVE_BLOCKED = 2
NATIVE_FAILED = 1
NATIVE_PASSED = 0
HOST_TARGET = "linux-x64"


def _sha256(data):
    return hashlib.sha256(data).hexdigest()


def _sha256_file(path):
    digest = hashlib.sha256()
    with Path(path).open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def _host_target():
    systems = {"Linux": "linux", "Darwin": "darwin"}
    arches = {"x86_64": "x64", "amd64": "x64", "arm64": "arm64", "aarch64": "arm64"}
    system = systems.get(platform.system())
    arch = arches.get(platform.machine().lower())
    if system is None or arch is None:
        raise unittest.SkipTest("no Unix target for this host")
    return f"{system}-{arch}"


def _repo_launcher():
    override = os.environ.get("PI_AOT_LAUNCHER") or os.environ.get("PI_AOT_BINARY")
    path = Path(override) if override else ROOT / "target" / "release" / "pi-aot"
    if not path.is_file():
        raise AssertionError(
            f"missing built launcher {path}; run cargo build --release --locked"
        )
    return path


def _read_tgz(archive):
    entries = {}
    with tarfile.open(archive, "r:gz") as tar:
        for member in tar.getmembers():
            if not member.isfile() or not member.name.startswith("package/"):
                raise ValueError(f"unexpected tar member: {member.name}")
            rel = member.name[len("package/") :]
            if rel.startswith("/") or ".." in Path(rel).parts:
                raise ValueError(f"unsafe tar member: {member.name}")
            handle = tar.extractfile(member)
            assert handle is not None
            entries[rel] = (handle.read(), member.mode & 0o777)
    return entries


def _extract_tgz(archive, destination):
    for rel, (data, mode) in _read_tgz(archive).items():
        target = destination / rel
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        target.chmod(mode or 0o644)


def _stage_release(root, binary_bytes, adapter_bytes, version="0.1.5"):
    root = Path(root)
    binary = root / "bin" / "pi-aot"
    binary.parent.mkdir(parents=True, exist_ok=True)
    binary.write_bytes(binary_bytes)
    binary.chmod(0o755)
    adapter = root / "adapter" / "main.js"
    adapter.parent.mkdir(parents=True, exist_ok=True)
    adapter.write_bytes(adapter_bytes)
    shutil.copyfile(ROOT / "LICENSE", root / "LICENSE")
    (root / "THIRD-PARTY-NOTICES.txt").write_text(
        "Pi and Bun remain under their own upstream licenses.\n", encoding="utf-8"
    )
    (root / "VERSION").write_text(version + "\n", encoding="utf-8")
    return root


def _stage_layout(case_root, manager, main_tgz, platform_tgz, version, target):
    case_root = Path(case_root)
    if manager == "pnpm":
        node_modules = case_root / "node_modules"
        main_dir = node_modules / ".pnpm" / f"pi-aot@{version}" / "node_modules" / "pi-aot"
        platform_dir = (
            node_modules
            / ".pnpm"
            / f"pi-aot-{target}@{version}"
            / "node_modules"
            / f"pi-aot-{target}"
        )
        _extract_tgz(main_tgz, main_dir)
        _extract_tgz(platform_tgz, platform_dir)
        node_modules.mkdir(parents=True, exist_ok=True)
        link = node_modules / "pi-aot"
        link.symlink_to(os.path.relpath(main_dir, node_modules), target_is_directory=True)
        nested = main_dir.parent / f"pi-aot-{target}"
        nested.symlink_to(
            os.path.relpath(platform_dir, main_dir.parent), target_is_directory=True
        )
        return link / "main.js"
    node_modules = case_root / "node_modules"
    main_dir = node_modules / "pi-aot"
    platform_dir = node_modules / f"pi-aot-{target}"
    _extract_tgz(main_tgz, main_dir)
    _extract_tgz(platform_tgz, platform_dir)
    return main_dir / "main.js"


def _runtime() -> str:
    runtime = shutil.which("node") or shutil.which("bun")
    if runtime is None:
        raise AssertionError("node or bun is required to execute the packed main wrapper")
    return runtime


def _resolve_with_runtime(runtime: str, main_js: Path, root: Path, target: str, env: dict) -> Path:
    os_name, arch = target.split("-")
    js_platform = {"windows": "win32"}.get(os_name, os_name)
    script = Path(root) / "resolve-exe.js"
    script.write_text(
        "const main = require(process.argv[2]);\n"
        "const exe = main.resolveExecutable(process.argv[3], process.argv[4]);\n"
        "process.stdout.write(exe);\n",
        encoding="utf-8",
    )
    proc = subprocess.run(
        [runtime, str(script), str(main_js), js_platform, arch],
        cwd=root, env=env,
        capture_output=True,
        text=True,
        timeout=30,
    )
    if proc.returncode != 0:
        raise AssertionError(proc.stdout + proc.stderr)
    return Path(proc.stdout.strip())


def _tree_state(path):
    path = Path(path)
    entries = {}
    items = [path, *sorted(path.rglob("*"))] if path.is_dir() else [path]
    for item in items:
        rel = "." if item == path else str(item.relative_to(path))
        info = item.lstat()
        if stat.S_ISLNK(info.st_mode):
            entries[rel] = ("link", os.readlink(item))
        elif stat.S_ISDIR(info.st_mode):
            entries[rel] = ("dir", stat.S_IMODE(info.st_mode))
        else:
            entries[rel] = ("file", stat.S_IMODE(info.st_mode), item.read_bytes())
    return entries


def _profile_id(install_root, agent_dir):
    hasher = hashlib.sha256()
    hasher.update(b"pi-aot-profile-v1")
    for value in (install_root, agent_dir):
        raw = os.fsencode(value)
        hasher.update(struct.pack(">Q", len(raw)))
        hasher.update(raw)
    return hasher.hexdigest()


def _seed_registered_profile(s, profile_id):
    state_root = Path(s.env()["XDG_DATA_HOME"]) / "pi-aot"
    profile = state_root / "profiles" / profile_id
    profile.mkdir(parents=True)
    (profile / "active.json").write_text('{"schema":1,"current":null,"previous":null}\n', encoding="utf-8")
    records = [
        {
            "id": profile_id,
            "agentDir": os.path.realpath(s.agents["a"]),
            "upstream": {
                "install_root": os.path.realpath(s.install_root),
                "executable": str(s.wrapper),
                "package_root": os.path.realpath(s.package_root),
                "version": "1.10.0",
            },
        }
    ]
    (state_root / "registry.json").write_text(json.dumps(records), encoding="utf-8")
    return profile, state_root / "registry.json"


class DeliveryContractTests(unittest.TestCase):
    def test_resolver_isolated(self):
        with tempfile.TemporaryDirectory() as tmp, mock.patch.dict(os.environ, {
            "NODE_OPTIONS": "--require=missing-sentinel", "TEST_CREDENTIAL": "secret",
        }):
            root = Path(tmp).resolve()
            main = root / "main.js"
            main.write_text("exports.resolveExecutable = () => process.env.TEST_CREDENTIAL || process.cwd();")
            self.assertEqual(_resolve_with_runtime(_runtime(), main, root, HOST_TARGET,
                                                   {"HOME": str(root)}), root)

    def test_install(self):
        target = _host_target()
        launcher = _repo_launcher()
        binary_bytes = launcher.read_bytes()
        binary_digest = _sha256(binary_bytes)
        adapter_bytes = b"// synthetic delivery adapter fixture\n"
        adapter_digest = _sha256(adapter_bytes)
        with tempfile.TemporaryDirectory(prefix="pi-aot-delivery-") as tmp:
            root = Path(tmp)
            stage = _stage_release(root / "release-input", binary_bytes, adapter_bytes)
            zip_path = pack(target, stage)
            version = (stage / "VERSION").read_text(encoding="utf-8").strip()

            trusted = root / "trusted"
            installer = trusted / "install" / "install.sh"
            installer.parent.mkdir(parents=True)
            shutil.copyfile(ROOT / "install" / "install.sh", installer)
            registry = trusted / "release" / "targets.json"
            registry.parent.mkdir(parents=True)
            archive_digest = _sha256_file(zip_path)
            registry.write_text(
                json.dumps(
                    {
                        "schema": 1,
                        "targets": {
                            target: {"qualified": True, "sha256": archive_digest}
                        },
                    }
                ),
                encoding="utf-8",
            )
            home = root / "home"
            home.mkdir()
            (home / ".profile").write_text("# keep\nexport KEEP=1\n", encoding="utf-8")
            before_home = _tree_state(home)
            prefix = root / "prefix with space"
            result = subprocess.run(
                [
                    "sh",
                    str(installer),
                    "--prefix",
                    str(prefix),
                    "--assets",
                    str(zip_path.parent),
                ],
                env={
                    "HOME": str(home),
                    "PATH": os.environ.get("PATH", os.defpath),
                },
                capture_output=True,
                text=True,
                timeout=60,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            installed_exe = prefix / "bin" / "pi-aot"
            installed_adapter = prefix / "bin" / "adapter" / "main.js"
            self.assertEqual(_sha256_file(installed_exe), binary_digest)
            self.assertEqual(_sha256_file(installed_adapter), adapter_digest)
            self.assertEqual(_tree_state(home), before_home)

            npm_dist = stage / "dist" / "npm"
            main_tgz = npm_dist / f"pi-aot-{version}.tgz"
            platform_tgz = npm_dist / f"pi-aot-{target}-{version}.tgz"
            runtime = _runtime()
            named_digests = {"standalone": _sha256_file(installed_exe)}
            for manager in ("npm", "pnpm", "bun"):
                case_root = root / "cases" / manager
                main_js = _stage_layout(
                    case_root, manager, main_tgz, platform_tgz, version, target
                )
                resolved = _resolve_with_runtime(runtime, main_js, case_root, target, {"HOME": str(home)})
                self.assertTrue(resolved.is_file(), f"{manager} executable missing: {resolved}")
                self.assertEqual(
                    _sha256_file(resolved), binary_digest, f"{manager} digest mismatch"
                )
                self.assertEqual(
                    _sha256_file(resolved.parent / "adapter" / "main.js"),
                    adapter_digest,
                    f"{manager} adapter digest mismatch",
                )
                named_digests[manager] = _sha256_file(resolved)
            self.assertEqual(set(named_digests.values()), {binary_digest})

            with sandbox() as s:
                install_root = os.path.realpath(s.install_root)
                agent_dir = os.path.realpath(s.agents["a"])
                profile_id = _profile_id(install_root, agent_dir)
                profile, registry_file = _seed_registered_profile(s, profile_id)
                before_upstream = {
                    "install": _tree_state(s.install_root),
                    "agent-a": _tree_state(s.agents["a"]),
                    "agent-b": _tree_state(s.agents["b"]),
                }
                removed = s.run([str(installed_exe), "uninstall"], agent="a")
                self.assertEqual(removed.returncode, 0, removed.stderr)
                self.assertIn("upstream Pi left untouched", removed.stdout)
                self.assertFalse(profile.exists(), "uninstall left profile state behind")
                self.assertEqual(json.loads(registry_file.read_text(encoding="utf-8")), [])
                after_upstream = {
                    "install": _tree_state(s.install_root),
                    "agent-a": _tree_state(s.agents["a"]),
                    "agent-b": _tree_state(s.agents["b"]),
                }
                self.assertEqual(after_upstream, before_upstream)
                self.assertEqual(_sha256_file(installed_exe), binary_digest)

    def test_scheduled_profile(self):
        with sandbox() as s:
            with self.assertRaises(AcceptanceError):
                _stage_managed_release(s, s.install_root)
            source = s.root / "source"
            modules = source / "releases/1.11.2/node_modules"
            core = modules / "@earendil-works/pi-coding-agent/dist/core"
            (core / "extensions").mkdir(parents=True)
            (source / "current-version").write_text("1.11.2\n")
            (core.parents[1] / "package.json").write_text(
                '{"name":"@earendil-works/pi-coding-agent","version":"1.11.2"}')
            (core / "extensions/loader.js").touch()
            (core / "resource-loader.js").touch()
            (modules / ".bin").mkdir()
            (modules / ".bin/pi").write_bytes(b"original")
            _stage_managed_release(s, source, _managed_digest(source))
            self.assertEqual((modules / ".bin/pi").read_bytes(), b"original")
            self.assertIn(b"echo.out", (_managed_modules(s.install_root) / ".bin/pi").read_bytes())
            state = s.home / "state"
            profile = state / "profiles" / "example"
            profile.mkdir(parents=True)
            (state / "registry.json").write_text('[{"id":"example"}]')
            compiler = profile / "compiler.json"
            compiler.write_text("{}")
            command = [sys.executable, "-c", "pass"]
            with self.assertRaisesRegex(AcceptanceError, "did not reconcile"):
                _run_scheduled(command, s.env("b"), s.work, profile)
            command[-1] = (
                "import os, pathlib; "
                "p=pathlib.Path(os.environ['PI_AOT_HOME'])/'profiles/example/compiler.json'; "
                "t=p.with_suffix('.tmp'); t.write_text('{}'); t.replace(p)"
            )
            _run_scheduled(command, s.env("b"), s.work, profile)

    def test_native_blocked(self):
        with tempfile.TemporaryDirectory(prefix="pi-aot-native-blocked-") as tmp:
            root = Path(tmp)
            marker = root / "invoked"
            tools = root / "tools"
            tools.mkdir()
            for name in ("npm", "pnpm", "node", "sh", "python3", "bun", "systemctl"):
                path = tools / name
                path.write_text(
                    f"#!/bin/sh\nprintf x >> '{marker}'\nexit 0\n", encoding="utf-8"
                )
                path.chmod(0o755)
            env = {
                "PATH": str(tools),
                "HOME": str(root / "home"),
                "TMPDIR": str(root),
            }
            for argv in ([], ["--native-acceptance"]):
                proc = subprocess.run(
                    [sys.executable, str(Path(__file__).resolve()), *argv],
                    env=env,
                    capture_output=True,
                    text=True,
                    timeout=60,
                )
                self.assertNotEqual(proc.returncode, 0, proc.stdout + proc.stderr)
                self.assertIn("BLOCKED", proc.stdout + proc.stderr)
            self.assertFalse(marker.exists(), "preflight executed host tools")
            with mock.patch.dict(os.environ, env, clear=True), contextlib.redirect_stderr(
                io.StringIO()
            ) as err:
                self.assertNotEqual(test_delivery(), 0)
            self.assertIn("BLOCKED", err.getvalue())

    def test_native_preflight(self):
        with tempfile.TemporaryDirectory(prefix="pi-aot-preflight-") as tmp:
            root = Path(tmp)
            workspace = root / "workspace"
            workspace.mkdir()
            tools = root / "tools"
            tools.mkdir()
            marker = root / "invoked"
            for name in ("npm", "pnpm", "node", "sh", "python3"):
                path = tools / name
                path.write_text(
                    f"#!/bin/sh\nprintf x >> '{marker}'\nexit 0\n", encoding="utf-8"
                )
                path.chmod(0o755)
            launcher = root / "pi-aot"
            launcher.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            launcher.chmod(0o755)
            adapter = root / "adapter" / "main.js"
            adapter.parent.mkdir()
            adapter.write_text("// solver\n", encoding="utf-8")
            compiler = root / "bun"
            compiler.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            compiler.chmod(0o755)
            digest = _sha256_file(launcher)
            managed = root / "managed"
            core = managed / "releases/1.10.0/node_modules/@earendil-works/pi-coding-agent/dist/core"
            (core / "extensions").mkdir(parents=True)
            (managed / "current-version").write_text("1.10.0\n")
            (core.parents[1] / "package.json").write_text(
                '{"name":"@earendil-works/pi-coding-agent","version":"1.10.0"}')
            (core / "extensions/loader.js").touch()
            (core / "resource-loader.js").touch()
            dist = root / "dist"
            (dist / "npm").mkdir(parents=True)
            version = _repo_version()
            archives = {
                "ZIP": dist / f"pi-aot-{HOST_TARGET}.zip",
                "MAIN": dist / "npm" / f"pi-aot-{version}.tgz",
                "PLATFORM": dist / "npm" / f"pi-aot-{HOST_TARGET}-{version}.tgz",
            }
            for archive in archives.values():
                archive.write_bytes(archive.name.encode())
                Path(f"{archive}.sha256").write_text(f"{_sha256_file(archive)}  {archive.name}\n")
            registry = root / "targets.json"
            registry.write_text(json.dumps({"schema": 1, "targets": {
                HOST_TARGET: {"qualified": True, "sha256": _sha256_file(archives["ZIP"])}
            }}))
            valid_env = {
                "PI_AOT_DELIVERY_REGISTRY": str(registry),
                "PI_AOT_DELIVERY_REGISTRY_SHA256": _sha256_file(registry),
                "PI_AOT_DELIVERY_MANAGED_SHA256": _managed_digest(managed),
                "PI_AOT_DELIVERY_MANAGED_ROOT": str(managed),
                "PI_AOT_DELIVERY_DIST": str(dist),
                "PI_AOT_DELIVERY_BUN_SHA256": _sha256_file(compiler),
                "PI_AOT_DELIVERY_ADAPTER_SHA256": _sha256_file(adapter),
                **{f"PI_AOT_DELIVERY_{key}_SHA256": _sha256_file(path)
                   for key, path in archives.items()},
                "PATH": str(tools),
                "HOME": str(root / "home"),
                "PI_AOT_DELIVERY_HOST_APPROVED": "1",
                "PI_AOT_DELIVERY_ROOT": str(workspace),
                "PI_AOT_DELIVERY_BUN": str(compiler),
            }
            valid_argv = [
                "--native-acceptance",
                "--launcher",
                str(launcher),
                "--adapter",
                str(adapter),
                "--expect-sha256",
                digest,
            ]
            plan, reasons = native_preflight(valid_argv, valid_env)
            self.assertEqual(reasons, [])
            self.assertEqual(plan["launcher_sha256"], digest)
            self.assertEqual(plan["adapter_sha256"], _sha256_file(adapter))
            self.assertEqual(plan["workspace"], workspace.resolve())

            for key in valid_env:
                if key.endswith("_SHA256") or key == "PI_AOT_DELIVERY_DIST":
                    with self.subTest(missing=key):
                        _, blocked = native_preflight(valid_argv, {k: v for k, v in valid_env.items() if k != key})
                        self.assertTrue(blocked)
            self.assertTrue(native_preflight(valid_argv[:-2], valid_env)[1])
            self.assertTrue(native_preflight(valid_argv, {**valid_env, "HOME": str(root)})[1])

            def check_cleanup(run_plan, _env):
                private = run_plan["workspace"]
                self.assertEqual(private.parent, workspace.resolve())
                for source in archives.values():
                    self.assertEqual((private / source.name).read_bytes(), source.read_bytes())
                (private / "generated").touch()
                (workspace / "foreign").touch()
                raise AcceptanceError("interrupted")

            with mock.patch.object(sys.modules[__name__], "_run_host_acceptance", check_cleanup), \
                    contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(native_acceptance(valid_argv, valid_env), NATIVE_FAILED)
            self.assertEqual(list(workspace.iterdir()), [workspace / "foreign"])
            (workspace / "foreign").unlink()

            main = archives["MAIN"]
            main.write_bytes(b"replacement")
            Path(f"{main}.sha256").write_text(f"{_sha256_file(main)}  {main.name}\n")
            self.assertTrue(native_preflight(valid_argv, valid_env)[1])
            main.write_bytes(main.name.encode())
            Path(f"{main}.sha256").write_text(f"{_sha256_file(main)}  {main.name}\n")
            escape = core / "escape"
            escape.symlink_to(adapter)
            self.assertTrue(native_preflight(valid_argv, valid_env)[1])
            escape.unlink()

            absent = root / "absent"
            nonempty = root / "nonempty"
            nonempty.mkdir()
            (nonempty / "keep").write_text("x", encoding="utf-8")
            link = root / "linked"
            link.symlink_to(workspace, target_is_directory=True)
            missing_tools = root / "tools-no-npm"
            missing_tools.mkdir()
            for name in ("pnpm", "node", "sh", "python3"):
                path = missing_tools / name
                path.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
                path.chmod(0o755)
            cases = [
                (
                    "approval missing",
                    {k: v for k, v in valid_env.items() if k != "PI_AOT_DELIVERY_HOST_APPROVED"},
                    valid_argv,
                    "approval",
                ),
                (
                    "workspace missing",
                    {k: v for k, v in valid_env.items() if k != "PI_AOT_DELIVERY_ROOT"},
                    valid_argv,
                    "workspace",
                ),
                (
                    "workspace inside repository",
                    {**valid_env, "PI_AOT_DELIVERY_ROOT": str(ROOT)},
                    valid_argv,
                    "workspace",
                ),
                (
                    "workspace nonexistent",
                    {**valid_env, "PI_AOT_DELIVERY_ROOT": str(absent)},
                    valid_argv,
                    "workspace",
                ),
                (
                    "workspace non-empty",
                    {**valid_env, "PI_AOT_DELIVERY_ROOT": str(nonempty)},
                    valid_argv,
                    "empty",
                ),
                (
                    "workspace symlink",
                    {**valid_env, "PI_AOT_DELIVERY_ROOT": str(link)},
                    valid_argv,
                    "workspace",
                ),
                (
                    "launcher missing",
                    valid_env,
                    ["--native-acceptance", "--launcher", str(root / "missing"), "--adapter", str(adapter)],
                    "launcher",
                ),
                (
                    "launcher digest mismatch",
                    valid_env,
                    [*valid_argv[:-1], "0" * 64],
                    "digest",
                ),
                (
                    "adapter missing",
                    valid_env,
                    [
                        "--native-acceptance",
                        "--launcher",
                        str(launcher),
                        "--adapter",
                        str(root / "missing.js"),
                    ],
                    "adapter",
                ),
                (
                    "compiler missing",
                    {k: v for k, v in valid_env.items() if k != "PI_AOT_DELIVERY_BUN"},
                    valid_argv,
                    "compiler",
                ),
                (
                    "tool missing",
                    {**valid_env, "PATH": str(missing_tools)},
                    valid_argv,
                    "npm",
                ),
                (
                    "unknown argument",
                    valid_env,
                    [*valid_argv, "--unknown"],
                    "unknown",
                ),
            ]
            for name, env, argv, expected in cases:
                with self.subTest(case=name):
                    _, reasons = native_preflight(argv, env)
                    self.assertTrue(reasons, f"{name} was accepted")
                    self.assertIn(expected.lower(), "\n".join(reasons).lower())
            self.assertFalse(marker.exists(), "preflight executed host tools")
            blocked_env = {
                k: v for k, v in valid_env.items() if k != "PI_AOT_DELIVERY_HOST_APPROVED"
            }
            with mock.patch.dict(os.environ, blocked_env, clear=True), contextlib.redirect_stderr(
                io.StringIO()
            ) as err:
                self.assertNotEqual(test_delivery(), 0)
            self.assertIn("BLOCKED", err.getvalue())
            self.assertFalse(marker.exists(), "blocked entrypoint executed host tools")


class AcceptanceError(RuntimeError):
    pass


def _parse_native_args(argv):
    options = {
        "launcher": None,
        "adapter": None,
        "workspace": None,
        "expect_sha256": None,
        "compiler": None,
    }
    reasons = []
    flags = {
        "--launcher": "launcher",
        "--adapter": "adapter",
        "--workspace": "workspace",
        "--expect-sha256": "expect_sha256",
        "--bun": "compiler",
    }
    index = 0
    while index < len(argv):
        arg = argv[index]
        if arg == "--native-acceptance":
            index += 1
            continue
        matched = False
        for flag, key in flags.items():
            if arg == flag:
                if index + 1 >= len(argv):
                    reasons.append(f"{flag} requires a value")
                    index += 1
                else:
                    options[key] = argv[index + 1]
                    index += 2
                matched = True
                break
            if arg.startswith(flag + "="):
                value = arg[len(flag) + 1 :]
                if not value:
                    reasons.append(f"{flag} requires a value")
                else:
                    options[key] = value
                index += 1
                matched = True
                break
        if matched:
            continue
        reasons.append(f"unknown argument: {arg}")
        index += 1
    return options, reasons


def _check_file(raw, label, reasons, executable=False):
    if not raw:
        reasons.append(f"{label} path is required")
        return None
    path = Path(raw)
    if not path.is_absolute():
        reasons.append(f"{label} path must be absolute")
        return None
    try:
        info = path.lstat()
    except OSError as err:
        reasons.append(f"{label} unavailable: {err}")
        return None
    if stat.S_ISLNK(info.st_mode):
        reasons.append(f"{label} must not be a symlink")
        return None
    if not stat.S_ISREG(info.st_mode):
        reasons.append(f"{label} must be a regular file")
        return None
    if executable and not (info.st_mode & 0o111):
        reasons.append(f"{label} must be executable")
        return None
    if info.st_size == 0:
        reasons.append(f"{label} is empty")
        return None
    return path


def _managed_digest(root):
    try:
        return support.tree_digest(_managed_modules(root))
    except ValueError as exc:
        raise AcceptanceError(str(exc)) from exc


def _verify_inputs(plan, env, managed, workspace, reasons):
    dist = Path(env.get("PI_AOT_DELIVERY_DIST", ""))
    root = Path(managed or "")
    home = Path(env.get("HOME", ""))
    if not home.is_absolute() or not workspace:
        raise AcceptanceError("absolute home and isolated workspace required")
    for source in (root, dist):
        if not source.is_absolute() or source.resolve(strict=True) != source or not source.is_dir():
            raise AcceptanceError("real absolute managed root and dist required")
        for other in (home.resolve(), ROOT, workspace):
            if source.is_relative_to(other) or other.is_relative_to(source):
                raise AcceptanceError("managed root and dist must be isolated from home, repo and workspace")
    plan["managed_root"] = root
    pins = plan["pins"] = {}
    pins["MANAGED"] = _managed_digest(root)
    for key, field in (("BUN", "compiler_sha256"), ("ADAPTER", "adapter_sha256")):
        if field in plan:
            pins[key] = plan[field]
    version = _repo_version()
    archives = plan["archives"] = {
        "ZIP": dist / f"pi-aot-{HOST_TARGET}.zip",
        "MAIN": dist / "npm" / f"pi-aot-{version}.tgz",
        "PLATFORM": dist / "npm" / f"pi-aot-{HOST_TARGET}-{version}.tgz",
        "REGISTRY": Path(env.get("PI_AOT_DELIVERY_REGISTRY", "")),
    }
    for key, path in archives.items():
        if not path.is_absolute() or path.resolve(strict=True) != path or not path.is_file():
            raise AcceptanceError(f"regular {key} input required")
        pins[key] = _sha256_file(path)
        if key != "REGISTRY":
            sidecar = Path(f"{path}.sha256")
            if not sidecar.is_file() or sidecar.is_symlink() or sidecar.read_bytes() != f"{pins[key]}  {path.name}\n".encode():
                raise AcceptanceError(f"invalid {key} checksum")
    for key, digest in pins.items():
        if env.get(f"PI_AOT_DELIVERY_{key}_SHA256") != digest:
            reasons.append(f"missing or mismatched {key} digest")
    registry = json.loads(archives["REGISTRY"].read_bytes())
    targets = registry.get("targets") if isinstance(registry, dict) else None
    record = targets.get(HOST_TARGET) if isinstance(targets, dict) else None
    if (not isinstance(record, dict) or registry.get("schema") != 1
            or record.get("qualified") is not True or record.get("sha256") != pins["ZIP"]):
        reasons.append("trusted registry does not authorize the supplied archive")


def native_preflight(argv=None, env=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    env = dict(os.environ if env is None else env)
    options, reasons = _parse_native_args(argv)
    plan: dict[str, Any] = {"tools": {}}
    if env.get("PI_AOT_DELIVERY_HOST_APPROVED") != "1":
        reasons.append(
            "missing explicit approval: set PI_AOT_DELIVERY_HOST_APPROVED=1"
        )
    system = platform.system()
    machine = platform.machine().lower()
    if system != "Linux" or machine not in ("x86_64", "amd64"):
        reasons.append(
            f"unsupported host target: {system}/{platform.machine()} (requires {HOST_TARGET})"
        )
    else:
        plan["target"] = HOST_TARGET
    managed = env.get("PI_AOT_DELIVERY_MANAGED_ROOT")
    raw_workspace = options.get("workspace") or env.get("PI_AOT_DELIVERY_ROOT")
    workspace = None
    if not raw_workspace:
        reasons.append(
            "missing approved disposable workspace: set PI_AOT_DELIVERY_ROOT or pass --workspace"
        )
    else:
        candidate = Path(raw_workspace)
        if not candidate.is_absolute():
            reasons.append("workspace must be an absolute path")
        else:
            try:
                info = candidate.lstat()
            except OSError as err:
                reasons.append(f"workspace unavailable: {err}")
            else:
                if stat.S_ISLNK(info.st_mode) or not stat.S_ISDIR(info.st_mode):
                    reasons.append("workspace must be an existing real directory")
                else:
                    resolved = candidate.resolve()
                    repo = ROOT.resolve()
                    home_text = env.get("HOME")
                    home = (
                        Path(home_text).resolve()
                        if home_text
                        else Path.home().resolve()
                    )
                    if (
                        resolved == Path(resolved.anchor)
                        or resolved == repo
                        or resolved in repo.parents
                        or repo in resolved.parents
                    ):
                        reasons.append("workspace must be outside the repository")
                    elif resolved == home or resolved in home.parents or home in resolved.parents:
                        reasons.append("workspace must be outside the user home")
                    else:
                        try:
                            nonempty = next(resolved.iterdir(), None) is not None
                        except OSError as err:
                            reasons.append(f"workspace unreadable: {err}")
                        else:
                            if nonempty:
                                reasons.append(
                                    "workspace must be empty for a clean disposable run"
                                )
                            else:
                                workspace = resolved
    path_value = env.get("PATH", "")
    for name in ("npm", "pnpm", "node", "sh", "python3"):
        found = shutil.which(name, path=path_value)
        if found is None:
            reasons.append(f"missing required tool: {name}")
        else:
            plan["tools"][name] = found
    raw_compiler = options.get("compiler") or env.get("PI_AOT_DELIVERY_BUN")
    if not raw_compiler:
        reasons.append(
            "missing approved Bun compiler: set PI_AOT_DELIVERY_BUN or pass --bun"
        )
    else:
        compiler = _check_file(
            raw_compiler, "Bun compiler", reasons, executable=True
        )
        if compiler is not None:
            plan["compiler"] = str(compiler)
            plan["compiler_sha256"] = _sha256_file(compiler)
    raw_launcher = (
        options.get("launcher")
        or env.get("PI_AOT_LAUNCHER")
        or str(ROOT / "target" / "release" / "pi-aot")
    )
    launcher = _check_file(raw_launcher, "launcher", reasons, executable=True)
    if launcher is not None:
        digest = _sha256_file(launcher)
        plan["launcher"] = str(launcher)
        plan["launcher_sha256"] = digest
        expected = options.get("expect_sha256") or env.get("PI_AOT_EXPECT_SHA256")
        if not expected:
            reasons.append("expected launcher digest required")
        else:
            expected = expected.strip().lower()
            if len(expected) != 64 or any(
                ch not in "0123456789abcdef" for ch in expected
            ):
                reasons.append("expected launcher sha256 is malformed")
            elif digest != expected:
                reasons.append(
                    f"launcher digest mismatch: expected {expected}, got {digest}"
                )
    raw_adapter = options.get("adapter") or env.get("PI_AOT_ADAPTER")
    if not raw_adapter:
        base = Path(raw_launcher).parent
        raw_adapter = str(base / "adapter" / "main.js")
    adapter = _check_file(raw_adapter, "adapter", reasons)
    if adapter is not None:
        plan["adapter"] = str(adapter)
        plan["adapter_sha256"] = _sha256_file(adapter)
    if workspace is not None:
        plan["workspace"] = workspace
    if env.get("PI_AOT_DELIVERY_HOST_APPROVED") == "1":
        try:
            _verify_inputs(plan, env, managed, workspace, reasons)
        except (AcceptanceError, OSError, ValueError, RuntimeError) as exc:
            reasons.append(str(exc))
    plan["host_path"] = path_value
    return plan, reasons


def _run_tool(args, env, cwd, timeout=180):
    try:
        return subprocess.run(
            [str(arg) for arg in args],
            cwd=str(cwd),
            env=env,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except (OSError, subprocess.TimeoutExpired) as err:
        raise AcceptanceError(f"cannot run {args[0]}: {err}") from err


def _expect_ok(proc, label):
    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout).strip()
        raise AcceptanceError(f"{label} exited {proc.returncode}: {detail[-2000:]}")
    return proc


def _host_env(workspace, home, path, extra=None):
    workspace = Path(workspace)
    home = Path(home)
    home.mkdir(parents=True, exist_ok=True)
    tmp = workspace / "tmp"
    tmp.mkdir(parents=True, exist_ok=True)
    runtime = workspace / "runtime"
    runtime.mkdir(parents=True, exist_ok=True)
    with contextlib.suppress(OSError):
        runtime.chmod(0o700)
    env = {
        "HOME": str(home),
        "PATH": path,
        "TMPDIR": str(tmp),
        "XDG_CONFIG_HOME": str(home / ".config"),
        "XDG_CACHE_HOME": str(home / ".cache"),
        "XDG_DATA_HOME": str(home / ".local" / "share"),
        "XDG_STATE_HOME": str(home / ".local" / "state"),
        "XDG_RUNTIME_DIR": str(runtime),
        "DBUS_SESSION_BUS_ADDRESS": f"unix:path={workspace}/no-bus",
        "NO_COLOR": "1",
        "CI": "1",
        "LANG": "C.UTF-8",
    }
    if extra:
        env.update({key: str(value) for key, value in extra.items()})
    return env


def _repo_version():
    data = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    return data["package"]["version"]


class _LocalRegistry:
    def __init__(self, packages):
        self.packages = packages
        self.base = ""
        self._server = None
        self._thread = None

    def packument(self, name):
        record = self.packages[name]
        version = record["version"]
        tarball_name = record["tarball_name"]
        data = record["tarballs"][tarball_name]
        entry = dict(record["manifest"])
        entry["dist"] = {
            "tarball": f"{self.base}/{name}/-/{tarball_name}",
            "integrity": "sha512-"
            + base64.b64encode(hashlib.sha512(data).digest()).decode("ascii"),
        }
        return {
            "name": name,
            "dist-tags": {"latest": version},
            "versions": {version: entry},
        }

    def __enter__(self):
        registry = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format, *args):
                return

            def _send(self, status, body, content_type):
                self.send_response(status)
                self.send_header("Content-Type", content_type)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self):
                parsed = urllib.parse.urlparse(self.path)
                parts = [
                    urllib.parse.unquote(part)
                    for part in parsed.path.split("/")
                    if part
                ]
                if len(parts) == 1 and parts[0] in registry.packages:
                    body = json.dumps(registry.packument(parts[0])).encode("utf-8")
                    self._send(200, body, "application/json")
                    return
                if len(parts) == 3 and parts[1] == "-":
                    record = registry.packages.get(parts[0])
                    data = record["tarballs"].get(parts[2]) if record else None
                    if data is not None:
                        self._send(200, data, "application/octet-stream")
                        return
                self.send_error(404)

        self._server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self._server.daemon_threads = True
        self.base = f"http://127.0.0.1:{self._server.server_address[1]}"
        self._thread = threading.Thread(
            target=self._server.serve_forever, daemon=True
        )
        self._thread.start()
        return self

    def __exit__(self, *exc):
        if self._server is not None:
            self._server.shutdown()
            self._server.server_close()
        if self._thread is not None:
            self._thread.join(timeout=5)
        return False


def _verify_delivery_route(executable, plan):
    executable = Path(executable)
    if not executable.is_file():
        raise AcceptanceError(f"missing installed executable: {executable}")
    if _sha256_file(executable) != plan["launcher_sha256"]:
        raise AcceptanceError(f"executable digest mismatch: {executable}")
    adapter = executable.parent / "adapter" / "main.js"
    if not adapter.is_file():
        raise AcceptanceError(f"missing installed adapter: {adapter}")
    if _sha256_file(adapter) != plan["adapter_sha256"]:
        raise AcceptanceError(f"adapter digest mismatch: {adapter}")
    return executable


def _install_manager(manager, plan, workspace, registry, version):
    prefix = workspace / "prefixes" / manager
    home = workspace / "homes" / manager
    prefix.mkdir(parents=True, exist_ok=True)
    (prefix / "package.json").write_text(
        json.dumps(
            {"name": "pi-aot-delivery-probe", "version": "1.0.0", "private": True}
        )
        + "\n",
        encoding="utf-8",
    )
    cache = workspace / "caches" / manager
    extra = {
        "npm_config_registry": registry.base,
        "NPM_CONFIG_REGISTRY": registry.base,
        "npm_config_cache": str(cache),
        "npm_config_ignore_scripts": "true",
        "npm_config_audit": "false",
        "npm_config_fund": "false",
        "npm_config_update_notifier": "false",
        "BUN_INSTALL_CACHE_DIR": str(cache),
    }
    env = _host_env(workspace, home, plan["host_path"], extra)
    package = f"pi-aot@{version}"
    if manager == "npm":
        args = [
            plan["tools"]["npm"],
            "install",
            "--prefix",
            str(prefix),
            "--registry",
            registry.base,
            "--cache",
            str(cache),
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
            "--no-package-lock",
            "--no-save",
            package,
        ]
    elif manager == "pnpm":
        args = [
            plan["tools"]["pnpm"],
            "add",
            package,
            "--dir",
            str(prefix),
            "--registry",
            registry.base,
            "--store-dir",
            str(workspace / "stores" / "pnpm"),
            "--ignore-scripts",
            "--reporter=silent",
        ]
    else:
        args = [
            plan["compiler"],
            "add",
            package,
            "--registry",
            registry.base,
            "--cache-dir",
            str(cache),
        ]
    proc = _run_tool(args, env, prefix, timeout=240)
    _expect_ok(proc, f"{manager} install")
    main_js = prefix / "node_modules" / "pi-aot" / "main.js"
    if not main_js.is_file():
        raise AcceptanceError(f"{manager} install did not create {main_js}")
    resolved = _resolve_with_runtime(
        plan["tools"]["node"], main_js, workspace, HOST_TARGET, env
    )
    _verify_delivery_route(resolved, plan)
    return prefix


def _managed_modules(root):
    try:
        _, pi = managed_package(root)
    except (OSError, ValueError) as exc:
        raise AcceptanceError(str(exc)) from exc
    modules = pi.parents[1]
    package = pi / "dist/core"
    if not all((package / name).is_file() for name in
               ("extensions/loader.js", "resource-loader.js")):
        raise AcceptanceError("disposable managed Pi release with both loaders required")
    return modules


def _stage_managed_release(s, root, expected_digest=None):
    source = _managed_modules(root)
    version = source.parent.name
    target = s.releases / version / "node_modules"
    if source.resolve() == target.resolve():
        raise AcceptanceError("managed source must be separate from sandbox")
    # Keep the sandbox update recorder, never run a real upstream self-update.
    recorder = target / ".bin/pi"
    original = s.package_root.parents[1]
    script = (original / ".bin/pi").read_bytes()
    shutil.rmtree(original)
    shutil.copytree(source, target, symlinks=True)
    s.current_version.write_text(version + "\n")
    s.pi_version, s.package_root = managed_package(s.install_root)
    if expected_digest and _managed_digest(s.install_root) != expected_digest:
        raise AcceptanceError("managed release changed after verification")
    if recorder.parent.is_symlink():
        raise AcceptanceError("refusing linked release bin directory")
    recorder.parent.mkdir(exist_ok=True)
    recorder.unlink(missing_ok=True)
    recorder.write_bytes(script)
    recorder.chmod(0o755)


def _run_scheduled(command, env, workspace, profile):
    state = profile.parents[1]
    registry = json.loads((state / "registry.json").read_text(encoding="utf-8"))
    if [item["id"] for item in registry] != [profile.name]:
        raise AcceptanceError("scheduled profile is not registered")
    scheduled = dict(env, PI_AOT_HOME=str(state))
    scheduled.pop("PI_CODING_AGENT_DIR", None)
    compiler = profile / "compiler.json"
    with compiler.open("rb") as original:
        _expect_ok(_run_tool(command, scheduled, workspace, 600), "scheduled daily invocation")
        if os.path.samestat(os.fstat(original.fileno()), compiler.stat()):
            raise AcceptanceError("daily did not reconcile the registered profile")


def _run_host_acceptance(plan, env=None):
    workspace = Path(plan["workspace"])
    host_path = plan["host_path"] or os.environ.get("PATH", os.defpath)
    result = {
        "schema": 1,
        "mode": "native-delivery-with-fixture-upstream",
        "synthetic": True,
        "status": "PASS",
        "target": HOST_TARGET,
        "launcherSha256": plan["launcher_sha256"],
        "adapterSha256": plan["adapter_sha256"],
    }
    tools_env = _host_env(workspace, workspace / "homes" / "tools", host_path)
    versions = {}
    for name in ("npm", "pnpm", "node"):
        proc = _expect_ok(
            _run_tool([plan["tools"][name], "--version"], tools_env, workspace, 60),
            f"{name} --version",
        )
        versions[name] = {
            "path": plan["tools"][name],
            "version": proc.stdout.strip(),
        }
    revision = _expect_ok(
        _run_tool([plan["compiler"], "--revision"], tools_env, workspace, 60),
        "bun --revision",
    ).stdout.strip()
    bun_version = _expect_ok(
        _run_tool([plan["compiler"], "--version"], tools_env, workspace, 60),
        "bun --version",
    ).stdout.strip()
    versions["bun"] = {
        "path": plan["compiler"],
        "sha256": plan["compiler_sha256"],
        "revision": revision,
        "version": bun_version,
    }
    versions["python3"] = {
        "path": str(Path(sys.executable).resolve()),
        "version": platform.python_version(),
    }
    versions["sh"] = {"path": plan["tools"]["sh"]}
    result["tools"] = versions

    version = _repo_version()
    zip_path = workspace / plan["archives"]["ZIP"].name
    result["archiveSha256"] = plan["pins"]["ZIP"]
    result["inputSha256"] = plan["pins"]
    trusted = workspace / "trusted-release"
    installer = trusted / "install" / "install.sh"
    installer.parent.mkdir(parents=True)
    shutil.copyfile(ROOT / "install" / "install.sh", installer)
    registry_file = trusted / "release" / "targets.json"
    registry_file.parent.mkdir()
    shutil.copyfile(workspace / "targets.json", registry_file)

    def run_installer(archive, prefix):
        env_install = _host_env(
            workspace, workspace / "homes" / "standalone", host_path
        )
        proc = _run_tool(
            [
                "sh",
                str(installer),
                "--prefix",
                str(prefix),
                "--assets",
                str(archive.parent),
            ],
            env_install,
            workspace,
            120,
        )
        _expect_ok(proc, "standalone installer")

    standalone_prefix = workspace / "prefixes" / "standalone with space"
    run_installer(zip_path, standalone_prefix)
    installed_exe = standalone_prefix / "bin" / "pi-aot"
    _verify_delivery_route(installed_exe, plan)
    result["routes"] = {"standalone": plan["launcher_sha256"]}

    notices = installed_exe.parent / "THIRD-PARTY-NOTICES.txt"
    original_notices = notices.read_bytes()
    foreign = standalone_prefix / "bin" / "foreign.txt"
    foreign.write_text("keep\n", encoding="utf-8")
    with notices.open("rb") as original:
        run_installer(zip_path, standalone_prefix)
        if os.path.samestat(os.fstat(original.fileno()), notices.stat()) or notices.read_bytes() != original_notices:
            raise AcceptanceError("installer did not replace owned notices with original bytes")
    if foreign.read_text(encoding="utf-8") != "keep\n":
        raise AcceptanceError("installer update removed a foreign file")
    _verify_delivery_route(installed_exe, plan)
    result["installerUpdate"] = True

    main_tgz = workspace / plan["archives"]["MAIN"].name
    platform_tgz = workspace / plan["archives"]["PLATFORM"].name
    main_entries = _read_tgz(main_tgz)
    platform_entries = _read_tgz(platform_tgz)
    packages = {
        "pi-aot": {
            "version": version,
            "manifest": json.loads(main_entries["package.json"][0]),
            "tarball_name": main_tgz.name,
            "tarballs": {main_tgz.name: main_tgz.read_bytes()},
        },
        f"pi-aot-{HOST_TARGET}": {
            "version": version,
            "manifest": json.loads(platform_entries["package.json"][0]),
            "tarball_name": platform_tgz.name,
            "tarballs": {platform_tgz.name: platform_tgz.read_bytes()},
        },
    }
    with _LocalRegistry(packages) as registry:
        for manager in ("npm", "pnpm", "bun"):
            _install_manager(manager, plan, workspace, registry, version)
            result["routes"][manager] = plan["launcher_sha256"]

    saved_tempdir = tempfile.tempdir
    tmp_root = workspace / "tmp"
    tmp_root.mkdir(parents=True, exist_ok=True)
    tempfile.tempdir = str(tmp_root)
    try:
        with sandbox() as s:
            _stage_managed_release(s, plan["managed_root"], plan["pins"]["MANAGED"])
            backend = s.tools / "systemctl"
            backend.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            backend.chmod(0o755)
            base_env = s.env("b")
            env_setup = dict(base_env)
            env_setup.update(
                {
                    "XDG_RUNTIME_DIR": str(workspace / "runtime"),
                    "DBUS_SESSION_BUS_ADDRESS": f"unix:path={workspace}/no-bus",
                    "NO_COLOR": "1",
                }
            )
            state_root = Path(base_env["XDG_DATA_HOME"]) / "pi-aot"
            profile_id = _profile_id(
                os.path.realpath(s.install_root), os.path.realpath(s.agents["b"])
            )
            profile_state = state_root / "profiles" / profile_id
            profile_state.mkdir(parents=True)
            with contextlib.suppress(OSError):
                profile_state.chmod(0o700)
            compiler_file = profile_state / "compiler.json"
            compiler_file.write_text(
                json.dumps(
                    {
                        "path": plan["compiler"],
                        "revision": revision,
                        "digest": plan["compiler_sha256"],
                    }
                ),
                encoding="utf-8",
            )
            with contextlib.suppress(OSError):
                compiler_file.chmod(0o600)
            upstream_paths = {
                "install": s.install_root,
                "agent-a": s.agents["a"],
                "agent-b": s.agents["b"],
            }
            before_upstream = {
                name: _tree_state(path) for name, path in upstream_paths.items()
            }

            def assert_upstream_unchanged(label):
                current = {
                    name: _tree_state(path)
                    for name, path in upstream_paths.items()
                }
                if current != before_upstream:
                    raise AcceptanceError(f"upstream Pi changed during {label}")

            _expect_ok(
                _run_tool(
                    [
                        installed_exe,
                        "setup",
                        "--upstream",
                        str(s.install_root),
                    ],
                    env_setup,
                    workspace,
                    600,
                ),
                "setup",
            )
            assert_upstream_unchanged("setup")
            result["setup"] = True

            service = s.home / ".config" / "systemd" / "user" / "pi-aot-daily.service"
            timer = s.home / ".config" / "systemd" / "user" / "pi-aot-daily.timer"
            if service.is_file() or timer.is_file():
                if not (service.is_file() and timer.is_file()):
                    raise AcceptanceError("partial daily scheduler definition")
                service_text = service.read_text(encoding="utf-8")
                timer_text = timer.read_text(encoding="utf-8")
                exec_line = next(
                    (
                        line
                        for line in service_text.splitlines()
                        if line.startswith("ExecStart=")
                    ),
                    None,
                )
                if exec_line is None:
                    raise AcceptanceError("daily service has no ExecStart")
                command = shlex.split(exec_line[len("ExecStart=") :].strip())
                if (
                    len(command) != 2
                    or command[1] != "daily"
                    or Path(command[0]).resolve() != installed_exe.resolve()
                ):
                    raise AcceptanceError(
                        f"unexpected daily service command: {command}"
                    )
                if "OnCalendar=daily" not in timer_text:
                    raise AcceptanceError("daily timer lacks daily schedule")
                _run_scheduled(command, env_setup, workspace, profile_state)
                result["scheduledInvocation"] = "rendered"
            else:
                raise AcceptanceError("missing scheduled task for enrolled profile")

            status_proc = _expect_ok(
                _run_tool([installed_exe, "status"], env_setup, workspace, 120),
                "status",
            )
            if "profile:" not in status_proc.stdout or "upstream:" not in status_proc.stdout:
                raise AcceptanceError("status did not report profile and upstream")

            rollback_proc = _expect_ok(
                _run_tool([installed_exe, "rollback"], env_setup, workspace, 300),
                "rollback",
            )
            if not any(
                term in rollback_proc.stdout
                for term in (
                    "rolled back",
                    "rollback",
                    "no retained generation",
                    "using official Pi",
                )
            ):
                raise AcceptanceError(
                    f"rollback produced no recognizable result: {rollback_proc.stdout.strip()}"
                )

            update_proc = _run_tool(
                [installed_exe, "run", "--", "update", "--self"], env_setup, workspace, 300
            )
            if update_proc.returncode != 42:
                raise AcceptanceError(
                    f"update passthrough exited {update_proc.returncode}, expected 42: "
                    + (update_proc.stderr or update_proc.stdout)[-1000:]
                )
            echo_out = s.home / ".pi-fixture" / "echo.out"
            if not echo_out.is_file() or "update --self" not in echo_out.read_text(
                encoding="utf-8"
            ):
                raise AcceptanceError("update did not forward unchanged arguments")
            assert_upstream_unchanged("update")

            conflict_state = workspace / "conflict-state"
            conflict_bin = conflict_state / "bin"
            conflict_bin.mkdir(parents=True, exist_ok=True)
            foreign_pi = conflict_bin / "pi"
            foreign_pi.write_text("#!/bin/sh\necho foreign\n", encoding="utf-8")
            foreign_pi.chmod(0o755)
            original_foreign = foreign_pi.read_bytes()
            env_conflict = dict(base_env)
            env_conflict["PI_AOT_HOME"] = str(conflict_state)
            conflict_proc = _run_tool(
                [installed_exe, "shim", "install"], env_conflict, workspace, 120
            )
            if conflict_proc.returncode == 0:
                raise AcceptanceError("shim install replaced a foreign command")
            if "foreign" not in (conflict_proc.stdout + conflict_proc.stderr).lower():
                raise AcceptanceError("shim conflict error did not explain refusal")
            if foreign_pi.read_bytes() != original_foreign:
                raise AcceptanceError("shim conflict modified foreign command")
            conflict_path = workspace / "conflict-path"
            conflict_path.mkdir(parents=True, exist_ok=True)
            foreign_alt = conflict_path / "pi-aot"
            foreign_alt.write_text("#!/bin/sh\necho foreign\n", encoding="utf-8")
            foreign_alt.chmod(0o755)
            original_alt = foreign_alt.read_bytes()
            shim_state = workspace / "shim-state"
            env_shim = dict(base_env)
            env_shim["PI_AOT_HOME"] = str(shim_state)
            env_shim["PATH"] = str(conflict_path) + os.pathsep + base_env["PATH"]
            shim_proc = _expect_ok(
                _run_tool([installed_exe, "shim", "install"], env_shim, workspace, 120),
                "shim install",
            )
            shim_file = shim_state / "bin" / "pi"
            if not shim_file.is_file():
                raise AcceptanceError("shim install did not create shim")
            shim_text = shim_file.read_text(encoding="utf-8")
            if (
                "pi-aot shim" not in shim_text
                or str(installed_exe) not in shim_text
                or "run --" not in shim_text
            ):
                raise AcceptanceError("shim body does not target installed launcher")
            if str(shim_state / "bin") not in (
                shim_proc.stdout + shim_proc.stderr
            ):
                raise AcceptanceError("shim install did not print shim directory")
            if foreign_alt.read_bytes() != original_alt:
                raise AcceptanceError("shim install modified PATH conflict")
            _expect_ok(
                _run_tool(
                    [installed_exe, "shim", "uninstall"], env_shim, workspace, 120
                ),
                "shim uninstall",
            )
            if shim_file.exists():
                raise AcceptanceError("shim uninstall left owned shim behind")
            if foreign_alt.read_bytes() != original_alt or foreign_pi.read_bytes() != original_foreign:
                raise AcceptanceError("shim uninstall modified foreign commands")
            _expect_ok(
                _run_tool(
                    [installed_exe, "shim", "uninstall"], env_shim, workspace, 120
                ),
                "shim uninstall idempotent",
            )
            result["pathConflicts"] = True

            uninstall_proc = _expect_ok(
                _run_tool([installed_exe, "uninstall"], env_setup, workspace, 300),
                "uninstall",
            )
            if "upstream Pi left untouched" not in uninstall_proc.stdout:
                raise AcceptanceError("uninstall did not report upstream preservation")
            if profile_state.exists():
                raise AcceptanceError("uninstall left profile state behind")
            registry_data = json.loads(
                (state_root / "registry.json").read_text(encoding="utf-8")
            )
            if registry_data != []:
                raise AcceptanceError("uninstall did not remove registry entry")
            if service.exists() or timer.exists():
                raise AcceptanceError("uninstall left scheduler definitions behind")
            assert_upstream_unchanged("uninstall")
            _verify_delivery_route(installed_exe, plan)
            _expect_ok(
                _run_tool([installed_exe, "daily"], env_setup, workspace, 120),
                "daily after cleanup",
            )
            result["updatePassthroughExit"] = 42
            result["rollback"] = True
            result["uninstall"] = True
            result["upstreamUnchanged"] = True
            result["cleanup"] = True
    finally:
        tempfile.tempdir = saved_tempdir
    return result


def native_acceptance(argv=None, env=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    plan, reasons = native_preflight(argv, env)
    if reasons:
        for reason in reasons:
            print(f"BLOCKED: {reason}", file=sys.stderr)
        return NATIVE_BLOCKED
    try:
        with tempfile.TemporaryDirectory(dir=plan["workspace"], prefix="delivery-") as private:
            for key, source in plan["archives"].items():
                target = Path(private) / ("targets.json" if key == "REGISTRY" else source.name)
                shutil.copyfile(source, target)
                if _sha256_file(target) != plan["pins"][key]:
                    raise AcceptanceError(f"{key} changed after verification")
                if key == "ZIP":
                    shutil.copyfile(f"{source}.sha256", f"{target}.sha256")
            compiler = Path(private) / "bun"
            shutil.copyfile(plan["compiler"], compiler)
            if _sha256_file(compiler) != plan["compiler_sha256"]:
                raise AcceptanceError("compiler changed after verification")
            compiler.chmod(0o500)
            result = _run_host_acceptance(
                {**plan, "workspace": Path(private), "compiler": str(compiler)}, env
            )
    except AcceptanceError as err:
        print(f"FAIL: {err}", file=sys.stderr)
        return NATIVE_FAILED
    except Exception as err:
        print(f"FAIL: {type(err).__name__}: {err}", file=sys.stderr)
        return NATIVE_FAILED
    print(json.dumps(result, indent=2, sort_keys=True))
    return NATIVE_PASSED


def test_delivery():
    return native_acceptance([])


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    if argv and argv[0] in ("-h", "--help"):
        print("usage: python3 tests/test_delivery.py --native-acceptance [options]")
        return NATIVE_PASSED
    return native_acceptance(argv)


if __name__ == "__main__":
    sys.exit(main())
