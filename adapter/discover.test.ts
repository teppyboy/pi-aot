import { expect, test } from "bun:test";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { discover } from "./discover";
import type { Request } from "./model";

function put(path: string, content: string): void {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, content);
}

function request(agentDir: string): Request {
  return {
    schema: 1,
    op: "inspect",
    profileId: "test",
    agentDir: resolve(agentDir),
    packageRoot: resolve(agentDir, "pi-package"),
    stageDir: resolve(agentDir, "stage"),
    bundleDir: resolve(agentDir, "bundles"),
    bunPath: resolve(agentDir, "bun"),
    entries: [],
    bundleKeys: {},
    excluded: [],
    force: false,
  };
}

test("origins", async () => {
  const root = mkdtempSync(join(tmpdir(), "pi-aot-discover-"));
  const previous = process.cwd();
  try {
    const agentDir = join(root, "agent");
    const projectDir = join(root, "project");

    put(
      join(agentDir, "settings.json"),
      JSON.stringify({
        packages: [
          "npm:alpha",
          {
            source: "https://git.example.test/team/repo",
            extensions: ["extensions/git-keep.ts"],
          },
          "./local-pkg",
        ],
        extensions: [
          "./configured.ts",
          "./disabled-local.ts",
          "-disabled-local.ts",
          "-extensions/disabled.ts",
        ],
      }),
    );

    put(
      join(agentDir, "npm/node_modules/alpha/package.json"),
      JSON.stringify({
        name: "alpha",
        pi: { extensions: ["ext/npm-a.ts", "ext/npm-b.ts", "!ext/npm-b.ts"] },
      }),
    );
    put(join(agentDir, "npm/node_modules/alpha/ext/npm-a.ts"), "export default 1;\n");
    put(join(agentDir, "npm/node_modules/alpha/ext/npm-b.ts"), "export default 2;\n");

    put(join(agentDir, "git/git.example.test/team/repo/extensions/git-keep.ts"), "export default 3;\n");
    put(join(agentDir, "git/git.example.test/team/repo/extensions/git-drop.ts"), "export default 4;\n");

    put(
      join(agentDir, "local-pkg/package.json"),
      JSON.stringify({ name: "local-pkg", pi: { extensions: ["ext/local.ts"] } }),
    );
    put(join(agentDir, "local-pkg/ext/local.ts"), "export default 5;\n");

    put(join(agentDir, "configured.ts"), "export default 6;\n");
    put(join(agentDir, "disabled-local.ts"), "export default 7;\n");

    const realGlobal = join(root, "global-real.ts");
    put(realGlobal, "export default 8;\n");
    mkdirSync(join(agentDir, "extensions"), { recursive: true });
    symlinkSync(realGlobal, join(agentDir, "extensions/same.ts"));
    put(join(agentDir, "extensions/disabled.ts"), "export default 9;\n");
    put(join(agentDir, "extensions/ignored.ts"), "export default 10;\n");
    put(join(agentDir, "extensions/.gitignore"), "ignored.ts\n");
    symlinkSync(join(root, "missing.ts"), join(agentDir, "extensions/broken.ts"));

    mkdirSync(join(projectDir, ".pi/extensions"), { recursive: true });
    put(
      join(projectDir, ".pi/settings.json"),
      JSON.stringify({
        packages: ["npm:project-only"],
        extensions: ["./project.ts"],
      }),
    );
    put(join(projectDir, ".pi/extensions/same.ts"), "export default -1;\n");
    put(join(projectDir, ".pi/project.ts"), "export default -2;\n");

    put(
      join(agentDir, "tmp/extensions/npm/deadbeef/node_modules/temp-ext/package.json"),
      JSON.stringify({ name: "temp-ext", pi: { extensions: ["index.ts"] } }),
    );
    put(
      join(agentDir, "tmp/extensions/npm/deadbeef/node_modules/temp-ext/index.ts"),
      "export default 11;\n",
    );
    put(join(root, "cli-entry.ts"), "export default 12;\n");

    process.chdir(projectDir);
    const entries = await discover(request(agentDir));

    expect(entries.map((entry) => entry.source)).toEqual([
      join(agentDir, "configured.ts"),
      join(agentDir, "extensions/same.ts"),
      join(agentDir, "npm/node_modules/alpha/ext/npm-a.ts"),
      join(agentDir, "git/git.example.test/team/repo/extensions/git-keep.ts"),
      join(agentDir, "local-pkg/ext/local.ts"),
    ]);
    expect(new Set(entries.map((entry) => entry.id)).size).toBe(entries.length);
    for (const entry of entries) {
      expect(entry.origin).toBe("global");
      expect(entry.enabled).toBe(true);
      expect(entry.dependencies).toEqual([]);
      expect(entry.assets).toEqual([]);
      expect(entry.bundle).toBeNull();
      expect(entry.chunks).toEqual([]);
    }
  } finally {
    process.chdir(previous);
    rmSync(root, { recursive: true, force: true });
  }
});

test("never_imports", async () => {
  const root = mkdtempSync(join(tmpdir(), "pi-aot-discover-"));
  try {
    const agentDir = join(root, "agent");
    const marker = join(root, "imported");
    put(
      join(agentDir, "extensions/boom.ts"),
      `import { writeFileSync } from "node:fs";\nwriteFileSync(${JSON.stringify(marker)}, "ran");\nthrow new Error("imported");\n`,
    );
    const entries = await discover(request(agentDir));
    expect(entries.map((entry) => entry.source)).toEqual([join(agentDir, "extensions/boom.ts")]);
    expect(existsSync(marker)).toBe(false);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("unknown_rule_declines", async () => {
  const root = mkdtempSync(join(tmpdir(), "pi-aot-discover-"));
  try {
    const agentDir = join(root, "agent");
    put(
      join(agentDir, "settings.json"),
      JSON.stringify({
        packages: [
          {
            source: "./pkg",
            extensions: ["@(a|b).ts"],
          },
        ],
      }),
    );
    put(join(agentDir, "pkg/package.json"), JSON.stringify({ pi: { extensions: ["a.ts"] } }));
    put(join(agentDir, "pkg/a.ts"), "export default 1;\n");
    put(join(agentDir, "extensions/loose.ts"), "export default 2;\n");
    expect(await discover(request(agentDir))).toEqual([]);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
