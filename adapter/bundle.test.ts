import { expect, test } from "bun:test";
import {
  existsSync, readFileSync, renameSync,
  mkdirSync,
  mkdtempSync,
  realpathSync,
  rmSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { bundle } from "./bundle";
import type { Entry, Request } from "./model";

function put(path: string, content: string): void {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, content);
}

function makeEntry(id: string, source: string): Entry {
  return {
    id,
    origin: "global",
    source,
    enabled: true,
    dependencies: [],
    assets: [],
    bundle: null,
    chunks: [],
  };
}

function sharedPackage(root: string, version: string): string {
  put(
    join(root, "package.json"),
    JSON.stringify({ name: "shared", version, type: "module", main: "index.js" }),
  );
  const file = join(root, "index.js");
  put(file, `export const shared = ${JSON.stringify(version)};\n`);
  return file;
}

test("nested", async () => {
  const root = mkdtempSync(join(tmpdir(), "pi-aot-bundle-"));
  try {
    const stageDir = join(root, "stage");
    put(join(stageDir, "dist/index.js"), 'export const sdk = "staged-sdk";\n');
    put(
      join(stageDir, "dist/core/extensions/pi-ai-extension-view.js"),
      'export const aiView = "staged-ai";\n',
    );

    const bundleDir = join(root, "bundles");
    const extA = join(root, "agents/a/extensions/ext-a");
    const extB = join(root, "agents/b/extensions/ext-b");
    const sharedA = sharedPackage(join(extA, "node_modules/shared"), "1.0.0");
    const sharedB = sharedPackage(join(extB, "node_modules/shared"), "2.0.0");
    put(join(extA, "asset.txt"), "resource");
    put(join(extA, "lazy.ts"), 'export const lazy = "lazy-ok";\n');
    put(
      join(extA, "index.ts"),
      `${[
        'import { shared } from "shared";',
        'import * as sdkNew from "@earendil-works/pi-coding-agent";',
        'import * as sdkLegacy from "@mariozechner/pi-coding-agent";',
        'import * as aiNew from "@earendil-works/pi-ai";',
        'import * as aiLegacy from "@mariozechner/pi-ai/compat";',
        "export { shared };",
        "export const sdkValues = [sdkNew.sdk, sdkLegacy.sdk];",
        "export const aiValues = [aiNew.aiView, aiLegacy.aiView];",
        'export const assetUrl = new URL("./asset.txt", import.meta.url).href;',
        "export async function lazy() {",
        '  const mod = await import("./lazy");',
        "  return mod.lazy;",
        "}",
      ].join("\n")}\n`,
    );
    put(
      join(extB, "index.ts"),
      'import { shared } from "shared";\nexport { shared };\n',
    );

    const a = makeEntry("entry-a", join(extA, "index.ts"));
    const b = makeEntry("entry-b", join(extB, "index.ts"));
    const req: Request = {
      schema: 1,
      op: "prepare",
      profileId: "test",
      agentDir: join(root, "agent"),
      packageRoot: stageDir,
      stageDir,
      bundleDir,
      bunPath: process.execPath,
      entries: [a, b],
      bundleKeys: { "entry-a": "key-a", "entry-b": "key-b" },
      excluded: [],
      force: false,
    };

    const firstA = await bundle(req, a);
    const firstB = await bundle(req, b);
    expect(firstA.bundle).not.toBeNull();
    expect(firstB.bundle).not.toBeNull();
    expect(firstA.bundle).not.toBe(firstB.bundle);
    expect(resolve(firstA.bundle!)).toBe(firstA.bundle!);
    expect(resolve(firstB.bundle!)).toBe(firstB.bundle!);
    expect(existsSync(firstA.bundle!)).toBe(true);
    expect(existsSync(firstB.bundle!)).toBe(true);
    expect(firstA.dependencies).toContain(realpathSync(sharedA));
    expect(firstA.dependencies).not.toContain(realpathSync(sharedB));
    expect(firstB.dependencies).toContain(realpathSync(sharedB));

    const modA = await import(pathToFileURL(firstA.bundle!).href);
    const modB = await import(pathToFileURL(firstB.bundle!).href);
    expect(modA.shared).toBe("1.0.0");
    expect(modB.shared).toBe("2.0.0");
    expect(modA.sdkValues).toEqual(["staged-sdk", "staged-sdk"]);
    expect(modA.aiValues).toEqual(["staged-ai", "staged-ai"]);
    expect(modA.assetUrl).toBe(pathToFileURL(join(extA, "asset.txt")).href);
    expect(firstA.chunks.length).toBeGreaterThan(0);
    expect(await modA.lazy()).toBe("lazy-ok");
    for (const chunk of firstA.chunks) expect(existsSync(chunk)).toBe(true);

    const missingChunk = firstA.chunks[0]!;
    unlinkSync(missingChunk);
    const secondA = await bundle(req, firstA);
    expect(existsSync(missingChunk)).toBe(true);
    expect(secondA.chunks).toContain(missingChunk);
    expect(existsSync(secondA.bundle!)).toBe(true);
    const next = join(root, "new-stage");
    renameSync(stageDir, next);
    const rebuilt = await bundle({ ...req, stageDir: next }, a);
    const js = [rebuilt.bundle!, ...rebuilt.chunks].map(p => readFileSync(p, "utf8")).join("");
    expect(js).not.toContain(stageDir);
    expect(js).toContain(next);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
