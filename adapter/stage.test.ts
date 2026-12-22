import { expect, test } from "bun:test";
import {
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  symlinkSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import type { Request } from "./model";
import { stage } from "./stage";

const FIXTURES = resolve(import.meta.dir, "..", "tests", "fixtures");

function put(path: string, content: string): void {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, content);
}

function makePackage(root: string) {
  const modules = join(root, "install", "releases", "1.10.0", "node_modules");
  const pkg = join(modules, "@earendil-works", "pi-coding-agent");
  cpSync(join(FIXTURES, "workers", "dist"), join(pkg, "dist"), { recursive: true });
  for (const name of ["utils/photon_rs_bg", "extensions/codemode/quickjs"]) {
    renameSync(join(pkg, "dist", `${name}.txt`), join(pkg, "dist", `${name}.wasm`));
  }
  unlinkSync(join(pkg, "dist", "utils", "photon_rs_bg.wasm"));
  put(join(modules, "quickjs-wasi", "quickjs.wasm"), "quickjs-bytes");
  put(
    join(pkg, "package.json"),
    JSON.stringify({ name: "@earendil-works/pi-coding-agent", version: "1.10.0" }),
  );
  put(join(pkg, "dist", "bun", "cli.js"), "export const cli = 'bun';\n");
  put(join(pkg, "dist", "core", "extensions", "loader.js"), "export const loader = 'loader';\n");
  cpSync(join(FIXTURES, "export-html"), join(pkg, "dist", "core", "export-html"), {
    recursive: true,
  });
  put(join(pkg, "dist", "modes", "interactive", "theme", "default.json"), "{}\n");
  put(join(pkg, "dist", "modes", "interactive", "assets", "logo.png"), "png");
  put(join(pkg, "README.md"), "# pi\n");
  put(join(pkg, "CHANGELOG.md"), "changes\n");
  put(join(pkg, "docs", "usage.md"), "docs\n");
  put(join(pkg, "examples", "demo.ts"), "export default 1;\n");
  return { pkg, modules };
}

function request(pkg: string, stageDir: string): Request {
  return {
    schema: 1,
    op: "prepare",
    profileId: "test",
    agentDir: resolve(pkg, ".."),
    packageRoot: resolve(pkg),
    stageDir: resolve(stageDir),
    bundleDir: resolve(stageDir, "..", "bundles"),
    bunPath: resolve(stageDir, "..", "bun"),
    entries: [],
    bundleKeys: {},
    excluded: [],
    force: false,
  };
}

test("assets", async () => {
  const root = mkdtempSync(join(tmpdir(), "pi-aot-stage-"));
  try {
    const { pkg, modules } = makePackage(root);
    const emptyStage = join(root, "stage-missing");
    mkdirSync(emptyStage);

    await expect(stage(request(pkg, emptyStage))).rejects.toThrow(/photon|wasm/i);
    expect(existsSync(join(emptyStage, "package.json"))).toBe(false);

    put(join(modules, "@silvia-odwyer", "photon-node", "photon_rs_bg.wasm"), "wasm-bytes");
    const stageDir = join(root, "stage");
    mkdirSync(stageDir);
    const staged = await stage(request(pkg, stageDir));

    expect(staged).toBe(resolve(stageDir));
    expect(JSON.parse(readFileSync(join(staged, "package.json"), "utf8")).version).toBe("1.10.0");
    expect(JSON.parse(readFileSync(join(staged, "out", "package.json"), "utf8")).version).toBe(
      "1.10.0",
    );
    expect(
      readFileSync(join(staged, "src/extensions/codemode/worker.ts"), "utf8"),
    ).toContain("codemode-worker");
    expect(readFileSync(join(staged, "src/utils/image-resize-worker.ts"), "utf8")).toContain(
      "image-resize-worker",
    );
    for (const name of ["image-resize-core.js", "exif-orientation.js", "photon.js"]) {
      expect(existsSync(join(staged, "src/utils", name))).toBe(true);
    }
    expect(readFileSync(join(staged, "dist/bun/cli.js"), "utf8")).toStartWith(
      'import "./PI_AOT_DIRECT_BOOTSTRAP_V1.js";',
    );
    expect(existsSync(join(staged, "dist/core/extensions/loader.js"))).toBe(true);
    expect(readFileSync(join(staged, "out/photon_rs_bg.wasm"), "utf8")).toBe("wasm-bytes");
    expect(readFileSync(join(staged, "out/quickjs.wasm"), "utf8")).toBe("quickjs-bytes");
    for (const name of [
      "template.html",
      "template.css",
      "template.js",
      "vendor/marked.min.js",
      "vendor/marked-cjk-friendly.min.js",
      "vendor/highlight.min.js",
    ]) {
      expect(existsSync(join(staged, "out/export-html", name))).toBe(true);
    }
    expect(existsSync(join(staged, "out/theme/default.json"))).toBe(true);
    expect(existsSync(join(staged, "out/assets/logo.png"))).toBe(true);
    expect(existsSync(join(staged, "out/docs/usage.md"))).toBe(true);
    expect(existsSync(join(staged, "out/examples/demo.ts"))).toBe(true);
    expect(realpathSync(join(staged, "node_modules"))).toBe(realpathSync(modules));

    put(join(pkg, "package.json"), JSON.stringify({ name: "pi", version: "1.11.0" }));
    const otherStage = join(root, "stage-other");
    mkdirSync(otherStage);
    await expect(stage(request(pkg, otherStage))).rejects.toThrow(/package name/i);
    const name = "@earendil-works/pi-coding-agent";
    for (const version of [undefined, 1, ["1.11.0"], "1.11", "01.11.0", "1.11.0-beta", "1.11.0+build"]) {
      put(join(pkg, "package.json"), JSON.stringify({ name, version }));
      await expect(stage(request(pkg, otherStage))).rejects.toThrow(/version/i);
    }
    put(join(pkg, "package.json"), JSON.stringify({ name, version: "20.30.40" }));
    await stage(request(pkg, otherStage));
    rmSync(otherStage, { recursive: true });
    mkdirSync(otherStage);
    put(
      join(pkg, "package.json"),
      JSON.stringify({ name: "@earendil-works/pi-coding-agent", version: "1.10.0" }),
    );

    unlinkSync(join(pkg, "dist/core/export-html/vendor/marked-cjk-friendly.min.js"));
    await expect(stage(request(pkg, otherStage))).rejects.toThrow(/marked-cjk-friendly/);
    const linkTarget = join(root, "link-target");
    mkdirSync(linkTarget);
    const linkedStage = join(root, "stage-link");
    symlinkSync(linkTarget, linkedStage, "dir");
    await expect(stage(request(pkg, linkedStage))).rejects.toThrow(/symlink/i);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
