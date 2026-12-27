import { Buffer } from "node:buffer";
import {
  existsSync,
  lstatSync,
  readFileSync,
  readdirSync,
  realpathSync,
  rmSync,
  statSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import {
  dirname,
  isAbsolute,
  join,
  relative,
  resolve,
} from "node:path";
import { buildGraph, bundle, cached, hostModules } from "./bundle";
import { discover } from "./discover";
import {
  decode,
  parse,
  parseReply,
  type Entry,
  type Failure,
  type Reply,
  type Request,
} from "./model";
import { patch } from "./patch";
import { stage, validatePiPackage } from "./stage";

const RESOURCE_LOADER_MARKER = "pi-aot resource origins v1";

interface GraphResult {
  dependencies: string[];
  failure?: string;
}

function reasonOf(error: unknown): string {
  const message = error instanceof Error ? error.message : String(error);
  return message || "unknown error";
}

function compareStrings(left: string, right: string): number {
  if (left < right) return -1;
  if (left > right) return 1;
  return 0;
}

/** The file jiti loads for an entry. Pi may dispatch a package directory; accept only an unambiguous index. */
function entryFile(source: string): { file: string; dependencies: string[]; failure?: string } {
  const entry = { file: source, dependencies: [] };
  try {
    const stats = statSync(source);
    if (stats.isFile()) return entry;
    if (!stats.isDirectory()) return { ...entry, failure: `entry source is not a file ${source}` };
    const dir = realpathSync(source);
    const manifest = join(dir, "package.json");
    const pkg = JSON.parse(readFileSync(manifest, "utf8"));
    const indexes = readdirSync(dir).filter((name: string) => /^index(?:\.|$)/i.test(name));
    const index = join(dir, "index.ts");
    const parent = dirname(dir);
    const sibling = readdirSync(parent).some((name: string) =>
      join(parent, name).toLowerCase().startsWith(dir.toLowerCase() + "."),
    );
    if (
      !pkg || typeof pkg !== "object" || Array.isArray(pkg) ||
      "main" in pkg || "exports" in pkg || "module" in pkg || sibling ||
      indexes.length !== 1 || indexes[0] !== "index.ts" || !lstatSync(index).isFile()
    ) {
      return { ...entry, failure: `ambiguous directory entry ${source}` };
    }
    return { file: index, dependencies: [manifest, index] };
  } catch {
    return { ...entry, failure: `missing entry source ${source}` };
  }
}

async function inspectEntryGraph(source: string, hosts: Set<string>): Promise<GraphResult> {
  const { file, dependencies, failure } = entryFile(source);
  if (failure) return { dependencies, failure };
  try {
    // A failed graph still reports the files it reached, so that repairing one retries the entry.
    const graph = await buildGraph([file], hosts);
    return {
      dependencies: [...new Set([...graph.dependencies, ...dependencies])].sort(compareStrings),
      ...(graph.failure ? { failure: graph.failure } : {}),
    };
  } catch (error) {
    return { dependencies, failure: reasonOf(error) };
  }
}

function findPackageRoot(path: string): string | undefined {
  let directory = dirname(path);
  for (;;) {
    const manifest = join(directory, "package.json");
    if (existsSync(manifest)) {
      try {
        if (statSync(manifest).isFile()) return directory;
      } catch {
        return undefined;
      }
    }
    const parent = dirname(directory);
    if (parent === directory) return undefined;
    directory = parent;
  }
}

function collectWatchPaths(req: Request, entries: Entry[]): string[] {
  const paths = new Set<string>();
  const add = (path: string) => paths.add(resolve(path));
  for (const entry of entries) {
    add(entry.source);
    if (safeLstat(entry.source)?.isDirectory()) add(dirname(realpathSync(entry.source)));
    for (const dependency of entry.dependencies) add(dependency);
    for (const asset of entry.assets) add(asset);
    const packageRoot = findPackageRoot(entry.source);
    if (packageRoot) {
      add(join(packageRoot, "package.json"));
      add(packageRoot);
      let directory = dirname(entry.source);
      for (;;) {
        add(directory);
        if (resolve(directory) === resolve(packageRoot)) break;
        const parent = dirname(directory);
        if (parent === directory) break;
        directory = parent;
      }
    }
  }
  add(join(req.agentDir, "settings.json"));
  add(join(req.agentDir, "extensions"));
  for (const directory of [
    join(req.agentDir, "npm", "node_modules"),
    join(req.agentDir, "git"),
  ]) {
    if (existsSync(directory)) add(directory);
  }
  return [...paths].sort(compareStrings);
}

function safeLstat(path: string) {
  try {
    return lstatSync(path);
  } catch (error) {
    if (
      typeof error === "object" &&
      error !== null &&
      "code" in error &&
      (error as { code?: unknown }).code === "ENOENT"
    ) {
      return undefined;
    }
    throw error;
  }
}

function isRecognizedStagedTree(stagePath: string): boolean {
  const allowed = new Set(["dist", "package.json", "src", "out", "node_modules", ".pi-aot-stage"]);
  const marker = join(stagePath, ".pi-aot-stage");
  if (!safeLstat(marker)?.isFile() || readFileSync(marker, "utf8") !== "pi-aot-v1") return false;
  let names: string[];
  try {
    names = readdirSync(stagePath);
  } catch {
    return false;
  }
  if (names.some((name) => !allowed.has(name))) return false;
  try {
    validatePiPackage(stagePath);
    if (!statSync(join(stagePath, "dist", "bun", "cli.js")).isFile()) return false;
    if (!statSync(join(stagePath, "out", "package.json")).isFile()) return false;
  } catch {
    return false;
  }
  return true;
}

async function prepareStableStage(req: Request): Promise<void> {
  const stagePath = resolve(req.stageDir);
  const stats = safeLstat(stagePath);
  if (!stats) throw new Error("stageDir does not exist");
  if (stats.isSymbolicLink()) throw new Error("refusing symlinked stageDir");
  if (!stats.isDirectory()) throw new Error("stageDir is not a directory");
  const names = readdirSync(stagePath);
  if (names.length > 0) {
    if (!isRecognizedStagedTree(stagePath)) throw new Error("stageDir must be empty");
    for (const name of names) {
      const child = join(stagePath, name);
      if (lstatSync(child).isSymbolicLink()) unlinkSync(child);
      else rmSync(child, { recursive: true, force: true });
    }
  }
  await stage(req);
  writeFileSync(join(stagePath, ".pi-aot-stage"), "pi-aot-v1", { flag: "wx", mode: 0o600 });
}

function patchResourceLoader(source: string): string {
  if (source.includes(RESOURCE_LOADER_MARKER)) {
    throw new Error(
      `pi-aot resource loader: already patched (${RESOURCE_LOADER_MARKER})`,
    );
  }
  const replaceOnce = (
    haystack: string,
    anchor: string,
    replacement: string,
    label: string,
  ): string => {
    let matches = 0;
    let position = haystack.indexOf(anchor);
    while (position !== -1) {
      matches += 1;
      position = haystack.indexOf(anchor, position + anchor.length);
    }
    if (matches !== 1) {
      throw new Error(
        `pi-aot resource loader: ${label} anchor matched ${matches} times, expected 1`,
      );
    }
    return haystack.replace(anchor, () => replacement);
  };
  const bootstrapAnchor =
    "const extensionsResult = await loadExtensionsCached(extensionPaths, this.cwd, this.eventBus);";
  const bootstrapReplacement =
    "const extensionsResult = await loadExtensionsCached(extensionPaths, this.cwd, this.eventBus, undefined, __piAotOrigins(metadataByPath, cliEnabledExtensions));";
  const finalAnchor =
    "const result = await loadExtensionsCached(paths.filter((path) => !isBuiltinPath(path)), this.cwd, this.eventBus, runtime);";
  const finalReplacement =
    "const result = await loadExtensionsCached(paths.filter((path) => !isBuiltinPath(path)), this.cwd, this.eventBus, runtime, __piAotOrigins(this.resourceMetadataByPath, cliEnabledExtensions));";
  let patched = replaceOnce(source, bootstrapAnchor, bootstrapReplacement, "bootstrap");
  for (const call of [
    "this.loadFinalExtensionSet(extensionPaths, preTrustExtensions)",
    "async loadFinalExtensionSet(extensionPaths, preTrustExtensions)",
    "this.loadExtensionPaths(remainingPaths, preTrustExtensions?.runtime)",
    "async loadExtensionPaths(paths, runtime)",
  ]) {
    patched = replaceOnce(patched, call, call.slice(0, -1) + ", cliEnabledExtensions)", call);
  }
  patched = replaceOnce(patched, finalAnchor, finalReplacement, "final dispatch");
  const helper = `
/* ${RESOURCE_LOADER_MARKER} */
import { isAbsolute as __piAotAbsolute } from "node:path";
function __piAotOrigins(metadataByPath, cliEnabledExtensions) {
    if (!(metadataByPath instanceof Map) || !Array.isArray(cliEnabledExtensions)) return undefined;
    const cli = new Set(cliEnabledExtensions);
    const origins = new Map();
    for (const [path, metadata] of metadataByPath.entries()) {
        if (typeof path !== "string" || !path || cli.has(path)) continue;
        if (!metadata || typeof metadata !== "object" || Array.isArray(metadata)) continue;
        if (metadata.scope !== "user") continue;
        if (typeof metadata.source !== "string") continue;
        const source = metadata.source;
        const loose = metadata.origin === "top-level" && (source === "auto" || source === "local");
        const pkg = metadata.origin === "package" && (source.startsWith("npm:") || source.startsWith("git:") ||
            source.startsWith("./") || source.startsWith("../") || source.startsWith("~/") || __piAotAbsolute(source));
        if (!loose && !pkg) continue;
        origins.set(path, "global");
    }
    return origins;
}
`;
  return `${patched}${helper}`;
}

function stagedFile(stageRoot: string, relPath: string): string {
  const target = resolve(stageRoot, relPath);
  const rel = relative(stageRoot, target);
  if (!rel || rel.startsWith("..") || isAbsolute(rel)) {
    throw new Error(`staged path escaped stageDir: ${relPath}`);
  }
  const stats = safeLstat(target);
  if (!stats) throw new Error(`missing staged file ${relPath}`);
  if (stats.isSymbolicLink() || !stats.isFile()) {
    throw new Error(`staged path is not a regular file ${relPath}`);
  }
  return target;
}

function listFiles(root: string): string[] {
  const files: string[] = [];
  const stats = statSync(root);
  if (!stats.isDirectory()) return files;
  for (const entry of readdirSync(root, { withFileTypes: true })) {
    const path = join(root, entry.name);
    if (entry.isDirectory()) files.push(...listFiles(path));
    else if (entry.isFile()) files.push(resolve(path));
  }
  return files.sort(compareStrings);
}

function verifyBundleOutputs(req: Request, entry: Entry): void {
  const root = resolve(req.bundleDir);
  const check = (path: string | null, label: string) => {
    if (!path || !isAbsolute(path)) throw new Error(`invalid ${label} path`);
    const rel = relative(root, path);
    if (rel.startsWith("..") || isAbsolute(rel)) {
      throw new Error(`${label} escaped bundleDir: ${path}`);
    }
    const stats = safeLstat(path);
    if (!stats || stats.isSymbolicLink() || !stats.isFile()) {
      throw new Error(`missing ${label}: ${path}`);
    }
  };
  check(entry.bundle, "bundle output");
  for (const chunk of entry.chunks) check(chunk, "cached chunk");
}

async function inspectRequest(req: Request): Promise<Reply> {
  const discovered = await discover(req);
  const hosts = discovered.length ? hostModules(req.packageRoot) : new Set<string>();
  const failures: Failure[] = [];
  const entries: Entry[] = [];
  for (const found of discovered) {
    const graph = await inspectEntryGraph(found.source, hosts);
    const entry: Entry = {
      ...found,
      dependencies: graph.dependencies,
      assets: [],
      bundle: null,
      chunks: [],
    };
    entries.push(entry);
    if (graph.failure) {
      failures.push({ entryId: entry.id, phase: "inspect", reason: graph.failure });
    }
  }
  return {
    schema: 1,
    entries,
    watchPaths: collectWatchPaths(req, entries),
    cli: null,
    workers: [],
    assets: [],
    failures,
  };
}

async function prepareRequest(req: Request): Promise<Reply> {
  const failures: Failure[] = [];
  const excluded = new Set(req.excluded);
  const hosts = req.entries.length ? hostModules(req.packageRoot) : new Set<string>();
  const finalEntries: Entry[] = req.entries.map(input => ({
    ...input,
    dependencies: [],
    assets: [],
    bundle: null,
    chunks: [],
  }));

  let eligible = finalEntries.filter(entry => {
    const reason = excluded.has(entry.id) ? "explicitly excluded by request"
      : !entry.enabled ? "disabled entry"
      : entry.origin !== "global" ? `origin ${entry.origin} is not global`
      : undefined;
    if (reason) failures.push({ entryId: entry.id, phase: "exclude", reason });
    return !reason;
  });
  const asFiles = (entries: Entry[]) =>
    entries.map(entry => ({ ...entry, source: entryFile(entry.source).file }));
  let bundled = cached(req, asFiles(eligible), hosts);
  for (const entry of finalEntries) {
    if (bundled && eligible.includes(entry)) continue;
    const graph = await inspectEntryGraph(entry.source, hosts);
    entry.dependencies = graph.dependencies;
    if (graph.failure && eligible.includes(entry)) {
      failures.push({ entryId: entry.id, phase: "inspect", reason: graph.failure });
      eligible = eligible.filter(other => other !== entry);
    }
  }
  for (const id of req.excluded) {
    if (!finalEntries.some((entry) => entry.id === id)) {
      failures.push({
        entryId: id,
        phase: "exclude",
        reason: "explicitly excluded by request",
      });
    }
  }

  try {
    await prepareStableStage(req);
  } catch (error) {
    failures.push({ entryId: null, phase: "stage", reason: reasonOf(error) });
    return {
      schema: 1,
      entries: finalEntries,
      watchPaths: collectWatchPaths(req, finalEntries),
      cli: null,
      workers: [],
      assets: [],
      failures,
    };
  }

  try {
    if (eligible.length) bundled ??= await bundle(req, asFiles(eligible), hosts);
    eligible.forEach((entry, index) => {
      Object.assign(entry, bundled![index]);
      verifyBundleOutputs(req, entry);
    });
  } catch (error) {
    // Each graph built alone, so no single extension can be blamed.
    for (const entry of eligible) Object.assign(entry, { bundle: null, chunks: [] });
    failures.push({ entryId: null, phase: "bundle", reason: reasonOf(error) });
  }

  const stageRoot = resolve(req.stageDir);
  try {
    const loaderPath = stagedFile(stageRoot, join("dist", "core", "extensions", "loader.js"));
    const loaderSource = readFileSync(loaderPath, "utf8");
    writeFileSync(loaderPath, patch(loaderSource, finalEntries));
    const resourceLoaderPath = stagedFile(
      stageRoot,
      join("dist", "core", "resource-loader.js"),
    );
    const resourceLoaderSource = readFileSync(resourceLoaderPath, "utf8");
    writeFileSync(resourceLoaderPath, patchResourceLoader(resourceLoaderSource));
  } catch (error) {
    failures.push({ entryId: null, phase: "patch", reason: reasonOf(error) });
    return {
      schema: 1,
      entries: finalEntries,
      watchPaths: collectWatchPaths(req, finalEntries),
      cli: null,
      workers: [],
      assets: [],
      failures,
    };
  }

  try {
    const cli = stagedFile(stageRoot, join("dist", "bun", "cli.js"));
    const workers = [
      stagedFile(stageRoot, join("src", "utils", "image-resize-worker.ts")),
      stagedFile(stageRoot, join("src", "extensions", "codemode", "worker.ts")),
    ];
    const assets = listFiles(join(stageRoot, "out"));
    return {
      schema: 1,
      entries: finalEntries,
      watchPaths: collectWatchPaths(req, finalEntries),
      cli,
      workers,
      assets,
      failures,
    };
  } catch (error) {
    failures.push({ entryId: null, phase: "stage", reason: reasonOf(error) });
    return {
      schema: 1,
      entries: finalEntries,
      watchPaths: collectWatchPaths(req, finalEntries),
      cli: null,
      workers: [],
      assets: [],
      failures,
    };
  }
}

export async function run(req: Request): Promise<Reply> {
  const request = parse(req);
  const reply = request.op === "inspect" ? await inspectRequest(request) : await prepareRequest(request);
  return parseReply(reply);
}

async function readStdin(): Promise<string> {
  const chunks: Uint8Array[] = [];
  for await (const chunk of process.stdin) {
    chunks.push(typeof chunk === "string" ? Buffer.from(chunk) : (chunk as Uint8Array));
  }
  return Buffer.concat(chunks).toString("utf8");
}

if ((import.meta as { main?: boolean }).main) {
  try {
    const request = decode(await readStdin());
    const reply = await run(request);
    process.stdout.write(`${JSON.stringify(reply)}\n`);
  } catch (error) {
    process.stderr.write(`pi-aot adapter: ${reasonOf(error)}\n`);
    process.exit(1);
  }
}
