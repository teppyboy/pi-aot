import { createHash } from "node:crypto";
import {
  existsSync,
  mkdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  statSync,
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
import { pathToFileURL } from "node:url";
import type { Entry, Request } from "./model";

const ALIASES: Record<string, string> = {
  "@earendil-works/pi-coding-agent": "dist/index.js",
  "@mariozechner/pi-coding-agent": "dist/index.js",
  "@earendil-works/pi-ai": "dist/core/extensions/pi-ai-extension-view.js",
  "@earendil-works/pi-ai/compat": "dist/core/extensions/pi-ai-extension-view.js",
  "@mariozechner/pi-ai": "dist/core/extensions/pi-ai-extension-view.js",
  "@mariozechner/pi-ai/compat": "dist/core/extensions/pi-ai-extension-view.js",
};

interface ResolveArgs {
  path: string;
  resolveDir?: string;
  importer?: string;
}

interface LoadArgs {
  path: string;
}

type ResolveResult = { path: string; external?: boolean } | undefined | void;

interface BuildPlugin {
  name: string;
  setup(build: {
    onResolve(
      options: { filter: RegExp },
      callback: (args: ResolveArgs) => ResolveResult,
    ): void;
    onLoad(
      options: { filter: RegExp },
      callback: (
        args: LoadArgs,
      ) => { contents: string; loader: "js" | "ts" | "jsx" | "tsx" } | undefined | void,
    ): void;
  }): void;
}

interface BuildOutput {
  kind: string;
  path: string;
}

interface BuildResult {
  success: boolean;
  logs: unknown[];
  outputs: BuildOutput[];
}

interface BuildOptions {
  entrypoints: string[];
  target: "bun";
  packages: "external";
  splitting: boolean;
  minify: { restructure: boolean };
  outdir: string;
  plugins: BuildPlugin[];
}

declare const Bun: {
  build(options: BuildOptions): Promise<BuildResult>;
  resolveSync(specifier: string, parent: string): string;
};

interface FileRecord {
  path: string;
  sha256: string;
}

interface Manifest {
  schema: 1;
  entryId: string;
  key: string;
  source: string;
  bundle: FileRecord;
  chunks: FileRecord[];
  dependencies: FileRecord[];
}

function attributedError(entryId: string, reason: string): Error {
  return new Error(`bundle ${entryId}: ${reason}`);
}

function reasonOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isInside(root: string, candidate: string): boolean {
  const rel = relative(root, candidate);
  return rel === "" || (!rel.startsWith("..") && !isAbsolute(rel));
}

function sha256File(path: string): string {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

function isFileRecord(value: unknown): value is FileRecord {
  return (
    isObject(value) &&
    typeof value.path === "string" &&
    typeof value.sha256 === "string" &&
    value.sha256.length === 64
  );
}

function entryKey(req: Request, e: Entry): string {
  const provided = req.bundleKeys[e.id];
  if (typeof provided === "string" && provided.length > 0) return provided;
  return createHash("sha256")
    .update(e.id)
    .update("\0")
    .update(e.source)
    .update("\0")
    .update(readFileSync(e.source))
    .digest("hex");
}

function loadHit(
  cacheDir: string,
  e: Entry,
  key: string,
): Manifest | null {
  const manifestPath = join(cacheDir, ".manifest.json");
  if (!existsSync(manifestPath)) return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(readFileSync(manifestPath, "utf8"));
  } catch {
    return null;
  }
  if (!isObject(parsed)) return null;
  if (
    parsed.schema !== 1 ||
    parsed.entryId !== e.id ||
    parsed.key !== key ||
    parsed.source !== e.source ||
    !isFileRecord(parsed.bundle) ||
    !Array.isArray(parsed.chunks) ||
    !Array.isArray(parsed.dependencies)
  ) {
    return null;
  }
  if (!isAbsolute(parsed.bundle.path) || !isInside(cacheDir, parsed.bundle.path)) {
    return null;
  }
  const chunks: FileRecord[] = [];
  for (const chunk of parsed.chunks) {
    if (
      !isFileRecord(chunk) ||
      !isAbsolute(chunk.path) ||
      !isInside(cacheDir, chunk.path)
    ) {
      return null;
    }
    chunks.push(chunk);
  }
  const dependencies: FileRecord[] = [];
  for (const dependency of parsed.dependencies) {
    if (!isFileRecord(dependency) || !isAbsolute(dependency.path)) return null;
    dependencies.push(dependency);
  }
  for (const record of [parsed.bundle, ...chunks, ...dependencies]) {
    if (!existsSync(record.path)) return null;
    try {
      if (sha256File(record.path) !== record.sha256) return null;
    } catch {
      return null;
    }
  }
  return {
    schema: 1,
    entryId: e.id,
    key,
    source: e.source,
    bundle: parsed.bundle,
    chunks,
    dependencies,
  };
}

function loaderFor(path: string): "js" | "ts" | "jsx" | "tsx" {
  const ext = extname(path).toLowerCase();
  if (ext === ".tsx") return "tsx";
  if (ext === ".jsx") return "jsx";
  if (ext === ".ts" || ext === ".mts" || ext === ".cts") return "ts";
  return "js";
}

export async function bundle(req: Request, e: Entry): Promise<Entry> {
  let staging: string | null = null;
  try {
    if (!isAbsolute(e.source)) {
      throw attributedError(e.id, "entry source must be absolute");
    }
    let sourceStats: ReturnType<typeof statSync>;
    try {
      sourceStats = statSync(e.source);
    } catch {
      throw attributedError(e.id, `missing source ${e.source}`);
    }
    if (!sourceStats.isFile()) {
      throw attributedError(e.id, `source is not a file ${e.source}`);
    }
    if (!isAbsolute(req.stageDir) || !existsSync(req.stageDir)) {
      throw attributedError(e.id, "staged package root is missing");
    }
    let stageRoot: string;
    try {
      stageRoot = realpathSync(req.stageDir);
    } catch {
      throw attributedError(e.id, "staged package root is unreadable");
    }
    if (!statSync(stageRoot).isDirectory()) {
      throw attributedError(e.id, "staged package root is not a directory");
    }
    if (!isAbsolute(req.bundleDir)) {
      throw attributedError(e.id, "bundle directory must be absolute");
    }
    const bundleRoot = resolve(req.bundleDir);
    mkdirSync(bundleRoot, { recursive: true });

    // SDK imports are absolute and must never refer to a prior scratch tree.
    const key = JSON.stringify([entryKey(req, e), stageRoot]);
    const cacheName = createHash("sha256")
      .update(`${e.id}\0${key}`)
      .digest("hex");
    const cacheDir = join(bundleRoot, cacheName);

    if (!req.force) {
      const hit = loadHit(cacheDir, e, key);
      if (hit) {
        return {
          ...e,
          bundle: hit.bundle.path,
          chunks: hit.chunks.map((chunk) => chunk.path),
          dependencies: hit.dependencies.map((dependency) => dependency.path),
        };
      }
    }

    const stagedTarget = (relativePath: string): string => {
      const candidate = join(stageRoot, relativePath);
      let target: string;
      try {
        target = realpathSync(candidate);
      } catch {
        throw attributedError(e.id, `missing staged module ${relativePath}`);
      }
      if (!isInside(stageRoot, target) || !statSync(target).isFile()) {
        throw attributedError(e.id, `unsafe staged module ${relativePath}`);
      }
      return target;
    };

    staging = `${cacheDir}.tmp-${process.pid}-${Date.now()}-${Math.random()
      .toString(36)
      .slice(2)}`;
    rmSync(staging, { recursive: true, force: true });
    mkdirSync(staging, { recursive: true });

    const dependencies = new Set<string>();
    const result = await Bun.build({
      entrypoints: [e.source],
      target: "bun",
      packages: "external",
      splitting: true,
      minify: { restructure: true },
      outdir: staging,
      plugins: [
        {
          name: "pi-aot-bundle",
          setup(build) {
            build.onResolve({ filter: /.*/ }, (args) => {
              const specifier = args.path;
              const alias = ALIASES[specifier];
              if (alias) {
                return { path: stagedTarget(alias), external: true };
              }
              if (
                specifier.startsWith(".") ||
                isAbsolute(specifier) ||
                specifier.startsWith("node:") ||
                specifier.startsWith("bun:")
              ) {
                return undefined;
              }
              let resolved: string;
              try {
                resolved = Bun.resolveSync(
                  specifier,
                  args.resolveDir || dirname(e.source),
                );
              } catch {
                throw attributedError(
                  e.id,
                  `cannot resolve ${specifier} from ${args.resolveDir || dirname(e.source)}`,
                );
              }
              if (!isAbsolute(resolved)) return undefined;
              let canonical: string;
              try {
                canonical = realpathSync(resolved);
              } catch {
                throw attributedError(e.id, `unreadable dependency ${specifier}`);
              }
              if (!statSync(canonical).isFile()) {
                throw attributedError(e.id, `dependency is not a file ${specifier}`);
              }
              dependencies.add(canonical);
              return { path: canonical, external: true };
            });
            build.onLoad(
              { filter: /\.[cm]?[jt]sx?$/i },
              (args) => {
                const source = readFileSync(args.path, "utf8");
                const url = JSON.stringify(pathToFileURL(args.path).href);
                return {
                  contents: source.replace(
                    /\bimport\.meta\.url\b/g,
                    () => url,
                  ),
                  loader: loaderFor(args.path),
                };
              },
            );
          },
        },
      ],
    });
    if (!result.success) {
      const messages = result.logs.map((log) => String(log)).join("; ");
      throw attributedError(e.id, `build failed${messages ? `: ${messages}` : ""}`);
    }

    const outputs = result.outputs.map((output) => {
      const absolute = resolve(output.path);
      const rel = relative(staging!, absolute);
      if (!rel || rel.startsWith("..") || isAbsolute(rel)) {
        throw attributedError(e.id, "build output escaped bundle staging");
      }
      return { kind: output.kind, rel, finalPath: join(cacheDir, rel) };
    });
    const entryOutputs = outputs.filter((output) => output.kind === "entry-point");
    if (entryOutputs.length !== 1) {
      throw attributedError(
        e.id,
        `expected one entry output, found ${entryOutputs.length}`,
      );
    }
    const main = entryOutputs[0]!;
    const chunks = outputs
      .filter((output) => output !== main)
      .sort((left, right) => left.rel.localeCompare(right.rel));

    rmSync(cacheDir, { recursive: true, force: true });
    renameSync(staging, cacheDir);
    staging = null;

    const dependenciesRecord: FileRecord[] = [...dependencies]
      .sort()
      .map((path) => ({ path, sha256: sha256File(path) }));
    const manifest: Manifest = {
      schema: 1,
      entryId: e.id,
      key,
      source: e.source,
      bundle: { path: main.finalPath, sha256: sha256File(main.finalPath) },
      chunks: chunks.map((chunk) => ({
        path: chunk.finalPath,
        sha256: sha256File(chunk.finalPath),
      })),
      dependencies: dependenciesRecord,
    };
    const manifestPath = join(cacheDir, ".manifest.json");
    const manifestTemp = `${manifestPath}.tmp`;
    writeFileSync(manifestTemp, `${JSON.stringify(manifest, null, 2)}\n`);
    renameSync(manifestTemp, manifestPath);

    return {
      ...e,
      bundle: manifest.bundle.path,
      chunks: manifest.chunks.map((chunk) => chunk.path),
      dependencies: manifest.dependencies.map((dependency) => dependency.path),
    };
  } catch (error) {
    const message = reasonOf(error);
    if (message.startsWith(`bundle ${e.id}:`)) throw error;
    throw attributedError(e.id, message);
  } finally {
    if (staging) rmSync(staging, { recursive: true, force: true });
  }
}
