import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import bootstrap from "./direct.js.txt" with { type: "text" };

function hash(prefix: string, ...parts: string[]) {
  const h = createHash("sha256").update(prefix);
  for (const p of parts) {
    const len = Buffer.alloc(8);
    len.writeBigUInt64BE(BigInt(Buffer.byteLength(p)));
    h.update(len).update(p);
  }
  return h.digest("hex");
}

test.skipIf(process.platform !== "linux" || process.arch !== "x64")("compiled direct lease and manager handoff", () => {
  const home = mkdtempSync(join(tmpdir(), "direct-"));
  try {
    const agent = join(home, ".pi/agent");
    const id = hash("pi-aot-profile-v1", home, agent);
    const root = join(home, "profiles", id);
    const current = "1".repeat(64);
    const stage = join(root, "generations", current);
    const executable = join(stage, "pi");
    const manager = join(home, "manager");
    const json = (path: string, value: unknown) => writeFileSync(path, JSON.stringify(value));
    mkdirSync(stage, { recursive: true });
    mkdirSync(agent, { recursive: true });
    writeFileSync(manager, '#!/bin/sh\nprintf "%s\\n" "$@"\nexit 23\n', { mode: 0o700 });
    writeFileSync(join(home, "PI_AOT_DIRECT_BOOTSTRAP_V1.js"), bootstrap);
    writeFileSync(join(home, "cli.js"), `import './PI_AOT_DIRECT_BOOTSTRAP_V1.js';
      if (process.env.PI_AOT_RECONCILED_EXECUTABLE) throw Error('leaked');
      const lock = Bun.spawnSync(['flock', '-xn', process.execPath.replace(/pi$/, '.pi-aot-generation.json'), 'true']);
      console.log('Pi', lock.exitCode);`);
    const tools = join(home, 'tools');
    mkdirSync(tools);
    symlinkSync('/usr/bin/flock', join(tools, 'flock'));
    symlinkSync('/usr/bin/true', join(tools, 'true'));
    const env = { HOME: home, PI_AOT_HOME: home, PATH: tools };
    const build = Bun.spawnSync([process.execPath, "build", "--compile", "--aot", "--no-compile-function-source", "--outfile", executable, join(home, "cli.js")], { env });
    expect(build.stderr.toString()).toBe("");
    expect(build.exitCode).toBe(0);
    expect(readFileSync(executable).includes("PI_AOT_DIRECT_BOOTSTRAP_V1")).toBe(true);
    const upstream = { install_root: home, version: "1.10.0", executable: join(home, 'official') };
    writeFileSync(upstream.executable, 'official');
    symlinkSync(upstream.executable, join(tools, 'pi'));
    writeFileSync(join(home, "current-version"), upstream.version);
    const profile = { id, upstream, state_root: root, agent_dir: agent };
    const compiler = { path: manager, revision: "test", digest: "digest" };
    json(join(root, "compiler.json"), compiler);
    json(join(home, "registry.json"), [{ id, upstream, agentDir: agent }]);
    json(join(root, "active.json"), { schema: 1, current });
    json(join(root, "direct.json"), { schema: 1, manager, current });
    const path = join(agent, "settings.json");
    json(path, {});
    const st = statSync(path, { bigint: true });
    const metadata = { identity: `${st.dev}:${st.ino}`, modified_ns: JSON.rawJSON(String(st.mtimeNs)), size: 2 };
    const snapshot = { profile, compiler, adapter_version: "0.1.0-direct.1", target: { os: "linux", arch: "x86_64" }, install_epoch: 0,
      config_digest: hash("pi-aot-observe-v1"), watched_paths: [{ path, metadata }], entries: [] };
    const candidate = { profile, snapshot, executable, stage, validation: { trusted_smoke: true, verdict: "Verified" } };
    json(join(stage, ".pi-aot-generation.json"), { schema: 1, generation: { id: current, candidate } });
    const direct = Bun.spawnSync([executable], { env });
    expect(direct.stderr.toString()).toBe("");
    expect(direct.stdout.toString()).toBe("Pi 1\n");
    const alternate = join(home, 'alternate');
    mkdirSync(alternate);
    writeFileSync(join(alternate, 'pi'), 'another installation');
    expect(Bun.spawnSync([executable], { env: { ...env, PATH: alternate } }).exitCode).toBe(23);
    expect(Bun.spawnSync([executable], { env: { ...env, PATH: `${tools}:${alternate}` } }).exitCode).toBe(23);
    const consent = join(root, 'consent.json');
    symlinkSync(path, consent);
    const policy = join(root, 'exclusions.json');
    json(join(home, 'other-policy'), { schema: 1, manual: {}, automatic: {} });
    symlinkSync(join(home, 'other-policy'), policy);
    expect(Bun.spawnSync([executable], { env }).exitCode).toBe(23);
    rmSync(policy);
    rmSync(consent);
    const registration = { id, upstream, agentDir: agent };
    json(join(home, "registry.json"), [registration, registration]);
    expect(Bun.spawnSync([executable], { env }).exitCode).toBe(23);
    json(join(home, "registry.json"), [registration]);
    const forged = Bun.spawnSync([executable], { env: { ...env, PI_AOT_RECONCILED_EXECUTABLE: executable } });
    expect(forged.exitCode).not.toBe(0);
    expect(forged.stdout.toString()).toBe("");
    const mutation = Bun.spawnSync([executable, "install", "a b"], { env });
    expect(mutation.stdout.toString()).toBe("run\n--\ninstall\na b\n");
    expect(mutation.exitCode).toBe(23);
    const state = join(home, "installs", hash("pi-aot-install-v1", home));
    mkdirSync(state, { recursive: true });
    for (const file of ["dirty", "epoch"]) {
      writeFileSync(join(state, file), "1");
      expect(Bun.spawnSync([executable], { env }).exitCode).toBe(23);
      rmSync(join(state, file));
    }
    json(path, { packages: [] });
    const report = join(home, "fallback");
    const stale = Bun.spawnSync([executable], { env: { ...env, PI_AOT_BENCH_FALLBACK_FILE: report } });
    expect(stale.exitCode).toBe(23);
    expect(readFileSync(report, "utf8")).toBe("fallback\n");
  } finally {
    rmSync(home, { recursive: true, force: true });
  }
});
