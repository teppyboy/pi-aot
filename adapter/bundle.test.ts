import { expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, unlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, toNamespacedPath } from "node:path";
import { pathToFileURL } from "node:url";
import { buildGraph, bundle, cached, hostModules } from "./bundle";
import type { Entry, Request } from "./model";
import runtime from "./runtime.js.txt" with { type: "text" };

// The project's native build flags, from src/compile.rs.
const FLAGS = [
  "--compile", "--aot", "--no-compile-function-source", "--aot-allow-code-from-disk",
  "--no-compile-autoload-bunfig", "--no-compile-autoload-dotenv", "--compile-autoload-package-json",
];
const PI = "@earendil-works/pi-coding-agent";
const TUI = "@earendil-works/pi-tui";

function put(path: string, content: string): void {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, content);
}

function pack(dir: string, manifest: object, files: Record<string, string>): void {
  put(join(dir, "package.json"), JSON.stringify(manifest));
  for (const [name, content] of Object.entries(files)) put(join(dir, name), content);
}

function setup() {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "pi-aot-bundle-")));
  const packageRoot = join(root, "pi");
  put(
    join(packageRoot, "dist/core/extensions/virtual-modules.js"),
    `export const VIRTUAL_MODULES = {\n    typebox: a,\n    "${PI}": b,\n    "${TUI}": c,\n};\n`,
  );
  const entries: Entry[] = [];
  const extension = (name: string, source: string) => {
    const file = join(root, name, "index.ts");
    put(file, source);
    entries.push({
      id: name, origin: "global", source: file, enabled: true,
      dependencies: [], assets: [], bundle: null, chunks: [],
    });
    return dirname(file);
  };
  const req: Request = {
    schema: 1, op: "prepare", profileId: "test", agentDir: root, packageRoot,
    stageDir: join(root, "stage"), bundleDir: join(root, "bundles"), bunPath: process.execPath,
    entries, bundleKeys: {}, excluded: [], force: false,
  };
  return { root, req, entries, extension, hosts: hostModules(packageRoot) };
}

/** Compile the bundles as a Pi build would; each run prints every extension's result as JSON. */
function compile(root: string, bundles: string[]): () => Record<string, any>[] {
  const main = join(root, "main.ts");
  const calls = bundles.map(path => `await (await import(${JSON.stringify(path)})).default()`);
  put(main, `${runtime}
const tui = { Text: class {} };
globalThis.host = tui;
__piAotInstall({ typebox: { Type: 1 }, "${PI}": {}, "${TUI}": tui }, async () => (file, options) => ({
  esmResolve: name => Bun.resolveSync(name, __piAotDirname(file)),
  import: async target => ({ ...(await import(target)), jiti: Object.keys(options.virtualModules).length }),
}));
console.log(JSON.stringify([${calls.join(", ")}]));
`);
  const binary = join(root, process.platform === "win32" ? "main.exe" : "main");
  const env = { ...process.env, NODE_ENV: undefined };
  const built = spawnSync(process.execPath, ["build", ...FLAGS, main, "--outfile", binary], { encoding: "utf8", env });
  if (built.status !== 0) throw new Error(built.stderr);
  return () => {
    const result = spawnSync(binary, { encoding: "utf8", env });
    if (result.status !== 0) throw new Error(result.stderr);
    return JSON.parse(result.stdout);
  };
}

test("host modules come from the installed Pi", () => {
  const { root, req, hosts } = setup();
  try {
    expect([...hosts]).toEqual(["typebox", PI, TUI]);
    put(join(req.packageRoot, "dist/core/extensions/virtual-modules.js"), "export const OTHER = {};");
    expect(() => hostModules(req.packageRoot)).toThrow("unsupported Pi layout");
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("compiled extensions keep Node's module behaviour and their real location", async () => {
  const { root, req, entries, extension, hosts } = setup();
  try {
    const ext = extension("one", `
import { createRequire } from "node:module";
import { existsSync } from "node:fs";
import { helper } from "helper";
import { counter } from "counter";
import own from "./own";
import type { Missing } from "./types";
import { AlsoType, value } from "./types";
import tui, { Text, Absent } from "${TUI}";
import WebSocket from "ws";
import esModule from "es-module";
import data from "./data.json";
export { AlsoType };
class Loader { import(name: string) { return "method " + name; } }
const code = async (run: () => unknown) => { try { return await run(); } catch (e: any) { return e.code; } };
export default async () => {
  const require = createRequire(import.meta.url);
  const name = ["./asset", "txt"].join(".");
  const file = require.resolve("./core.cjs");
  delete require.cache[file];
  return {
    url: import.meta.url, dir: __dirname, text: "import(x) import.meta.url", value, data: data.a,
    asset: existsSync(new URL(name, import.meta.url)), disk: require(file),
    helper: helper(), counter: ++counter.n, own: ++own.n, method: new Loader().import("x"),
    host: Text === globalThis.host.Text && tui.Text === Text, absent: Absent === undefined,
    ws: WebSocket.npm, interop: typeof esModule, env: String(process.env.NODE_ENV),
    computed: (await import(["./late", "ts"].join("."))).late,
    peer: await code(async () => (await import("peer")).peer), required: await code(() => require("peer").peer),
    lazy: (await import("./lazy")).lazy,
  };
};`);
    extension("two", `
import { counter } from "counter";
import own from "../one/own";
export default () => ({ counter: ++counter.n, own: ++own.n });`);
    put(join(ext, "own.ts"), "export default { n: 0 };");
    put(join(ext, "types.ts"), "export interface Missing {} export type AlsoType = 1; export const value = 7;");
    put(join(ext, "data.json"), '{"a":1}');
    put(join(ext, "asset.txt"), "asset");
    put(join(ext, "core.cjs"), "module.exports = 'v1';");
    put(join(ext, "late.ts"), "export const late: string = 'late';");
    put(join(ext, "lazy.ts"), "export const lazy = import.meta.filename;");
    const modules = join(root, "node_modules");
    pack(join(modules, "counter"), { type: "module", main: "i.js" }, { "i.js": "export const counter = { n: 0 };" });
    pack(join(modules, "ws"), { main: "i.js" }, { "i.js": "exports.npm = true;" });
    pack(join(modules, "es-module"), { main: "i.js" }, {
      "i.js": 'Object.defineProperty(exports, "__esModule", { value: true }); exports.default = () => {};',
    });
    pack(join(modules, "helper"), { exports: { bun: "./bun.js", node: "./i.cjs" } }, {
      "bun.js": "throw new Error('not under Node');",
      "i.cjs": `
const load = name => { try { return require(name); } catch (e) { return e.code; } };
let native; try { native = require("./missing.node"); } catch (e) { native = e.code; }
exports.helper = () => ({ dir: __dirname, file: __filename, computed: load("./" + "b.cjs"), native, bare: require("path").sep });`,
      "b.cjs": "module.exports = 'b';",
    });

    const bundled = await bundle(req, entries, hosts);
    const run = compile(root, bundled.map(entry => entry.bundle));
    const [one, two] = run();
    const helper = join(modules, "helper");
    expect(one).toEqual({
      url: pathToFileURL(join(ext, "index.ts")).href, dir: ext, text: "import(x) import.meta.url", value: 7, data: 1,
      asset: true, disk: "v1",
      helper: { dir: helper, file: join(helper, "i.cjs"), computed: "b", native: "MODULE_NOT_FOUND", bare: require("path").sep },
      counter: 1, own: 1, method: "method x", host: true, absent: true,
      ws: true, interop: "function", env: "undefined", computed: "late",
      peer: "ERR_MODULE_NOT_FOUND", required: "MODULE_NOT_FOUND", lazy: join(ext, "lazy.ts"),
    });
    // Node shares npm modules between extensions; Pi's loader gives each its own copy of its sources.
    expect(two).toEqual({ counter: 2, own: 1 });

    // Code read from disk follows later edits, and an optional peer can be installed after the build.
    put(join(ext, "core.cjs"), "module.exports = 'v2';");
    pack(join(modules, "peer"), { main: "i.js" }, { "i.js": "exports.peer = 'installed';" });
    expect(run()[0]).toMatchObject({ disk: "v2", peer: "installed", required: "installed" });
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}, 60_000);

test("CommonJS, import methods and computed paths behave as under Node", async () => {
  const { root, req, entries, extension, hosts } = setup();
  try {
    const ext = extension("one", `
import sloppy from "sloppy";
import table from "table";
import first from "./both";
import { TimeoutError as A } from "ea";
import { TimeoutError as B } from "eb";
const o = { a: 1, import(x: any) { return "o" + x; } };
class C { static async import(x: any) { return "c" + x; } get y() { return 1; } }
class D { get import() { return "d"; } }
export default async () => ({
  sloppy: sloppy(), table: table.load(), first, names: [new A().name, new B().name],
  methods: [o.import(1), await C.import(2), new D().import, (await import("./lazy")).lazy, "import(é)"],
});`);
    put(join(ext, "lazy.ts"), "export const lazy = 9;");
    put(join(ext, "both.js"), "module.exports = 'js';");
    put(join(ext, "both.ts"), "export default 'ts';");
    const modules = join(root, "node_modules");
    pack(join(modules, "sloppy"), { main: "i.js" }, {
      "i.js": "require('./' + 'dep'); module.exports = function () { with ({ a: 1 }) { total = a; } return [total, typeof arguments.callee]; };",
      "dep.js": "",
    });
    pack(join(modules, "table"), { main: "i.js" }, {
      "i.js": "exports.names = []; exports.load = () => { require('./locale/' + 'fr'); return exports.names; };",
      "locale/fr.js": "require('../i').names.push('fr');",
    });
    for (const name of ["ea", "eb"]) {
      pack(join(modules, name), { type: "module", main: "i.js" }, {
        "i.js": "import './side.js'; export class TimeoutError extends Error { constructor() { super(); this.name = this.constructor.name; } }",
        "side.js": "globalThis.side = 1;",
      });
    }
    // The manager passes extended paths on Windows. They break relative requires, so no module may see one.
    entries[0]!.source = toNamespacedPath(entries[0]!.source);
    const [built] = await bundle(req, entries, hosts);
    expect(compile(root, [built!.bundle])()[0]).toEqual({
      sloppy: [1, "function"], table: ["fr"], first: "js", names: ["TimeoutError", "TimeoutError"],
      methods: ["o1", "c2", "d", 9, "import(é)"],
    });

    // Tools read from a directory share state with files that a bundle would duplicate.
    extension("two", 'export default async (name: string) => import("./tools/" + name);');
    const graph = await buildGraph([entries[1]!.source], hosts);
    expect(graph.failure).toStartWith("unsafe dynamic import: ");
    expect((await buildGraph([entries[0]!.source], hosts)).dependencies).toContain(toNamespacedPath(join(modules, "table/package.json")));
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}, 60_000);

test("cached bundles are reused only while intact and for the same inputs", async () => {
  const { root, req, entries, extension, hosts } = setup();
  try {
    const ext = extension("one", 'export default () => import("./lazy");');
    put(join(ext, "lazy.ts"), "export const lazy = 1;");
    entries[0]!.dependencies = [join(ext, "lazy.ts")];
    expect(cached(req, entries, hosts)).toBeNull();
    const [built] = await bundle(req, entries, hosts);
    expect(built!.chunks.length).toBeGreaterThan(0);
    expect(cached(req, entries, hosts)).toEqual([built!]);
    expect(cached({ ...req, force: true }, entries, hosts)).toBeNull();
    expect(cached(req, entries, new Set([...hosts, "new-host"]))).toBeNull();
    expect(cached({ ...req, bundleKeys: { one: "other" } }, entries, hosts)).toBeNull();
    put(join(ext, "lazy.ts"), "export const lazy = 2;");
    expect(cached(req, entries, hosts)).toBeNull();
    const [rebuilt] = await bundle(req, entries, hosts);
    expect(rebuilt!.chunks.map(path => readFileSync(path, "utf8")).join("")).toContain("lazy = 2");
    unlinkSync(rebuilt!.chunks[0]!);
    expect(cached(req, entries, hosts)).toBeNull();
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
