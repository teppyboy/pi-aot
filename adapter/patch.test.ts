import { expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { pathToFileURL } from "node:url";
import type { Entry } from "./model";
import { patch } from "./patch";

function entry(overrides: Partial<Entry>): Entry {
  return {
    id: "entry",
    origin: "global",
    source: "/tmp/global/extensions/entry.ts",
    enabled: true,
    dependencies: [],
    assets: [],
    bundle: "/tmp/bundles/entry.mjs",
    chunks: [],
    ...overrides,
  };
}

function put(path: string, content: string): void {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, content);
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
    if (cacheToken && extensionCache.has(extensionPath)) return extensionCache.get(extensionPath);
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
    extensionCacheCwd = cwd;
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

let serial = 0;

async function importSource(root: string, source: string): Promise<any> {
  const file = join(root, `loader-${serial++}.mjs`);
  writeFileSync(file, source);
  return await import(`${pathToFileURL(file).href}?case=${serial}`);
}

function tempRoot(): string {
  return mkdtempSync(join(tmpdir(), "pi-aot-patch-"));
}

function bundleSource(name: string, marker?: string): string {
  const sideEffect = marker ? `import { writeFileSync } from "node:fs";\nwriteFileSync(${JSON.stringify(marker)}, "ran");\n` : "";
  return `${sideEffect}export default function ${name}() { return ${JSON.stringify(name)}; }\nexport const named = 1;\n`;
}

test("anchors", async () => {
  const root = tempRoot();
  try {
    const entries = [entry({ source: join(root, "global/extensions/same.ts"), bundle: join(root, "bundles/same.mjs") })];
    expect(() => patch("", entries)).toThrow(/anchor/i);

    const valid = syntheticLoader();
    const duplicated = valid.replace(
      "export async function loadExtensionsCached(paths, cwd, eventBus, runtime) {\n    return loadExtensionsInternal(paths, cwd, eventBus, runtime, true);\n}",
      "export async function loadExtensionsCached(paths, cwd, eventBus, runtime) {\n    return loadExtensionsInternal(paths, cwd, eventBus, runtime, true);\n}\nexport async function loadExtensionsCached(paths, cwd, eventBus, runtime) {\n    return loadExtensionsInternal(paths, cwd, eventBus, runtime, true);\n}",
    );
    expect(duplicated).not.toBe(valid);
    expect(() => patch(duplicated, entries)).toThrow(/anchor/i);

    const globalSource = join(root, "global/extensions/same.ts");
    const localSource = join(root, "project/.pi/extensions/same.ts");
    const bundle = join(root, "bundles/same.mjs");
    put(bundle, bundleSource("embedded"));
    const patched = patch(valid, [entry({ source: globalSource, bundle })]);
    expect(() => patch(patched, [entry({ source: globalSource, bundle })])).toThrow(/already patched/i);
    const loader = await importSource(root, patched);
    const jiti = function jiti() {};
    loader.setJitiFactory(jiti);

    const local = await loader.loadExtensionsCached(
      [localSource],
      root,
      undefined,
      undefined,
      new Map([[localSource, "global"]]),
    );
    expect(loader.__jitiCalls).toEqual([localSource]);
    expect(local.extensions.map((item: any) => item.path)).toEqual([localSource]);
    expect(local.extensions[0].factory).toBe(jiti);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("Windows extended paths dispatch only for the same global source", async () => {
  const root = tempRoot();
  try {
    const bundle = join(root, "entry.mjs");
    put(bundle, bundleSource("embedded"));
    const source = String.raw`D:\agent folder\extensions\entry.ts`;
    const extended = "\\\\?\\" + source;
    const entries = [entry({ source: extended, bundle })];
    const loader = await importSource(root, patch(syntheticLoader(), entries, "win32"));
    const jiti = function jiti() {};
    loader.setJitiFactory(jiti);
    for (const [path, origin, expected] of [
      [source, "global", "embedded"], [extended, "global", "embedded"],
      [source, "cli", "jiti"], [source, "project", "jiti"],
      [source.replace("entry.ts", "other.ts"), "global", "jiti"],
    ]) {
      const result = await loader.loadExtensionsCached([path], root, undefined, undefined, new Map([[path, origin]]));
      expect(result.extensions[0].factory.name).toBe(expected);
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("provenance", async () => {
  const root = tempRoot();
  try {
    const source = join(root, "global/extensions/entry.ts");
    const bundle = join(root, "bundles/entry.mjs");
    const marker = join(root, "bundle-ran");
    put(bundle, bundleSource("embedded", marker));
    const patched = patch(syntheticLoader(), [entry({ source, bundle })]);
    const loader = await importSource(root, patched);
    expect(existsSync(marker)).toBe(false);
    const jiti = function jiti() {};
    loader.setJitiFactory(jiti);

    const dispatch = join(root, "dispatch.jsonl");
    process.env.PI_AOT_BENCH_DISPATCH_FILE = dispatch;
    for (const origin of [undefined, "project", "cli"]) {
      const result = await loader.loadExtensionsCached(
        [source],
        root,
        undefined,
        undefined,
        origin === undefined ? undefined : new Map([[source, origin]]),
      );
      expect(result.extensions[0].factory).toBe(jiti);
      expect(existsSync(marker)).toBe(false);
    }
    expect(loader.__jitiCalls).toEqual([source, source, source]);
    expect(existsSync(dispatch)).toBe(false);

    const embedded = await loader.loadExtensionsCached(
      [source],
      root,
      undefined,
      undefined,
      new Map([[source, "global"]]),
    );
    expect(existsSync(marker)).toBe(true);
    expect(embedded.extensions[0].factory.name).toBe("embedded");
    expect(JSON.parse(readFileSync(dispatch, "utf8"))).toBe(source);
    for (const origin of ["cli", "project"]) {
      const runtime = await loader.loadExtensionsCached(
        [source], root, undefined, undefined, new Map([[source, origin]]),
      );
      expect(runtime.extensions[0].factory).toBe(jiti);
    }
  } finally {
    delete process.env.PI_AOT_BENCH_DISPATCH_FILE;
    rmSync(root, { recursive: true, force: true });
  }
});

test("e_same_path", async () => {
  const root = tempRoot();
  try {
    const source = join(root, "global/extensions/entry.ts");
    const bundle = join(root, "bundles/entry.mjs");
    put(bundle, bundleSource("embedded"));
    const patched = patch(syntheticLoader(), [entry({ source, bundle })]);
    const loader = await importSource(root, patched);
    const jiti = function jiti() {};
    loader.setJitiFactory(jiti);
    const result = await loader.loadExtensionsCached(
      [source],
      root,
      undefined,
      undefined,
      new Map([[source, "cli"]]),
    );
    expect(loader.__jitiCalls).toEqual([source]);
    expect(result.extensions[0].factory).toBe(jiti);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("no_extensions_e_same_path", async () => {
  const root = tempRoot();
  try {
    const source = join(root, "global/extensions/entry.ts");
    const bundle = join(root, "bundles/entry.mjs");
    put(bundle, bundleSource("embedded"));
    const patched = patch(syntheticLoader(), [entry({ source, bundle })]);
    const loader = await importSource(root, patched);
    const jiti = function jiti() {};
    loader.setJitiFactory(jiti);
    // Under --no-extensions the resource loader forwards only the explicit -e path with CLI provenance.
    const result = await loader.loadExtensionsCached(
      [source],
      root,
      undefined,
      undefined,
      new Map([[source, "cli"]]),
    );
    expect(result.extensions[0].factory).toBe(jiti);
    expect(loader.__jitiCalls).toEqual([source]);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("default_identity_order", async () => {
  const root = tempRoot();
  try {
    const first = join(root, "project/.pi/extensions/first.ts");
    const globalSource = join(root, "global/extensions/global.ts");
    const last = join(root, "project/.pi/extensions/last.ts");
    const bundle = join(root, "bundles/global.mjs");
    put(bundle, bundleSource("embedded"));
    const patched = patch(syntheticLoader(), [entry({ source: globalSource, bundle })]);
    const loader = await importSource(root, patched);
    const jiti = function jiti() {};
    loader.setJitiFactory(jiti);
    const origins = new Map([[globalSource, "global"]]);
    const paths = [first, globalSource, last];
    const result = await loader.loadExtensionsCached(paths, root, undefined, undefined, origins);
    expect(result.extensions.map((item: any) => item.path)).toEqual(paths);
    expect(result.extensions.map((item: any) => item.factory)).toEqual([jiti, result.extensions[1].factory, jiti]);
    expect(loader.__jitiCalls).toEqual([first, last]);
    const factory = result.extensions[1].factory;
    const again = await loader.loadExtensionsCached(paths, root, undefined, undefined, origins);
    expect(again.extensions[1].factory).toBe(factory);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("escaped_imports", async () => {
  const root = tempRoot();
  try {
    const source = `/tmp/pi-aot/weird"source\\\u2028name.ts`;
    const bundle = join(root, 'bundles/weird"bundle\\name.mjs');
    put(bundle, bundleSource("embedded"));
    const patched = patch(syntheticLoader(), [entry({ source, bundle })]);
    expect(patched).toContain('\\"source\\\\\\u2028name.ts');
    expect(patched).toContain('weird\\"bundle\\\\name.mjs');
    const loader = await importSource(root, patched);
    const result = await loader.loadExtensionsCached(
      [source],
      root,
      undefined,
      undefined,
      new Map([[source, "global"]]),
    );
    expect(result.extensions[0].factory.name).toBe("embedded");
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("exclude_ambiguous", async () => {
  const root = tempRoot();
  try {
    const duplicate = join(root, "ambig/duplicate.ts");
    const local = join(root, "ambig/local.ts");
    const missing = join(root, "ambig/missing.ts");
    const bundle = join(root, "bundles/entry.mjs");
    const entries = [
      entry({ id: "a", source: duplicate, bundle }),
      entry({ id: "b", source: duplicate, origin: "project", bundle }),
      entry({ id: "c", source: local, origin: "project", bundle }),
      entry({ id: "d", source: missing, bundle: null }),
    ];
    const patched = patch(syntheticLoader(), entries);
    expect(patched).not.toContain(duplicate);
    expect(patched).not.toContain(local);
    expect(patched).not.toContain(missing);
    expect(patched).toContain('new Map([\n]);');
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
