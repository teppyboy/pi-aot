import hashlib
import json
import os
import shutil
import stat
import subprocess
import tempfile
from contextlib import contextmanager
from pathlib import Path

FIXTURES = Path(__file__).resolve().parent / "fixtures"
PI_VERSION = "1.10.0"


def tree_digest(modules):
    if modules.resolve(strict=True) != modules:
        raise ValueError("linked managed root")
    digest = hashlib.sha256()

    def fail(error):
        raise error

    for parent, dirs, files in os.walk(modules, onerror=fail):
        dirs.sort()
        for item in sorted(dirs + files):
            path = Path(parent) / item
            mode = path.lstat().st_mode
            if stat.S_ISLNK(mode):
                value = os.readlink(path)
                if os.path.isabs(value) or not path.resolve(strict=True).is_relative_to(modules):
                    raise ValueError("managed link outside disposable release")
            elif stat.S_ISREG(mode):
                with path.open("rb") as stream:
                    value = hashlib.file_digest(stream, "sha256").hexdigest()
            elif stat.S_ISDIR(mode):
                value = None
            else:
                raise ValueError("unexpected managed file type")
            digest.update(json.dumps([str(path.relative_to(modules)), mode, value]).encode())
    return digest.hexdigest()


def stage_launcher(directory):
    root = FIXTURES.parents[1]
    directory.mkdir(parents=True, exist_ok=True)
    launcher = directory / "pi-aot"
    shutil.copy2(root / "target/release/pi-aot", launcher)
    subprocess.run(
        ["bun", "build", "adapter/main.ts", "--target=bun",
         f"--outfile={directory / 'adapter/main.js'}"],
        cwd=root, check=True, timeout=30, capture_output=True,
    )
    return launcher


class Sandbox:
    tools: Path
    pi_version: str
    worker_assets: dict
    export_html: Path
    conflicting_dependencies: dict
    wrapper_bytes: bytes
    fixture_sources: dict
    sentinels: dict
    agents: dict

    def __init__(self, root):
        self.root = root
        self.tools = root / "tools"
        self.home = root / "home"
        self.work = root / "work"
        self.install_root = self.home / ".local" / "share" / "pi-managed"
        self.package_root = (
            self.install_root
            / "releases"
            / PI_VERSION
            / "node_modules"
            / "@earendil-works"
            / "pi-coding-agent"
        )
        self.releases = self.install_root / "releases"
        self.current_version = self.install_root / "current-version"
        self.wrapper = self.install_root / "bin" / "pi"
        self.bun = self.tools / "bun"
        self.mock_tty = self.tools / "mock_tty.py"
        self.rpc_provider = self.tools / "provider.py"
        self.barrier_dir = self.home / ".pi-fixture" / "barriers"
        self.agents = {}
        self.sentinels = {}

    def agent(self, name):
        return self.agents[name]

    def env(self, agent=None, **extra):
        env = {
            "HOME": str(self.home),
            "PATH": os.pathsep.join([str(self.wrapper.parent), str(self.tools), os.defpath]),
            "XDG_CONFIG_HOME": str(self.home / ".config"),
            "XDG_DATA_HOME": str(self.home / ".local/share"),
            "XDG_STATE_HOME": str(self.home / ".local/state"),
            "XDG_CACHE_HOME": str(self.home / ".cache"),
            "TMPDIR": str(self.root),
            "PI_MANAGED_INSTALL_ROOT": str(self.install_root),
            "PI_FIXTURE_SANDBOX_ROOT": str(self.root),
        }
        if agent is not None:
            env["PI_CODING_AGENT_DIR"] = str(self.agents[agent])
        env.update({k: str(v) for k, v in extra.items()})
        return env

    def run(self, args, agent=None, cwd=None, timeout=30, input=None, **extra):
        return subprocess.run(
            args,
            cwd=str(cwd or self.work),
            env=self.env(agent, **extra),
            capture_output=True,
            text=True,
            timeout=timeout,
            input=input,
        )

    def release_barrier(self, step):
        self.barrier_dir.mkdir(parents=True, exist_ok=True)
        (self.barrier_dir / f"release-{step}").write_text("1\n")


def _copy(source, target, executable=False):
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, target)
    if executable:
        target.chmod(0o755)


def _write(path, text, executable=False):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    if executable:
        path.chmod(0o755)


def _build(root):
    s = Sandbox(root)
    s.home.mkdir(parents=True)
    s.work.mkdir(parents=True)
    s.barrier_dir.mkdir(parents=True, exist_ok=True)
    _write(s.work / "project" / ".pi" / "settings.json", '{"trust": false}\n')

    s.install_root.mkdir(parents=True)
    _write(s.install_root / ".managed", "managed\n")
    _write(s.current_version, PI_VERSION + "\n")
    _copy(FIXTURES / "managed" / "launcher.sh", s.wrapper, executable=True)
    release = s.releases / PI_VERSION
    _copy(FIXTURES / "managed" / "echo-pi.sh", release / "node_modules" / ".bin" / "pi", executable=True)
    _write(s.home / ".local" / "bin" / ".keep", "")
    _write(
        s.package_root / "package.json",
        f'{{"name": "@earendil-works/pi-coding-agent", "version": "{PI_VERSION}", "bin": {{"pi": "bin/pi.js"}}}}\n',
    )
    _write(s.package_root / "bin" / "pi.js", f"export const version = '{PI_VERSION}';\n")

    workers = FIXTURES / "workers" / "dist"
    dist = s.package_root / "dist"
    shutil.copytree(workers, dist)
    for name in ("utils/photon_rs_bg", "extensions/codemode/quickjs"):
        (dist / f"{name}.txt").rename(dist / f"{name}.wasm")
    shutil.copytree(FIXTURES / "export-html", s.package_root / "dist" / "core" / "export-html")
    shutil.copytree(FIXTURES / "export-html", s.package_root / "export-html")
    _write(s.package_root / "dist" / "bundle" / "cli.js", "export const cli = 'bundle';\n")
    _write(s.package_root / "dist" / "bun" / "cli.js", "export const cli = 'bun';\n")
    s.pi_version = PI_VERSION
    s.worker_assets = {
        "image_resize_worker": s.package_root / "dist" / "utils" / "image-resize-worker.js",
        "image_resize_core": s.package_root / "dist" / "utils" / "image-resize-core.js",
        "exif_orientation": s.package_root / "dist" / "utils" / "exif-orientation.js",
        "photon_js": s.package_root / "dist" / "utils" / "photon.js",
        "photon_wasm": s.package_root / "dist" / "utils" / "photon_rs_bg.wasm",
        "codemode_worker": s.package_root / "dist" / "extensions" / "codemode" / "worker.js",
    }
    s.export_html = s.package_root / "dist" / "core" / "export-html"

    for name in ("a", "b"):
        agent_dir = s.home / ".pi" / f"agent-{name}"
        agent_dir.mkdir(parents=True)
        _write(agent_dir / "settings.json", f'{{"model": "fixture/local-{name}"}}\n')
        (agent_dir / "extensions").mkdir()
        s.agents[name] = agent_dir
    shutil.copytree(FIXTURES / "deps" / "ext-a", s.agents["a"] / "extensions" / "ext-a")
    shutil.copytree(FIXTURES / "deps" / "ext-b", s.agents["a"] / "extensions" / "ext-b")
    shutil.copytree(FIXTURES / "deps" / "hoisted" / "shared", s.home / "node_modules" / "shared")
    _copy(
        FIXTURES / "extensions" / "global-sentinel.ts",
        s.agents["a"] / "extensions" / "global-sentinel.ts",
    )
    project_ext = s.work / "project" / ".pi" / "extensions"
    project_ext.mkdir(parents=True)
    _copy(FIXTURES / "extensions" / "project-sentinel.ts", project_ext / "project-sentinel.ts")
    s.sentinels = {
        "global": s.agents["a"] / "extensions" / "global-sentinel.ts",
        "project": project_ext / "project-sentinel.ts",
        "cli": FIXTURES / "extensions" / "cli-sentinel.ts",
    }
    s.conflicting_dependencies = {
        "a": s.agents["a"] / "extensions" / "ext-a" / "node_modules" / "shared",
        "b": s.agents["a"] / "extensions" / "ext-b" / "node_modules" / "shared",
        "hoisted": s.home / "node_modules" / "shared",
    }

    _copy(FIXTURES / "bun" / "bun", s.bun, executable=True)
    _copy(FIXTURES / "tty" / "mock_tty.py", s.mock_tty, executable=True)
    _copy(FIXTURES / "rpc" / "provider.py", s.rpc_provider, executable=True)
    s.wrapper_bytes = s.wrapper.read_bytes()
    s.fixture_sources = {
        "wrapper": FIXTURES / "managed" / "launcher.sh",
        "template_css": s.export_html / "template.css",
        "template_js": s.export_html / "template.js",
    }
    return s


@contextmanager
def sandbox():
    with tempfile.TemporaryDirectory(prefix="pi-aot-fixture-") as tmp:
        yield _build(Path(tmp))
