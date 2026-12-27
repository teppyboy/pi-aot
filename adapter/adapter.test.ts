import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import {
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import type { Request } from "./model";
import { run } from "./main";

const FIXTURES = resolve(import.meta.dir, "..", "tests", "fixtures");

function put(path: string, content: string): void {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, content);
}

function tempRoot(): string {
  return mkdtempSync(join(tmpdir(), "pi-aot-adapter-"));
}

function hashFile(path: string): string {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

function syntheticLoader(): string {
  return `export const __jitiCalls = [];
export let __jitiFactory = undefined;
export function setJitiFactory(factory) { __jitiFactory = factory; }
let extensionCacheCwd;
let extensionCacheGeneration = 0;
const extensionCache = new Map();
function isCurrentCacheToken(cacheToken) {
    return cacheToken !== undefined && extensionCacheCwd === cacheToken.cwd && extensionCacheGeneration === cacheToken.generation;
}
async function getVirtualModules() { return {}; }
async function getCreateJiti() { throw new Error("no jiti"); }
async function loadExtensionModule(extensionPath, cacheToken) {
    __jitiCalls.push(extensionPath);
    return __jitiFactory;
}
async function loadExtension(extensionPath, cwd, eventBus, runtime, cacheToken) {
    const resolvedPath = extensionPath;
    try {
        const factory = await loadExtensionModule(resolvedPath, cacheToken);
        if (!factory) {
            return { extension: null, error: \`Extension does not export a valid factory function: \${extensionPath}\` };
        }
        return { extension: { path: extensionPath, factory }, error: null };
    }
    catch (err) {
        return { extension: null, error: \`Failed to load extension: \${err instanceof Error ? err.message : String(err)}\` };
    }
}
async function loadExtensionsInternal(paths, cwd, eventBus, runtime, useCache = false) {
    const extensions = [];
    const errors = [];
    const warnings = [];
    const cacheToken = useCache ? { cwd, generation: 0 } : undefined;
    const resolvedCwd = cacheToken?.cwd ?? cwd;
    const resolvedEventBus = eventBus;
    const resolvedRuntime = runtime;
    for (const extPath of paths) {
        const { extension, error } = await loadExtension(extPath, resolvedCwd, resolvedEventBus, resolvedRuntime, cacheToken);
        if (error) {
            errors.push({ path: extPath, error });
            continue;
        }
        if (extension) {
            extensions.push(extension);
        }
    }
    return { extensions, errors, warnings, runtime: resolvedRuntime };
}
export async function loadExtensions(paths, cwd, eventBus, runtime) {
    return loadExtensionsInternal(paths, cwd, eventBus, runtime);
}
export async function loadExtensionsCached(paths, cwd, eventBus, runtime) {
    return loadExtensionsInternal(paths, cwd, eventBus, runtime, true);
}
`;
}

function syntheticResourceLoader(): string {
  return `import { loadExtensionsCached } from "./extensions/loader.js";
export class ResourceLoader {
    constructor(cwd) {
        this.cwd = cwd;
        this.eventBus = undefined;
        this.noExtensions = false;
        this.resolvedExtensions = [];
        this.cliExtensions = [];
        this.resourceMetadataByPath = undefined;
    }
    mergePaths(left, right) {
        return [...new Set([...left, ...right])];
    }
    async loadCurrentExtensionSet(options) {
        const resolvedPaths = { extensions: this.resolvedExtensions };
        const cliExtensionPaths = { extensions: this.cliExtensions };
        const enabledExtensions = resolvedPaths.extensions.filter((r) => r.enabled).map((r) => r.path);
        const cliEnabledExtensions = cliExtensionPaths.extensions.filter((r) => r.enabled).map((r) => r.path);
        const extensionPaths = (this.noExtensions ? cliEnabledExtensions : this.mergePaths(cliEnabledExtensions, enabledExtensions)).filter((path) => !path.startsWith("builtin:"));
        const metadataByPath = new Map([...resolvedPaths.extensions, ...cliExtensionPaths.extensions].map((resource) => [
            resource.path,
            resource.metadata,
        ]));
        const extensionsResult = await loadExtensionsCached(extensionPaths, this.cwd, this.eventBus);
        return extensionsResult;
    }
    async loadExtensionPaths(paths, runtime) {
        const isBuiltinPath = (path) => path.startsWith("builtin:");
        const result = await loadExtensionsCached(paths.filter((path) => !isBuiltinPath(path)), this.cwd, this.eventBus, runtime);
        return result;
    }
    async loadFinalExtensionSet(extensionPaths, preTrustExtensions) {
        const remainingPaths = extensionPaths;
        const remainingExtensions = await this.loadExtensionPaths(remainingPaths, preTrustExtensions?.runtime);
        return remainingExtensions;
    }
    async reload() {
        this.resourceMetadataByPath = new Map([...this.cliExtensions, ...this.resolvedExtensions].map((resource) => [
            resource.path,
            resource.metadata,
        ]));
        const enabledExtensions = this.resolvedExtensions.filter((r) => r.enabled).map((r) => r.path);
        const cliEnabledExtensions = this.cliExtensions.filter((r) => r.enabled).map((r) => r.path);
        const extensionPaths = this.mergePaths(cliEnabledExtensions, enabledExtensions);
        const preTrustExtensions = undefined;
        const extensionsResult = await this.loadFinalExtensionSet(extensionPaths, preTrustExtensions);
        return extensionsResult;
    }
}
`;
}

function makePiPackage(root: string): string {
  const pkg = join(root, "package");
  cpSync(join(FIXTURES, "workers", "dist"), join(pkg, "dist"), { recursive: true });
  for (const name of ["utils/photon_rs_bg", "extensions/codemode/quickjs"]) {
    renameSync(join(pkg, "dist", `${name}.txt`), join(pkg, "dist", `${name}.wasm`));
  }
  mkdirSync(join(pkg, "dist", "core"), { recursive: true });
  cpSync(join(FIXTURES, "export-html"), join(pkg, "dist", "core", "export-html"), {
    recursive: true,
  });
  put(join(pkg, "dist", "bun", "cli.js"), "export const cli = 'bun';\n");
  put(join(pkg, "dist", "core", "extensions", "loader.js"), syntheticLoader());
  put(join(pkg, "dist", "core", "resource-loader.js"), syntheticResourceLoader());
  put(
    join(pkg, "dist", "core", "extensions", "virtual-modules.js"),
    'export const VIRTUAL_MODULES = {\n    "@earendil-works/pi-coding-agent": {},\n};\n',
  );
  put(
    join(pkg, "package.json"),
    JSON.stringify({ name: "@earendil-works/pi-coding-agent", version: "1.11.0" }),
  );
  return pkg;
}

function request(
  root: string,
  agentDir: string,
  pkg: string,
  stageDir: string,
  bundleDir: string,
): Request {
  return {
    schema: 1,
    op: "inspect",
    profileId: "test",
    agentDir: resolve(agentDir),
    packageRoot: resolve(pkg),
    stageDir: resolve(stageDir),
    bundleDir: resolve(bundleDir),
    bunPath: resolve(root, "bun"),
    entries: [],
    bundleKeys: {},
    excluded: [],
    force: false,
  };
}

test("refuse unowned package-shaped scratch tree", async () => {
  const root = tempRoot();
  try {
    const pkg = makePiPackage(root);
    const scratch = join(root, "foreign");
    const marker = join(scratch, "dist/bun/cli.js");
    put(marker, "foreign");
    put(join(scratch, "package.json"), JSON.stringify({ version: "1.10.0" }));
    put(join(scratch, "out/package.json"), "{}");
    await run({...request(root, join(root,"agent"), pkg, scratch, join(root,"cache")), op:"prepare"});
    expect(readFileSync(marker, "utf8")).toBe("foreign");
  } finally { rmSync(root, {recursive:true, force:true}); }
});

test("forced", async () => {
  const root = tempRoot();
  try {
    const pkg = makePiPackage(root);
    const agentDir = join(root, "agent");
    const stageDir = join(root, "stage");
    const bundleDir = join(root, "bundles");
    mkdirSync(agentDir, { recursive: true });
    mkdirSync(stageDir, { recursive: true });

    const extDir = join(agentDir, "extensions", "good");
    put(
      join(extDir, "index.ts"),
      [
        'import "fs";',
        'import "crypto";',
        'import { local } from "./local";',
        'export async function lazy() {',
        '  const mod = await import("./lazy");',
        "  return mod.lazy;",
        "}",
        'export const version = "PI_AOT_V1";',
        "export const localValue = local;",
        "export default function () {}",
      ].join("\n"),
    );
    put(join(extDir, "local.ts"), 'export const local = "local";\n');
    put(join(extDir, "lazy.ts"), 'export const lazy = "lazy";\n');

    const base = request(root, agentDir, pkg, stageDir, bundleDir);
    const inspected = await run(base);
    expect(inspected.schema).toBe(1);
    expect(inspected.cli).toBeNull();
    expect(inspected.workers).toEqual([]);
    expect(inspected.failures).toEqual([]);
    expect(inspected.entries.length).toBe(1);
    const inspectedEntry = inspected.entries[0]!;
    expect(inspectedEntry.source).toBe(join(extDir, "index.ts"));
    expect(inspectedEntry.dependencies).toContain(realpathSync(join(extDir, "local.ts")));
    expect(inspectedEntry.dependencies).toContain(realpathSync(join(extDir, "lazy.ts")));

    const bundleKey = "exact-key-v1";
    const prepareRequest: Request = {
      ...base,
      op: "prepare",
      entries: inspected.entries,
      bundleKeys: { [inspectedEntry.id]: bundleKey },
    };
    const prepared = await run(prepareRequest);
    expect(prepared.failures).toEqual([]);
    expect(prepared.cli).not.toBeNull();
    expect(existsSync(prepared.cli!)).toBe(true);
    expect(prepared.cli!.endsWith(join("dist", "bun", "cli.js"))).toBe(true);
    expect(prepared.workers.length).toBe(2);
    for (const worker of prepared.workers) expect(existsSync(worker)).toBe(true);
    expect(prepared.assets.some((asset) => asset.endsWith("photon_rs_bg.wasm"))).toBe(true);
    expect(
      prepared.assets.some((asset) => asset.endsWith(join("export-html", "template.html"))),
    ).toBe(true);
    const firstEntry = prepared.entries[0]!;
    expect(firstEntry.bundle).not.toBeNull();
    expect(existsSync(firstEntry.bundle!)).toBe(true);
    expect(firstEntry.chunks.length).toBeGreaterThan(0);
    for (const chunk of firstEntry.chunks) expect(existsSync(chunk)).toBe(true);
    expect(firstEntry.dependencies).toContain(realpathSync(join(extDir, "local.ts")));
    expect(firstEntry.dependencies).toContain(realpathSync(join(extDir, "lazy.ts")));

    const stagedLoader = readFileSync(
      join(stageDir, "dist", "core", "extensions", "loader.js"),
      "utf8",
    );
    expect(stagedLoader).toContain("pi-aot patch v1");
    const stagedResourceLoader = readFileSync(
      join(stageDir, "dist", "core", "resource-loader.js"),
      "utf8",
    );
    expect(stagedResourceLoader).toContain("pi-aot resource origins v1");
    expect(stagedResourceLoader).toContain("__piAotOrigins(metadataByPath, cliEnabledExtensions)");
    expect(stagedResourceLoader).toContain("__piAotOrigins(this.resourceMetadataByPath, cliEnabledExtensions)");

    const firstHash = hashFile(firstEntry.bundle!);
    expect(readFileSync(firstEntry.bundle!, "utf8")).toContain("PI_AOT_V1");

    // An exact key hit trusts the cached chunks: an invalid source with the same key skips bundling.
    put(inspectedEntry.source, "const = ;\n");
    const cached = await run(prepareRequest);
    expect(cached.failures).toEqual([]);
    expect(cached.entries[0]!.bundle).toBe(firstEntry.bundle);
    expect(hashFile(cached.entries[0]!.bundle!)).toBe(firstHash);
    expect(readFileSync(cached.entries[0]!.bundle!, "utf8")).toContain("PI_AOT_V1");

    // A forced rebuild bypasses the JS cache and produces new bytes.
    put(
      inspectedEntry.source,
      'export const version = "PI_AOT_V2";\nexport default function () {}\n',
    );
    const forced = await run({ ...prepareRequest, force: true });
    expect(forced.failures).toEqual([]);
    const forcedEntry = forced.entries[0]!;
    expect(forcedEntry.bundle).not.toBeNull();
    expect(hashFile(forcedEntry.bundle!)).not.toBe(firstHash);
    expect(readFileSync(forcedEntry.bundle!, "utf8")).toContain("PI_AOT_V2");

    // Unresolved externals stay runtime-loaded with an attributed failure, never flattened.
    const badDir = join(agentDir, "extensions", "bad");
    put(
      join(badDir, "index.ts"),
      'import { nope } from "missing-external-package";\nexport default function () { return nope; }\n',
    );
    const reinspected = await run(base);
    const badEntry = reinspected.entries.find((entry) => entry.source === join(badDir, "index.ts"));
    expect(badEntry).toBeDefined();
    expect(
      reinspected.failures.some(
        (failure) => failure.entryId === badEntry!.id && failure.phase === "inspect",
      ),
    ).toBe(true);
    const goodEntry = reinspected.entries.find((entry) => entry.source === inspectedEntry.source);
    expect(goodEntry).toBeDefined();
    const bundleKeys: Record<string, string> = {};
    for (const entry of reinspected.entries) bundleKeys[entry.id] = `key:${entry.id}`;
    const mixed = await run({
      ...base,
      op: "prepare",
      entries: reinspected.entries,
      bundleKeys,
    });
    expect(
      mixed.failures.some(
        (failure) => failure.entryId === badEntry!.id && failure.phase === "inspect",
      ),
    ).toBe(true);
    const mixedBad = mixed.entries.find((entry) => entry.id === badEntry!.id)!;
    const mixedGood = mixed.entries.find((entry) => entry.id === goodEntry!.id)!;
    expect(mixedBad.bundle).toBeNull();
    expect(mixedBad.chunks).toEqual([]);
    expect(mixedGood.bundle).not.toBeNull();
    const mixedLoader = readFileSync(
      join(stageDir, "dist", "core", "extensions", "loader.js"),
      "utf8",
    );
    expect(mixedLoader).not.toContain(join(badDir, "index.ts"));
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("directory manifest keeps Pi dispatch identity while bundling its sole index", async () => {
  const root = tempRoot();
  try {
    const agent = join(root, "agent");
    const dir = join(agent, "npm/node_modules/example");
    const index = join(dir, "index.ts");
    put(join(agent, "settings.json"), JSON.stringify({ packages: ["npm:example"] }));
    put(join(dir, "package.json"), JSON.stringify({ pi: { extensions: ["./"] } }));
    put(index, "export default function () {}");
    const req = request(root, agent, makePiPackage(root), join(root, "stage"), join(root, "cache"));
    mkdirSync(req.stageDir);
    const { entries } = await run(req);
    expect(entries[0]!.source).toBe(dir);
    expect(entries[0]!.dependencies).toContain(index);
    const reply = await run({ ...req, op: "prepare", entries });
    expect(reply.failures).toEqual([]);
    expect(reply.entries[0]!.source).toBe(dir);
    expect(reply.entries[0]!.bundle).not.toBeNull();
    put(join(dir, "index.js"), "export default function () {}");
    expect((await run(req)).failures).toHaveLength(1);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("origins", async () => {
  const root = tempRoot();
  try {
    const pkg = makePiPackage(root);
    const agentDir = join(root, "agent");
    const stageDir = join(root, "stage");
    const bundleDir = join(root, "bundles");
    mkdirSync(agentDir, { recursive: true });
    mkdirSync(stageDir, { recursive: true });

    const source = join(agentDir, "extensions", "origin", "index.ts");
    put(source, 'export default function () { return "embedded-result"; }\n');

    const base = request(root, agentDir, pkg, stageDir, bundleDir);
    const inspected = await run(base);
    expect(inspected.failures).toEqual([]);
    const entry = inspected.entries[0]!;
    expect(entry.source).toBe(source);
    const prepared = await run({
      ...base,
      op: "prepare",
      entries: inspected.entries,
      bundleKeys: { [entry.id]: "origin-key" },
    });
    expect(prepared.failures).toEqual([]);
    expect(prepared.entries[0]!.bundle).not.toBeNull();

    const loaderModule = (await import(
      pathToFileURL(join(stageDir, "dist", "core", "extensions", "loader.js")).href
    )) as any;
    const { ResourceLoader } = (await import(
      pathToFileURL(join(stageDir, "dist", "core", "resource-loader.js")).href
    )) as any;
    const jiti = function jiti() {
      return "jiti-result";
    };
    loaderModule.setJitiFactory(jiti);

    const resource = (metadata: unknown) => ({ path: source, enabled: true, metadata });
    const cases: { name: string; metadata: unknown; embedded: boolean; cli: boolean }[] = [
      {
        name: "user-auto",
        metadata: { source: "auto", scope: "user", origin: "top-level" },
        embedded: true,
        cli: false,
      },
      {
        name: "user-local-package",
        metadata: { source: "./packages/example", scope: "user", origin: "package" },
        embedded: true,
        cli: false,
      },
      {
        name: "user-package",
        metadata: { source: "npm:origin", scope: "user", origin: "package" },
        embedded: true,
        cli: false,
      },
      {
        name: "user-local",
        metadata: { source: "local", scope: "user", origin: "top-level" },
        embedded: true,
        cli: false,
      },
      {
        name: "project",
        metadata: { source: "local", scope: "project", origin: "top-level" },
        embedded: false,
        cli: false,
      },
      {
        name: "cli-temporary",
        metadata: { source: "cli", scope: "temporary", origin: "top-level" },
        embedded: false,
        cli: true,
      },
      {
        name: "cli-user-scope",
        metadata: { source: "cli", scope: "user", origin: "top-level" },
        embedded: false,
        cli: true,
      },
      {
        name: "project-source",
        metadata: { source: "project", scope: "user", origin: "top-level" },
        embedded: false,
        cli: false,
      },
      { name: "unknown-user-source", metadata: {source: "unknown", scope: "user", origin: "package"}, embedded: false, cli: false },
      { name: "unknown", metadata: undefined, embedded: false, cli: false },
    ];

    for (const testCase of cases) {
      for (const dispatch of ["bootstrap", "final"] as const) {
        const loader = new ResourceLoader(root);
        if (testCase.cli) {
          loader.resolvedExtensions = [resource({ source: "local", scope: "user", origin: "top-level" })];
          loader.cliExtensions = [resource(testCase.metadata)];
        } else {
          loader.resolvedExtensions = [resource(testCase.metadata)];
          loader.cliExtensions = [];
        }
        const before = loaderModule.__jitiCalls.length;
        const result =
          dispatch === "bootstrap"
            ? await loader.loadCurrentExtensionSet({ includeInlineFactories: true })
            : await loader.reload();
        expect(result.errors).toEqual([]);
        expect(result.extensions.length).toBe(1);
        const factory = result.extensions[0].factory;
        if (testCase.embedded) {
          expect(factory()).toBe("embedded-result");
          expect(loaderModule.__jitiCalls.length).toBe(before);
        } else {
          expect(factory).toBe(jiti);
          expect(factory()).toBe("jiti-result");
          expect(loaderModule.__jitiCalls.length).toBe(before + 1);
        }
      }
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("inspect_graph", async () => {
  const root = tempRoot();
  try {
    const agentDir = join(root, "agent");
    const extDir = join(agentDir, "extensions", "graph");
    const marker = join(root, "executed");
    put(
      join(extDir, "index.ts"),
      [
        'import { writeFileSync } from "node:fs";',
        'import { shared } from "shared";',
        'import { local } from "./local";',
        `writeFileSync(${JSON.stringify(marker)}, "ran");`,
        'export const asset = new URL("./asset.txt", import.meta.url);',
        "export const values = [shared, local];",
        "export default function () {}",
      ].join("\n"),
    );
    put(join(extDir, "local.ts"), 'import { nested } from "./nested";\nexport const local = nested;\n');
    put(join(extDir, "nested.ts"), "export const nested = 1;\n");
    put(join(extDir, "asset.txt"), "asset\n");
    put(
      join(extDir, "node_modules", "shared", "package.json"),
      JSON.stringify({ name: "shared", version: "1.0.0", type: "module", main: "index.js" }),
    );
    put(
      join(extDir, "node_modules", "shared", "index.js"),
      'import { inner } from "./inner.js";\nexport const shared = inner;\n',
    );
    put(join(extDir, "node_modules", "shared", "inner.js"), "export const inner = 2;\n");

    const base = request(
      root,
      agentDir,
      makePiPackage(root),
      join(root, "stage"),
      join(root, "bundles"),
    );
    const reply = await run(base);
    expect(existsSync(marker)).toBe(false);
    expect(reply.cli).toBeNull();
    expect(reply.workers).toEqual([]);
    expect(reply.failures).toEqual([]);
    expect(reply.entries.length).toBe(1);
    const entry = reply.entries[0]!;
    expect(entry.source).toBe(join(extDir, "index.ts"));
    expect(entry.bundle).toBeNull();
    expect(entry.dependencies).toEqual([...entry.dependencies].sort());
    for (const dep of [
      realpathSync(join(extDir, "local.ts")),
      realpathSync(join(extDir, "nested.ts")),
      realpathSync(join(extDir, "node_modules", "shared", "index.js")),
      realpathSync(join(extDir, "node_modules", "shared", "inner.js")),
    ]) {
      expect(entry.dependencies).toContain(dep);
    }
    // Assets are read from their real location at run time, so an edit needs no rebuild.
    expect(entry.assets).toEqual([]);
    expect(reply.watchPaths).toContain(entry.source);
    for (const dep of entry.dependencies) expect(reply.watchPaths).toContain(dep);
    expect(reply.watchPaths).toContain(resolve(agentDir, "extensions"));
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("only a missing static import excludes an extension", async () => {
  const root = tempRoot();
  try {
    const agentDir = join(root, "agent");
    const sources: Record<string, string> = {
      computed: 'export default async (p) => import(p);',
      literal: 'export const s = "import.meta.url"; export default () => s;',
      lazy: 'export default async () => { try { return await import("absent-peer"); } catch {} };',
      guarded: 'export default () => { try { return require("absent-peer"); } catch {} };',
      behind: 'export default () => import("./behind-lazy");',
      missing: 'import "absent-peer"; export default () => {};',
      nested: 'import "./nested-dep"; export default () => {};',
    };
    for (const [name, source] of Object.entries(sources)) {
      put(join(agentDir, "extensions", name, "index.ts"), source);
    }
    put(join(agentDir, "extensions/behind/behind-lazy.ts"), 'import "absent-peer";');
    put(join(agentDir, "extensions/nested/nested-dep.ts"), 'import "absent-peer";');
    const reply = await run(
      request(root, agentDir, makePiPackage(root), join(root, "stage"), join(root, "bundles")),
    );
    const failed = reply.failures.map(failure => {
      expect(failure.reason).toContain("cannot resolve absent-peer from");
      return reply.entries.find(entry => entry.id === failure.entryId)!;
    });
    expect(failed.map(entry => basename(dirname(entry.source))).sort()).toEqual(["missing", "nested"]);
    // Repairing any file the failed graph reached must be noticed.
    const nested = failed.find(entry => entry.source.includes("nested"))!;
    expect(nested.dependencies).toEqual([realpathSync(join(agentDir, "extensions/nested/nested-dep.ts"))]);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("protocol", async () => {
  const root = tempRoot();
  try {
    const agentDir = join(root, "agent");
    mkdirSync(agentDir, { recursive: true });
    const base = request(
      root,
      agentDir,
      join(root, "package"),
      join(root, "stage"),
      join(root, "bundles"),
    );
    await expect(run({ ...base, schema: 2 as any })).rejects.toThrow(/schema/i);
    await expect(run({ ...base, op: "compile" as any })).rejects.toThrow(/op/i);

    const mainPath = join(import.meta.dir, "main.ts");
    const invalid = spawnSync(process.execPath, [mainPath], {
      input: JSON.stringify({ schema: 2 }),
      encoding: "utf8",
    });
    expect(invalid.status).not.toBe(0);
    expect(invalid.stdout).toBe("");
    expect(invalid.stderr.length).toBeGreaterThan(0);

    const valid = spawnSync(process.execPath, [mainPath], {
      input: JSON.stringify(base),
      encoding: "utf8",
    });
    expect(valid.status).toBe(0);
    const reply = JSON.parse(valid.stdout);
    expect(reply).toEqual({
      schema: 1,
      entries: [],
      watchPaths: expect.any(Array),
      cli: null,
      workers: [],
      assets: [],
      failures: [],
    });
    expect(valid.stderr).toBe("");
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
