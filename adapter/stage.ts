import {
  copyFileSync,
  lstatSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  realpathSync,
  statSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { basename, dirname, join, resolve, sep } from "node:path";
import type { Request } from "./model";
import bootstrap from "./direct.js.txt" with { type: "text" };

const SUPPORTED_VERSION = "1.10.0";

function missing(error: unknown): boolean {
  return (
    typeof error === "object" &&
    error !== null &&
    "code" in error &&
    (error as { code: unknown }).code === "ENOENT"
  );
}

function safeLstat(path: string) {
  try {
    return lstatSync(path);
  } catch (error) {
    if (missing(error)) return undefined;
    throw error;
  }
}

function safeStat(path: string) {
  try {
    return statSync(path);
  } catch (error) {
    if (missing(error)) return undefined;
    throw error;
  }
}

function assertNoSymlink(root: string, path: string): void {
  const rootPath = resolve(root);
  const target = resolve(path);
  if (target !== rootPath && !target.startsWith(`${rootPath}${sep}`)) {
    throw new Error("refusing to write outside stageDir");
  }
  let current = rootPath;
  for (const part of target.slice(rootPath.length).split(sep).filter(Boolean)) {
    current = join(current, part);
    const stat = safeLstat(current);
    if (stat?.isSymbolicLink()) {
      throw new Error(`refusing to write through symlink: ${current}`);
    }
  }
}

function makeDir(root: string, path: string): void {
  assertNoSymlink(root, path);
  mkdirSync(path, { recursive: true });
}

function requireFile(path: string, label: string): void {
  const stat = safeLstat(path);
  if (!stat) throw new Error(`unsupported Pi ${SUPPORTED_VERSION} layout: missing ${label}`);
  if (stat.isSymbolicLink()) throw new Error(`refusing symlink in package layout: ${path}`);
  if (!stat.isFile()) throw new Error(`unsupported Pi ${SUPPORTED_VERSION} layout: ${label} is not a file`);
}

function validateTree(path: string): void {
  const stat = safeLstat(path);
  if (!stat) throw new Error(`unsupported Pi ${SUPPORTED_VERSION} layout: missing ${path}`);
  if (stat.isSymbolicLink()) throw new Error(`refusing symlink in package layout: ${path}`);
  if (stat.isDirectory()) {
    for (const name of readdirSync(path).sort()) validateTree(join(path, name));
    return;
  }
  if (!stat.isFile()) throw new Error(`unsupported Pi ${SUPPORTED_VERSION} layout: unsupported file ${path}`);
}

function copyTree(source: string, destination: string, root: string): void {
  const stat = safeLstat(source);
  if (!stat) throw new Error(`unsupported Pi ${SUPPORTED_VERSION} layout: missing ${source}`);
  if (stat.isSymbolicLink()) throw new Error(`refusing symlink in package layout: ${source}`);
  if (stat.isDirectory()) {
    makeDir(root, destination);
    for (const name of readdirSync(source).sort()) {
      copyTree(join(source, name), join(destination, name), root);
    }
    return;
  }
  if (!stat.isFile()) throw new Error(`unsupported Pi ${SUPPORTED_VERSION} layout: unsupported file ${source}`);
  makeDir(root, dirname(destination));
  assertNoSymlink(root, destination);
  copyFileSync(source, destination);
}

function copyFile(source: string, destination: string, root: string): void {
  requireFile(source, source);
  makeDir(root, dirname(destination));
  assertNoSymlink(root, destination);
  copyFileSync(source, destination);
}

function findNodeModulesRoot(packageRoot: string): string | undefined {
  const local = join(packageRoot, "node_modules");
  if (safeStat(local)?.isDirectory()) return realpathSync(local);
  let dir = dirname(packageRoot);
  for (;;) {
    if (basename(dir) === "node_modules" && safeStat(dir)?.isDirectory()) {
      return realpathSync(dir);
    }
    const candidate = join(dir, "node_modules");
    if (safeStat(candidate)?.isDirectory()) return realpathSync(candidate);
    const parent = dirname(dir);
    if (parent === dir) return undefined;
    dir = parent;
  }
}

function readPackageJson(packageRoot: string): Record<string, unknown> {
  const manifest = join(packageRoot, "package.json");
  requireFile(manifest, "package.json");
  let parsed: unknown;
  try {
    parsed = JSON.parse(readFileSync(manifest, "utf8"));
  } catch {
    throw new Error("unsupported Pi layout: invalid package.json");
  }
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    throw new Error("unsupported Pi layout: invalid package.json");
  }
  return parsed as Record<string, unknown>;
}

function resolveWasm(packageRoot: string, nodeModules: string | undefined, dependency: string, fallback: string): string {
  const candidates = [join(packageRoot, "node_modules", dependency)];
  if (nodeModules) candidates.push(join(nodeModules, dependency));
  const hoisted = resolve(packageRoot, "../..");
  if (basename(hoisted) === "node_modules") candidates.push(join(hoisted, dependency));
  candidates.push(join(packageRoot, fallback));
  for (const candidate of candidates) {
    const stat = safeLstat(candidate);
    if (!stat) continue;
    if (stat.isSymbolicLink()) throw new Error(`refusing symlink in package layout: ${candidate}`);
    if (stat.isFile()) return candidate;
  }
  throw new Error(
    `unsupported Pi ${SUPPORTED_VERSION} layout: missing ${basename(dependency)} dependency`,
  );
}

export async function stage(req: Request): Promise<string> {
  const stageDir = resolve(req.stageDir);
  const packageRoot = resolve(req.packageRoot);

  const stageStat = safeLstat(stageDir);
  if (!stageStat) throw new Error("stageDir does not exist");
  if (stageStat.isSymbolicLink()) throw new Error("refusing symlinked stageDir");
  if (!stageStat.isDirectory()) throw new Error("stageDir is not a directory");
  if (readdirSync(stageDir).length > 0) throw new Error("stageDir must be empty");

  if (!safeStat(packageRoot)?.isDirectory()) {
    throw new Error("unsupported Pi layout: packageRoot is not a directory");
  }
  const manifest = readPackageJson(packageRoot);
  if (manifest.version !== SUPPORTED_VERSION) {
    throw new Error(
      `unsupported Pi version ${JSON.stringify(manifest.version)} (expected ${SUPPORTED_VERSION})`,
    );
  }

  const required = [
    join("dist", "bun", "cli.js"),
    join("dist", "extensions", "codemode", "worker.js"),
    join("dist", "utils", "image-resize-worker.js"),
    join("dist", "utils", "image-resize-core.js"),
    join("dist", "utils", "exif-orientation.js"),
    join("dist", "utils", "photon.js"),
    join("dist", "core", "export-html", "template.html"),
    join("dist", "core", "export-html", "template.css"),
    join("dist", "core", "export-html", "template.js"),
    ...["marked.min.js", "marked-cjk-friendly.min.js", "highlight.min.js"].map(name =>
      join("dist", "core", "export-html", "vendor", name),
    ),
  ];
  for (const relative of required) requireFile(join(packageRoot, relative), relative);

  const nodeModules = findNodeModulesRoot(packageRoot);
  const photonWasm = resolveWasm(packageRoot, nodeModules,
    "@silvia-odwyer/photon-node/photon_rs_bg.wasm", "dist/utils/photon_rs_bg.wasm");
  const quickjsWasm = resolveWasm(packageRoot, nodeModules,
    "quickjs-wasi/quickjs.wasm", "dist/extensions/codemode/quickjs.wasm");

  validateTree(join(packageRoot, "dist"));
  for (const optional of ["docs", "examples"]) {
    const path = join(packageRoot, optional);
    const stat = safeLstat(path);
    if (stat) {
      if (stat.isSymbolicLink()) throw new Error(`refusing symlink in package layout: ${path}`);
      if (stat.isDirectory()) validateTree(path);
      else throw new Error(`unsupported Pi ${SUPPORTED_VERSION} layout: ${optional} is not a directory`);
    }
  }

  copyTree(join(packageRoot, "dist"), join(stageDir, "dist"), stageDir);
  copyFile(join(packageRoot, "package.json"), join(stageDir, "package.json"), stageDir);
  copyFile(
    join(packageRoot, "dist", "extensions", "codemode", "worker.js"),
    join(stageDir, "src", "extensions", "codemode", "worker.ts"),
    stageDir,
  );
  copyFile(
    join(packageRoot, "dist", "utils", "image-resize-worker.js"),
    join(stageDir, "src", "utils", "image-resize-worker.ts"),
    stageDir,
  );
  for (const name of ["image-resize-core.js", "exif-orientation.js", "photon.js"]) {
    copyFile(
      join(packageRoot, "dist", "utils", name),
      join(stageDir, "src", "utils", name),
      stageDir,
    );
  }

  const outDir = join(stageDir, "out");
  makeDir(stageDir, outDir);
  copyFile(join(packageRoot, "package.json"), join(outDir, "package.json"), stageDir);
  for (const name of ["README.md", "CHANGELOG.md"]) {
    const source = join(packageRoot, name);
    const stat = safeLstat(source);
    if (!stat) continue;
    if (stat.isSymbolicLink()) throw new Error(`refusing symlink in package layout: ${source}`);
    if (stat.isFile()) copyFile(source, join(outDir, name), stageDir);
    else throw new Error(`unsupported Pi ${SUPPORTED_VERSION} layout: ${name} is not a file`);
  }
  for (const name of ["docs", "examples"]) {
    const source = join(packageRoot, name);
    if (safeLstat(source)?.isDirectory()) copyTree(source, join(outDir, name), stageDir);
  }

  const themeSource = join(packageRoot, "dist", "modes", "interactive", "theme");
  if (safeLstat(themeSource)?.isDirectory()) {
    for (const name of readdirSync(themeSource).sort()) {
      if (!name.endsWith(".json")) continue;
      copyFile(join(themeSource, name), join(outDir, "theme", name), stageDir);
    }
  }
  const assetsSource = join(packageRoot, "dist", "modes", "interactive", "assets");
  if (safeLstat(assetsSource)?.isDirectory()) {
    copyTree(assetsSource, join(outDir, "assets"), stageDir);
  }
  copyTree(
    join(packageRoot, "dist", "core", "export-html"),
    join(outDir, "export-html"),
    stageDir,
  );
  copyFile(quickjsWasm, join(outDir, "quickjs.wasm"), stageDir);
  copyFile(photonWasm, join(outDir, "photon_rs_bg.wasm"), stageDir);

  if (nodeModules) {
    const link = join(stageDir, "node_modules");
    assertNoSymlink(stageDir, link);
    if (safeLstat(link)) throw new Error("staged node_modules already exists");
    symlinkSync(nodeModules, link, "dir");
  }

  const cli = join(stageDir, "dist", "bun", "cli.js");
  const source = readFileSync(cli, "utf8").replace(/^#![^\n]*/, "");
  writeFileSync(join(dirname(cli), "PI_AOT_DIRECT_BOOTSTRAP_V1.js"), bootstrap, { flag: "wx" });
  // First ESM dependency runs before Pi's imports, preserving import.meta.main.
  writeFileSync(cli, `import "./PI_AOT_DIRECT_BOOTSTRAP_V1.js";\n${source}`);
  return stageDir;
}
