import { createHash } from "node:crypto";
import {
  existsSync,
  mkdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import {
  dirname,
  extname,
  isAbsolute,
  join,
  relative,
  resolve,
} from "node:path";
import type { Entry, Request } from "./model";

type Kind = "import-statement" | "dynamic-import" | "require-call";
type Loader = "js" | "ts" | "jsx" | "tsx";

interface ResolveArgs {
  path: string;
  importer: string;
  kind: string;
  pluginData?: unknown;
}

interface PluginBuild {
  resolve(
    specifier: string,
    options: { kind: string; importer: string; resolveDir: string; pluginData: unknown },
  ): Promise<{ errors: unknown[]; path: string; external: boolean }>;
  onResolve(
    options: { filter: RegExp },
    callback: (args: ResolveArgs) => unknown,
  ): void;
  onLoad(
    options: { filter: RegExp; namespace?: string },
    callback: (args: { path: string }) => unknown,
  ): void;
}

interface BuildResult {
  success: boolean;
  logs: unknown[];
  metafile?: { outputs: Record<string, { imports: { path: string }[] }> };
}

declare const Bun: {
  build(options: Record<string, unknown>): Promise<BuildResult>;
  resolveSync(specifier: string, parent: string): string;
  Transpiler: new (options: Record<string, unknown>) => {
    transformSync(source: string): string;
    scan(source: string): { exports: string[]; imports: { path: string; kind: string }[] };
    scanImports(source: string): { path: string }[];
  };
};

/** The modules Pi serves to extensions, read from the installed Pi so a new release cannot drift. */
export function hostModules(packageRoot: string): Set<string> {
  const path = join(packageRoot, "dist/core/extensions/virtual-modules.js");
  const table = /VIRTUAL_MODULES\s*=\s*\{([^}]*)\}/.exec(readFileSync(path, "utf8"))?.[1] ?? "";
  const names = [...table.matchAll(/^\s*(?:"([^"]+)"|([\w$]+))\s*:/gm)].map(match => match[1] ?? match[2]!);
  if (!names.includes("@earendil-works/pi-coding-agent")) {
    throw new Error(`unsupported Pi layout: no extension modules in ${path}`);
  }
  return new Set(names);
}

interface FileRecord {
  path: string;
  sha256: string;
}

export interface Bundled {
  bundle: string;
  chunks: string[];
  dependencies: string[];
}

interface Manifest {
  schema: 2;
  key: string;
  entries: Bundled[];
  files: FileRecord[];
}

function isInside(root: string, candidate: string): boolean {
  const rel = relative(root, candidate);
  return rel === "" || (!rel.startsWith("..") && !isAbsolute(rel));
}

function sha256File(path: string): string {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

function cacheFor(req: Request, entries: Entry[], hosts: Set<string>) {
  const inputs = entries.map(entry => [entry.id, entry.source, req.bundleKeys[entry.id] || sha256File(entry.source)]);
  const key = JSON.stringify([inputs, [...hosts]]);
  return { key, cacheDir: join(resolve(req.bundleDir), createHash("sha256").update(key).digest("hex")) };
}

/** Bundles built earlier from exactly these inputs, if every file is still intact. */
export function cached(req: Request, entries: Entry[], hosts: Set<string>): Bundled[] | null {
  if (req.force) return null;
  try {
    const { key, cacheDir } = cacheFor(req, entries, hosts);
    const manifest: Manifest = JSON.parse(readFileSync(join(cacheDir, ".manifest.json"), "utf8"));
    if (manifest.schema !== 2 || manifest.key !== key) return null;
    const known = new Set(manifest.files.map(file => file.path));
    for (const { bundle, chunks, dependencies } of manifest.entries) {
      if (![bundle, ...chunks].every(path => isInside(cacheDir, path))) return null;
      if (![bundle, ...chunks, ...dependencies].every(path => known.has(path))) return null;
    }
    return manifest.files.every(file => sha256File(file.path) === file.sha256) ? manifest.entries : null;
  } catch {
    return null;
  }
}

function loaderFor(path: string): Loader {
  const ext = extname(path).toLowerCase();
  if (ext === ".tsx") return "tsx";
  if (ext === ".jsx") return "jsx";
  if (ext === ".ts" || ext === ".mts" || ext === ".cts") return "ts";
  return "js";
}

const SCRIPT = /\.[cm]?[jt]sx?$/i;
// Files Pi's loader transforms carry this suffix. It makes Bun apply jiti's default-import interop
// and, as under Pi, gives each extension its own copy; files Node loads itself are shared.
const MARK = /#jiti\d+(?:\.mjs)?$/;
const unmark = (path: string) => path.replace(MARK, "");
const ENTRY = "pi-aot-extension-";

function isNodeBuiltin(specifier: string): boolean {
  if (specifier.startsWith("node:")) return true;
  if (/^[./]/.test(specifier) || isAbsolute(specifier)) return false;
  try {
    // Bun also claims npm names such as ws and undici, but returns those unprefixed.
    return Bun.resolveSync(specifier, "/").startsWith("node:");
  } catch {
    return false;
  }
}

/**
 * Bundle extensions with their npm dependencies. Every file keeps its real location, and whatever
 * the build cannot bind (computed or missing modules, native addons) is loaded from there at run time.
 * Without `outdir` nothing is written.
 */
export async function buildGraph(
  sources: string[],
  hosts: Set<string>,
  outdir?: string,
): Promise<{ dependencies: string[]; result: BuildResult; failure?: string }> {
  const roots = sources.map(source => realpathSync(source));
  const files = new Set<string>();
  const staticImports = new Map<string, Set<string>>();
  const missing = new Map<string, string>();
  const transformed = new Map<string, boolean>();

  const isTransformed = (path: string): boolean => {
    let known = transformed.get(path);
    if (known === undefined) {
      const loader = loaderFor(path);
      known = loader === "ts" || loader === "tsx";
      if (!known && !/\.cjs$/i.test(path)) {
        // Node cannot load a file that imports a host module, so Pi's loader transforms it.
        const text = readFileSync(path, "utf8");
        known = [...hosts].some(name => text.includes(name)) &&
          new Bun.Transpiler({ loader }).scanImports(text).some(item => hosts.has(item.path));
      }
      transformed.set(path, known);
    }
    return known;
  };

  const manifests = new Map<string, string | undefined>();
  const manifestOf = (dir: string): string | undefined => {
    if (!manifests.has(dir)) {
      const path = join(dir, "package.json");
      manifests.set(dir, existsSync(path) ? path : dirname(dir) === dir ? undefined : manifestOf(dirname(dir)));
    }
    return manifests.get(dir);
  };
  const isModulePackage = (path: string): boolean => {
    const manifest = manifestOf(dirname(path));
    try {
      return !!manifest && JSON.parse(readFileSync(manifest, "utf8")).type === "module";
    } catch {
      return false;
    }
  };
  const isCommonJS = (path: string) => {
    if (/\.m?tsx?$/i.test(path) || path.endsWith(".mjs") || isTransformed(path)) return false;
    if (!/\.cts$|\.cjs$/i.test(path) && isModulePackage(path)) return false;
    const source = readFileSync(path, "utf8");
    if (!/\b(?:import|export)\b/.test(source)) return true;
    const { exports, imports } = new Bun.Transpiler({ loader: loaderFor(path) }).scan(source);
    return !exports.length && !imports.some(item => item.kind === "import-statement") && !/\bimport\.meta\b/.test(source);
  };
  let unsafe: string | undefined;
  const disk = new Map<string, boolean>();
  const fromDisk = (path: string): boolean => {
    let known = disk.get(path);
    if (known === undefined) disk.set(path, known = isCommonJS(path) && needsDisk(readFileSync(path, "utf8")));
    return known;
  };
  for (const root of roots) {
    if (fromDisk(root)) return { dependencies: [], result: { success: true, logs: [] }, failure: `needs sloppy mode: ${root}` };
  }

  const result = await Bun.build({
    entrypoints: roots.map((_, index) => `${ENTRY}${index}`),
    // Node's package conditions, as under official Pi.
    target: "node",
    splitting: true,
    minify: { restructure: true, keepNames: true },
    metafile: true,
    throw: false,
    ...(outdir ? { outdir } : {}),
    plugins: [{
      name: "pi-aot-bundle",
      setup(build: PluginBuild) {
        const find = async (specifier: string, kind: string, importer: string) => {
          const found = await build
            .resolve(specifier, { kind, importer, resolveDir: dirname(importer), pluginData: build })
            .catch(() => undefined);
          if (!found || found.errors.length || !isAbsolute(found.path)) return undefined;
          // Node and jiti try .js before .ts; Bun does the opposite.
          const script = /\.[cm]?tsx?$/i.test(found.path) && /^\.\.?\//.test(specifier) &&
            `${resolve(dirname(importer), specifier)}.js`;
          return realpathSync(script && existsSync(script) ? script : found.path);
        };
        /** Whether the build can bind this import; otherwise it is loaded from disk at run time. */
        const bindable = async (specifier: string, kind: Kind, importer: string) => {
          if (hosts.has(specifier) || isNodeBuiltin(specifier) || specifier.startsWith("bun:")) return true;
          const path = await find(specifier, kind, importer);
          return !!path && (SCRIPT.test(path) || path.endsWith(".json"));
        };

        build.onResolve({ filter: /.*/ }, async args => {
          if (args.pluginData === build) return undefined;
          const { path: specifier, kind } = args;
          if (kind === "entry-point-build") {
            const index = Number(specifier.slice(ENTRY.length));
            const root = roots[index]!;
            // Node loads this one itself; the .mjs suffix selects Node's default-import interop.
            const native = !isTransformed(root) &&
              new Bun.Transpiler({ loader: loaderFor(root) }).scan(readFileSync(root, "utf8")).exports.length > 0;
            return { path: `${root}#jiti${index}${native ? ".mjs" : ""}`, namespace: "jiti" };
          }
          if (hosts.has(specifier)) return { path: specifier, namespace: "pi-host" };
          if (specifier.startsWith("bun:")) return { path: specifier, external: true };
          if (isNodeBuiltin(specifier)) {
            return { path: specifier.startsWith("node:") ? specifier : `node:${specifier}`, external: true };
          }
          const importer = unmark(args.importer);
          const path = await find(specifier, kind, importer);
          if (!path || !(SCRIPT.test(path) || path.endsWith(".json"))) {
            // Behind import() or require() this is the extension's own runtime error to handle.
            if (!path && kind === "import-statement") missing.set(importer, specifier);
            return { path: JSON.stringify([importer, specifier, isTransformed(importer)]), namespace: "pi-disk" };
          }
          if (kind === "import-statement") {
            const targets = staticImports.get(importer) ?? new Set();
            staticImports.set(importer, targets.add(path));
          }
          if (path.endsWith(".json")) {
            files.add(path);
            return { path };
          }
          if (fromDisk(path)) {
            return { path: JSON.stringify([importer, plain(path), false]), namespace: "pi-disk" };
          }
          if (!isTransformed(path)) return { path };
          // A shared npm file can import a transformed one; that copy belongs to no single extension.
          const owner = /#jiti\d+/.exec(args.importer)?.[0] ?? "#jiti0";
          return { path: path + owner, namespace: "jiti" };
        });
        build.onLoad({ filter: /.*/, namespace: "pi-host" }, ({ path }) => ({
          loader: "js",
          contents: `module.exports = __piAotScope.host(${JSON.stringify(path)});`,
        }));
        build.onLoad({ filter: /.*/, namespace: "pi-disk" }, ({ path }) => {
          const [importer, specifier, transformed] = JSON.parse(path) as [string, string, boolean];
          return {
            loader: "js",
            contents: `module.exports = __piAotScope(${JSON.stringify(plain(importer))}, ${transformed}).require(${JSON.stringify(specifier)});`,
          };
        });
        const load = async (args: { path: string }) => {
          const path = unmark(args.path);
          files.add(path);
          const loader = loaderFor(path);
          return {
            // The TypeScript loader tolerates imports and re-exports of types.
            loader: loader === "ts" || loader === "tsx" ? "ts" : "js",
            contents: (isCommonJS(path) ? `if (__piAotScope.loaded(${JSON.stringify(plain(path))}, module)) return;` : "") +
              await rewrite(path, loader, isTransformed(path), (name, kind) => bindable(name, kind, path))
                .catch(error => {
                  if (/^unsafe /.test(error?.message)) unsafe ??= error.message;
                  throw error;
                }),
          };
        };
        build.onLoad({ filter: /.*/, namespace: "jiti" }, load);
        build.onLoad({ filter: SCRIPT }, load);
      },
    }],
  });

  const reachable = new Set(roots);
  let failure: string | undefined;
  for (const file of reachable) {
    const specifier = missing.get(file);
    if (specifier !== undefined) failure ??= `cannot resolve ${specifier} from ${dirname(file)}`;
    for (const next of staticImports.get(file) ?? []) reachable.add(next);
  }
  failure ??= unsafe;
  if (!result.success) failure ??= `build failed: ${result.logs.map(log => String(log)).join("; ")}`;
  // A package.json decides which file an import means.
  for (const file of [...files]) {
    const manifest = file.includes("node_modules") && manifestOf(dirname(file));
    if (manifest) files.add(manifest);
  }
  return {
    dependencies: [...files].filter(path => !roots.includes(path)).sort(),
    result,
    ...(failure ? { failure } : {}),
  };
}

/** Rename every import() call. Bun's define cannot name it, so spell each call as a property it can. */
function respell(source: string, name: string): string {
  const spelled = `import.meta.${name}(`;
  const transpiler = new Bun.Transpiler({ target: "node", loader: "js", define: { [`import.meta.${name}`]: name } });
  const methods = new Set<number>();
  for (;;) {
    const starts = new Map<number, number>();
    let shift = 0;
    const text = source.replace(/(?<![\w$.#])import\(/g, (match, offset: number) => {
      if (methods.has(offset)) return match;
      starts.set(offset + shift + "import".length, offset);
      shift += spelled.length - match.length;
      return spelled;
    });
    if (!starts.size) return source;
    try {
      return transpiler.transformSync(text).replaceAll(spelled, "import(");
    } catch (error: any) {
      // A method called "import" cannot be spelled that way. The parser says where, in UTF-8 bytes.
      const bytes = Buffer.from(text);
      const before = methods.size;
      for (const { position } of error.errors ?? [error]) {
        const found = position && starts.get(bytes.subarray(0, position.offset).toString().length);
        if (typeof found === "number") methods.add(found);
      }
      if (methods.size === before) throw error;
    }
  }
}

/** Whether a CommonJS file relies on what bundling changes: sloppy mode, or its own name in a stack trace. */
function needsDisk(source: string): boolean {
  if (/^\s*(?:(?:\/\*[^]*?\*\/|\/\/.*)\s*)*["']use strict["']/.test(source)) return false;
  const parse = (text: string, define = {}) =>
    new Bun.Transpiler({ target: "node", loader: "js", define }).transformSync(text);
  let code: string;
  try {
    code = parse(source);
  } catch {
    return false; // The build reports this itself.
  }
  if (/\barguments\.callee\b|\bfunction\s*\(\)\s*\{\s*return this\b|\brequire\("bindings"\)/.test(code)) return true;
  try {
    parse(`"use strict";${source.replace(/^#!.*/, "")}`);
  } catch {
    return true;
  }
  // Assignments to undeclared names create globals. Only a free name takes a define.
  const assigned = (prefix: string) => new RegExp(
    `(?:\\+\\+|--|\\bfor \\()${prefix}([\\w$]+)|(?<![.\\w$])${prefix}([\\w$]+)(?:\\+\\+|--| (?:[-+*/%&|^]|\\*\\*|<<|>>>?|&&|\\|\\||\\?\\?)?= )`, "g");
  const define: Record<string, string> = {};
  for (const [, a, b] of code.matchAll(assigned(""))) {
    const name = (a ?? b)!;
    if (/^[A-Za-z_$]/.test(name) && !(name in globalThis) &&
      !/^(?:exports|module|require|arguments|var|let|const|this|undefined)$/.test(name)) define[name] = `__piAotFree_${name}`;
  }
  if (!Object.keys(define).length) return false;
  const free = parse(code, define);
  return [...free.matchAll(assigned("__piAotFree_"))]
    .some(([, a, b]) => !free.includes(`typeof __piAotFree_${a ?? b}`));
}

/** Windows' extended prefix breaks forward slashes and "..", and official Pi never passes it to extensions. */
const plain = (path: string) => path.replace(/^\\\\\?\\(?=[a-z]:\\)/i, "");

/** Point a file's location, computed imports and unbound requires at its real path. */
async function rewrite(
  path: string,
  loader: Loader,
  transformed: boolean,
  bindable: (specifier: string, kind: Kind) => Promise<boolean>,
): Promise<string> {
  const source = readFileSync(path, "utf8");
  let marker = "__piAotToken";
  while (source.includes(marker)) marker += "_";
  const names = { meta: `${marker}Meta$`, require: `${marker}Require$`, env: `${marker}Env$`, import: `${marker}Import$` };
  const file = JSON.stringify(plain(path));
  const scope = `__piAotScope(${file}, ${transformed})`;
  const options = { target: "node", trimUnusedImports: loader === "ts" || loader === "tsx" };
  const first = new Bun.Transpiler({
    ...options,
    loader,
    define: {
      "import.meta": names.meta,
      require: names.require,
      "process.env.NODE_ENV": names.env,
      __dirname: JSON.stringify(dirname(plain(path))),
      __filename: file,
    },
  }).transformSync(source);
  let code = respell(first, names.import);
  const computed = new RegExp(`${marker}(?:Import|Require)\\$\\(\\s*["\x60]\\.\\.?/`);
  const literal = new RegExp(`${marker}(?:Import|Require)\\$\\("(?:[^"\\\\\\n]|\\\\.)*"[,)]`, "g");
  if (transformed && computed.test(code.replace(literal, ""))) {
    // The files it finds on disk would import second copies of the embedded ones, with their own state.
    throw new Error(`unsafe dynamic import: computed path in ${path}`);
  }
  const call = new RegExp(`(${marker}(?:Import|Require)\\$)\\((?:("(?:[^"\\\\\\n]|\\\\.)*")(?=[,)]))?`, "g");
  const bound = new Map<string, string>();
  for (const [text, name, literal] of code.matchAll(call)) {
    if (!literal || bound.has(text)) continue;
    const isImport = name === names.import;
    if (await bindable(JSON.parse(literal), isImport ? "dynamic-import" : "require-call")) {
      bound.set(text, `${isImport ? "import" : "require"}(${literal}`);
    }
  }
  code = code.replace(call, text => bound.get(text) ?? text);
  return code
    .replaceAll(names.meta, () => `${scope}.meta`)
    .replaceAll(names.require, () => `${scope}.require`)
    .replaceAll(names.env, () => `${scope}.env.NODE_ENV`)
    .replaceAll(names.import, () => `${scope}.import`);
}

/** Bundle all entries together, so that npm modules they share stay one instance as under Node. */
export async function bundle(
  req: Request,
  entries: Entry[],
  hosts: Set<string>,
): Promise<Bundled[]> {
  const { key, cacheDir } = cacheFor(req, entries, hosts);
  const staging = `${cacheDir}.tmp-${process.pid}-${Date.now()}`;
  mkdirSync(staging, { recursive: true });
  try {
    const { result, failure } = await buildGraph(entries.map(entry => entry.source), hosts, staging);
    if (failure) throw new Error(failure);
    const outputs = result.metafile!.outputs;
    const bundled = entries.map(({ dependencies }, index) => {
      const reached = new Set([`./${ENTRY}${index}.js`]);
      for (const file of reached) {
        for (const next of outputs[file]!.imports) if (outputs[next.path]) reached.add(next.path);
      }
      const [bundle, ...chunks] = [...reached].map(file => join(cacheDir, file));
      return { bundle: bundle!, chunks: chunks.sort(), dependencies };
    });
    rmSync(cacheDir, { recursive: true, force: true });
    renameSync(staging, cacheDir);
    const files = new Set(bundled.flatMap(entry => [entry.bundle, ...entry.chunks, ...entry.dependencies]));
    const manifest: Manifest = {
      schema: 2,
      key,
      entries: bundled,
      files: [...files].map(path => ({ path, sha256: sha256File(path) })),
    };
    const manifestPath = join(cacheDir, ".manifest.json");
    writeFileSync(`${manifestPath}.tmp`, JSON.stringify(manifest));
    renameSync(`${manifestPath}.tmp`, manifestPath);
    return bundled;
  } finally {
    rmSync(staging, { recursive: true, force: true });
  }
}
