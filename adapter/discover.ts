import {
  type Dirent,
  type Stats,
  existsSync,
  readFileSync,
  readdirSync,
  realpathSync,
  statSync,
} from "node:fs";
import { homedir } from "node:os";
import {
  basename,
  isAbsolute,
  join,
  relative,
  resolve,
  sep,
} from "node:path";
import { fileURLToPath } from "node:url";
import type { Entry, Request } from "./model";

class Decline extends Error {}

function decline(reason: string): never {
  throw new Decline(reason);
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function stripBom(text: string): string {
  return text.charCodeAt(0) === 0xfeff ? text.slice(1) : text;
}

function toPosix(path: string): string {
  return path.split(sep).join("/");
}

function safeStat(path: string) {
  try {
    return statSync(path);
  } catch {
    return undefined;
  }
}

function canonicalKey(path: string): string {
  let canonical = path;
  try {
    canonical = realpathSync(path);
  } catch {
    canonical = path;
  }
  const resolved = resolve(canonical);
  return process.platform === "win32" ? resolved.toLowerCase() : resolved;
}

function resolveFromBase(input: string, baseDir: string): string {
  let value = input.trim();
  if (value === "~") {
    value = homedir();
  } else if (value.startsWith("~/")) {
    value = join(homedir(), value.slice(2));
  }
  if (value.startsWith("file://")) {
    value = fileURLToPath(value);
  }
  return isAbsolute(value) ? resolve(value) : resolve(baseDir, value);
}

function resolveManagedPath(root: string, ...parts: string[]): string {
  const resolvedRoot = resolve(root);
  const resolvedPath = resolve(resolvedRoot, ...parts);
  if (
    resolvedPath !== resolvedRoot &&
    !resolvedPath.startsWith(`${resolvedRoot}${sep}`)
  ) {
    decline("path escapes install root");
  }
  return resolvedPath;
}

interface PackageSetting {
  source: string;
  autoload?: boolean;
  extensions?: string[];
}

interface GlobalSettings {
  packages: PackageSetting[];
  extensions: string[];
}

function readSettings(agentDir: string): GlobalSettings {
  const file = join(agentDir, "settings.json");
  if (!existsSync(file)) return { packages: [], extensions: [] };
  let parsed: unknown;
  try {
    parsed = JSON.parse(stripBom(readFileSync(file, "utf8")));
  } catch {
    decline("invalid settings.json");
  }
  if (!isObject(parsed)) decline("settings root is not an object");

  const packages: PackageSetting[] = [];
  if (parsed.packages !== undefined) {
    if (!Array.isArray(parsed.packages)) decline("settings packages is not an array");
    for (const item of parsed.packages) {
      if (typeof item === "string") {
        const source = item.trim();
        if (!source) decline("empty package source");
        packages.push({ source });
        continue;
      }
      if (!isObject(item)) decline("invalid package entry");
      if (typeof item.source !== "string" || !item.source.trim()) {
        decline("invalid package source");
      }
      if (item.autoload !== undefined && typeof item.autoload !== "boolean") {
        decline("invalid package autoload");
      }
      let extensions: string[] | undefined;
      if (item.extensions !== undefined) {
        if (
          !Array.isArray(item.extensions) ||
          !item.extensions.every((entry) => typeof entry === "string")
        ) {
          decline("invalid package extensions filter");
        }
        extensions = item.extensions;
      }
      packages.push({
        source: item.source.trim(),
        ...(item.autoload === undefined ? {} : { autoload: item.autoload }),
        ...(extensions === undefined ? {} : { extensions }),
      });
    }
  }

  let extensions: string[] = [];
  if (parsed.extensions !== undefined) {
    if (
      !Array.isArray(parsed.extensions) ||
      !parsed.extensions.every((entry) => typeof entry === "string")
    ) {
      decline("invalid global extensions list");
    }
    extensions = parsed.extensions;
  }

  return { packages, extensions };
}

interface PiManifest {
  extensions?: string[];
  skills?: string[];
  prompts?: string[];
  themes?: string[];
}

const RESOURCE_FIELDS = ["extensions", "skills", "prompts", "themes"] as const;

function readPiManifest(packageJsonPath: string): PiManifest | null {
  if (!existsSync(packageJsonPath)) return null;
  let pkg: unknown;
  try {
    pkg = JSON.parse(stripBom(readFileSync(packageJsonPath, "utf8")));
  } catch {
    decline("invalid package.json");
  }
  if (!isObject(pkg) || !isObject(pkg.pi)) return null;
  const manifest: PiManifest = {};
  for (const field of RESOURCE_FIELDS) {
    const value = pkg.pi[field];
    if (value === undefined) continue;
    if (
      !Array.isArray(value) ||
      !value.every((entry) => typeof entry === "string")
    ) {
      decline(`invalid pi.${field}`);
    }
    manifest[field] = value;
  }
  return manifest;
}

function hasManifestResourceFields(manifest: PiManifest): boolean {
  return RESOURCE_FIELDS.some((field) => manifest[field] !== undefined);
}

function assertSupportedGlob(pattern: string): void {
  let index = 0;
  while (index < pattern.length) {
    const char = pattern[index]!;
    if (char === "\\") {
      index += 2;
      continue;
    }
    if (char === "{" || char === "}") decline("unsupported brace pattern");
    if (
      (char === "@" || char === "+" || char === "?" || char === "*" || char === "!") &&
      pattern[index + 1] === "("
    ) {
      decline("unsupported extglob pattern");
    }
    if (char === "[") {
      let cursor = index + 1;
      if (pattern[cursor] === "!" || pattern[cursor] === "^") cursor += 1;
      if (pattern[cursor] === "]") cursor += 1;
      while (cursor < pattern.length && pattern[cursor] !== "]") {
        if (pattern[cursor] === "\\") cursor += 1;
        cursor += 1;
      }
      if (cursor >= pattern.length) decline("unclosed character class");
      index = cursor + 1;
      continue;
    }
    index += 1;
  }
}

function escapeRegex(char: string): string {
  return /[\\^$.*+?()[\]{}|]/.test(char) ? `\\${char}` : char;
}

function compileSegment(segment: string): RegExp {
  let source = "^";
  let index = 0;
  while (index < segment.length) {
    const char = segment[index]!;
    if (char === "\\") {
      if (index + 1 >= segment.length) decline("trailing escape");
      source += escapeRegex(segment[index + 1]!);
      index += 2;
      continue;
    }
    if (char === "*") {
      while (segment[index + 1] === "*") index += 1;
      source += ".*";
      index += 1;
      continue;
    }
    if (char === "?") {
      source += ".";
      index += 1;
      continue;
    }
    if (char === "[") {
      let cursor = index + 1;
      if (segment[cursor] === "!" || segment[cursor] === "^") cursor += 1;
      if (segment[cursor] === "]") cursor += 1;
      while (cursor < segment.length && segment[cursor] !== "]") {
        if (segment[cursor] === "\\") cursor += 1;
        cursor += 1;
      }
      if (cursor >= segment.length) decline("unclosed character class");
      let content = segment.slice(index + 1, cursor);
      const negated = content.startsWith("!") || content.startsWith("^");
      if (negated) content = content.slice(1);
      const cls = `[${negated ? "^" : ""}${content.replace(/\\/g, "\\\\")}]`;
      try {
        new RegExp(cls);
      } catch {
        decline("invalid character class");
      }
      source += cls;
      index = cursor + 1;
      continue;
    }
    source += escapeRegex(char);
    index += 1;
  }
  source += "$";
  return new RegExp(source, "s");
}

function matchSegments(
  patternSegments: string[],
  valueSegments: string[],
  patternIndex = 0,
  valueIndex = 0,
  seen = new Set<string>(),
): boolean {
  const key = `${patternIndex}:${valueIndex}`;
  if (seen.has(key)) return false;
  seen.add(key);
  if (patternIndex === patternSegments.length) {
    return valueIndex === valueSegments.length;
  }
  const patternSegment = patternSegments[patternIndex]!;
  if (patternSegment === "**") {
    if (
      matchSegments(patternSegments, valueSegments, patternIndex + 1, valueIndex, seen)
    ) {
      return true;
    }
    if (
      valueIndex < valueSegments.length &&
      !valueSegments[valueIndex]!.startsWith(".")
    ) {
      return matchSegments(
        patternSegments,
        valueSegments,
        patternIndex,
        valueIndex + 1,
        seen,
      );
    }
    return false;
  }
  if (valueIndex >= valueSegments.length) return false;
  const valueSegment = valueSegments[valueIndex]!;
  if (
    valueSegment.startsWith(".") &&
    !(patternSegment.startsWith(".") || patternSegment.startsWith("\\."))
  ) {
    return false;
  }
  if (!compileSegment(patternSegment).test(valueSegment)) return false;
  return matchSegments(
    patternSegments,
    valueSegments,
    patternIndex + 1,
    valueIndex + 1,
    seen,
  );
}

function globMatch(pattern: string, value: string): boolean {
  assertSupportedGlob(pattern);
  return matchSegments(pattern.split("/"), value.split("/"));
}

function matchesPatterns(
  filePath: string,
  patterns: string[],
  baseDir: string,
): boolean {
  const rel = toPosix(relative(baseDir, filePath));
  const name = basename(filePath);
  const absolute = toPosix(filePath);
  return patterns.some(
    (pattern) =>
      globMatch(pattern, rel) ||
      globMatch(pattern, name) ||
      globMatch(pattern, absolute),
  );
}

function normalizeExactPattern(pattern: string): string {
  let normalized = pattern;
  if (normalized.startsWith("./") || normalized.startsWith(".\\")) {
    normalized = normalized.slice(2);
  }
  if (normalized.startsWith("~/")) normalized = join(homedir(), normalized.slice(2));
  if (normalized.startsWith("file://")) normalized = fileURLToPath(normalized);
  return toPosix(normalized);
}

function matchesAnyExactPattern(
  filePath: string,
  patterns: string[],
  baseDir: string,
): boolean {
  const rel = toPosix(relative(baseDir, filePath));
  const absolute = toPosix(filePath);
  return patterns.some((pattern) => {
    const normalized = normalizeExactPattern(pattern);
    return normalized === rel || normalized === absolute;
  });
}

function applyPatterns(
  allPaths: string[],
  patterns: string[],
  baseDir: string,
): Set<string> {
  const includes: string[] = [];
  const excludes: string[] = [];
  const forceIncludes: string[] = [];
  const forceExcludes: string[] = [];
  for (const pattern of patterns) {
    if (pattern.startsWith("+")) {
      forceIncludes.push(pattern.slice(1));
    } else if (pattern.startsWith("-")) {
      forceExcludes.push(pattern.slice(1));
    } else if (pattern.startsWith("!")) {
      const target = pattern.slice(1);
      assertSupportedGlob(target);
      excludes.push(target);
    } else {
      assertSupportedGlob(pattern);
      includes.push(pattern);
    }
  }
  let result =
    includes.length === 0
      ? [...allPaths]
      : allPaths.filter((filePath) => matchesPatterns(filePath, includes, baseDir));
  if (excludes.length > 0) {
    result = result.filter(
      (filePath) => !matchesPatterns(filePath, excludes, baseDir),
    );
  }
  if (forceIncludes.length > 0) {
    for (const filePath of allPaths) {
      if (
        !result.includes(filePath) &&
        matchesAnyExactPattern(filePath, forceIncludes, baseDir)
      ) {
        result.push(filePath);
      }
    }
  }
  if (forceExcludes.length > 0) {
    result = result.filter(
      (filePath) => !matchesAnyExactPattern(filePath, forceExcludes, baseDir),
    );
  }
  return new Set(result);
}

function isEnabledByOverrides(
  filePath: string,
  patterns: string[],
  baseDir: string,
): boolean {
  const overrides = patterns.filter(
    (pattern) =>
      pattern.startsWith("!") ||
      pattern.startsWith("+") ||
      pattern.startsWith("-"),
  );
  const excludes = overrides
    .filter((pattern) => pattern.startsWith("!"))
    .map((pattern) => pattern.slice(1));
  const forceIncludes = overrides
    .filter((pattern) => pattern.startsWith("+"))
    .map((pattern) => pattern.slice(1));
  const forceExcludes = overrides
    .filter((pattern) => pattern.startsWith("-"))
    .map((pattern) => pattern.slice(1));
  for (const pattern of excludes) assertSupportedGlob(pattern);
  let enabled = true;
  if (excludes.length > 0 && matchesPatterns(filePath, excludes, baseDir)) {
    enabled = false;
  }
  if (
    forceIncludes.length > 0 &&
    matchesAnyExactPattern(filePath, forceIncludes, baseDir)
  ) {
    enabled = true;
  }
  if (
    forceExcludes.length > 0 &&
    matchesAnyExactPattern(filePath, forceExcludes, baseDir)
  ) {
    enabled = false;
  }
  return enabled;
}

function applyAutoloadDisabledPatterns(
  allPaths: string[],
  patterns: string[],
  baseDir: string,
): Map<string, boolean> {
  const result = new Map<string, boolean>();
  for (const pattern of patterns) {
    const target = pattern.slice(
      pattern.startsWith("+") || pattern.startsWith("-") || pattern.startsWith("!")
        ? 1
        : 0,
    );
    const enabled = !pattern.startsWith("-") && !pattern.startsWith("!");
    const exact = pattern.startsWith("+") || pattern.startsWith("-");
    if (!exact) assertSupportedGlob(target);
    for (const filePath of allPaths) {
      const hit = exact
        ? matchesAnyExactPattern(filePath, [target], baseDir)
        : matchesPatterns(filePath, [target], baseDir);
      if (hit) result.set(filePath, enabled);
    }
  }
  return result;
}

function isPattern(value: string): boolean {
  return (
    value.startsWith("!") ||
    value.startsWith("+") ||
    value.startsWith("-") ||
    value.includes("*") ||
    value.includes("?")
  );
}

function isOverridePattern(value: string): boolean {
  return (
    value.startsWith("!") || value.startsWith("+") || value.startsWith("-")
  );
}

function hasGlobPattern(value: string): boolean {
  return value.includes("*") || value.includes("?");
}

interface IgnoreRule {
  negated: boolean;
  dirOnly: boolean;
  anchored: boolean;
  pattern: string;
}

function readIgnoreRules(dir: string, rootDir: string): IgnoreRule[] {
  const rules: IgnoreRule[] = [];
  const relativeDir = relative(rootDir, dir);
  const prefix = relativeDir ? `${toPosix(relativeDir)}/` : "";
  for (const filename of [".gitignore", ".ignore", ".fdignore"]) {
    const file = join(dir, filename);
    if (!existsSync(file)) continue;
    let content: string;
    try {
      content = readFileSync(file, "utf8");
    } catch {
      decline("unreadable ignore file");
    }
    for (const line of content.split(/\r?\n/)) {
      const trimmed = line.trim();
      if (!trimmed) continue;
      if (trimmed.startsWith("#") && !trimmed.startsWith("\\#")) continue;
      let pattern = line;
      let negated = false;
      if (pattern.startsWith("!")) {
        negated = true;
        pattern = pattern.slice(1);
      } else if (pattern.startsWith("\\!")) {
        pattern = pattern.slice(1);
      } else if (pattern.startsWith("\\#")) {
        pattern = pattern.slice(1);
      }
      if (pattern.startsWith("/")) pattern = pattern.slice(1);
      let dirOnly = false;
      if (pattern.endsWith("/")) {
        dirOnly = true;
        pattern = pattern.slice(0, -1);
      }
      if (!pattern) continue;
      if (prefix) pattern = `${prefix}${pattern}`;
      assertSupportedGlob(pattern);
      rules.push({
        negated,
        dirOnly,
        anchored: pattern.includes("/"),
        pattern,
      });
    }
  }
  return rules;
}

function ignoreMatches(
  rule: IgnoreRule,
  relPath: string,
  isDir: boolean,
): boolean {
  if (rule.dirOnly && !isDir) return false;
  const candidate = toPosix(relPath).replace(/\/$/, "");
  if (!candidate) return false;
  const parts = candidate.split("/");
  if (rule.anchored) {
    for (let index = 1; index <= parts.length; index += 1) {
      if (globMatch(rule.pattern, parts.slice(0, index).join("/"))) return true;
    }
    return false;
  }
  return parts.some((part) => globMatch(rule.pattern, part));
}

function isIgnored(
  rules: IgnoreRule[],
  relPath: string,
  isDir: boolean,
): boolean {
  let ignored = false;
  for (const rule of rules) {
    if (ignoreMatches(rule, relPath, isDir)) ignored = !rule.negated;
  }
  return ignored;
}

function resolveExtensionEntries(dir: string): string[] | null {
  const packageJsonPath = join(dir, "package.json");
  if (existsSync(packageJsonPath)) {
    const manifest = readPiManifest(packageJsonPath);
    if (manifest?.extensions?.length) {
      const entries: string[] = [];
      for (const extPath of manifest.extensions) {
        const resolved = resolve(dir, extPath);
        if (existsSync(resolved)) entries.push(resolved);
      }
      if (entries.length > 0) return entries;
    }
  }
  const indexTs = join(dir, "index.ts");
  const indexJs = join(dir, "index.js");
  if (existsSync(indexTs)) return [indexTs];
  if (existsSync(indexJs)) return [indexJs];
  return null;
}

function collectAutoExtensionEntries(dir: string): string[] {
  const entries: string[] = [];
  if (!existsSync(dir)) return entries;
  const rootEntries = resolveExtensionEntries(dir);
  if (rootEntries) return rootEntries;

  const rules = readIgnoreRules(dir, dir);
  let dirEntries: Dirent[];
  try {
    dirEntries = readdirSync(dir, { withFileTypes: true });
  } catch {
    return entries;
  }
  for (const entry of dirEntries) {
    if (entry.name.startsWith(".")) continue;
    if (entry.name === "node_modules") continue;
    const fullPath = join(dir, entry.name);
    let isDir = entry.isDirectory();
    let isFile = entry.isFile();
    if (entry.isSymbolicLink()) {
      const stats = safeStat(fullPath);
      if (!stats) continue;
      isDir = stats.isDirectory();
      isFile = stats.isFile();
    }
    const relPath = toPosix(relative(dir, fullPath));
    if (isIgnored(rules, isDir ? `${relPath}/` : relPath, isDir)) continue;
    if (isFile && (entry.name.endsWith(".ts") || entry.name.endsWith(".js"))) {
      entries.push(fullPath);
    } else if (isDir) {
      const resolved = resolveExtensionEntries(fullPath);
      if (resolved) entries.push(...resolved);
    }
  }
  return entries;
}

function collectFilesFromPaths(paths: string[]): string[] {
  const files: string[] = [];
  for (const filePath of paths) {
    if (!existsSync(filePath)) continue;
    try {
      const stats = statSync(filePath);
      if (stats.isFile()) {
        files.push(filePath);
      } else if (stats.isDirectory()) {
        files.push(...collectAutoExtensionEntries(filePath));
      }
    } catch {
      continue;
    }
  }
  return files;
}

function expandPackageGlob(pattern: string, root: string): string[] {
  assertSupportedGlob(pattern);
  let relativePattern = pattern;
  if (isAbsolute(pattern)) {
    const rel = relative(root, pattern);
    if (!rel || rel.startsWith("..") || isAbsolute(rel)) {
      decline("glob escapes package root");
    }
    relativePattern = toPosix(rel);
  }
  const segments = relativePattern.split("/");
  if (segments.includes("..") || relativePattern.startsWith("/")) {
    decline("glob escapes package root");
  }
  const matches = new Set<string>();
  const visited = new Set<string>();
  const descend = relativePattern.includes("/");
  const walk = (absoluteDir: string, relativeDir: string) => {
    let realDir: string;
    try {
      realDir = realpathSync(absoluteDir);
    } catch {
      return;
    }
    if (visited.has(realDir)) return;
    visited.add(realDir);
    let entries: Dirent[];
    try {
      entries = readdirSync(absoluteDir, { withFileTypes: true });
    } catch {
      return;
    }
    for (const entry of entries) {
      if (entry.name.startsWith(".")) continue;
      const fullPath = join(absoluteDir, entry.name);
      const relPath = relativeDir ? `${relativeDir}/${entry.name}` : entry.name;
      let isDir = entry.isDirectory();
      let isFile = entry.isFile();
      if (entry.isSymbolicLink()) {
        const stats = safeStat(fullPath);
        if (!stats) continue;
        isDir = stats.isDirectory();
        isFile = stats.isFile();
      }
      if (
        (isFile || isDir) &&
        globMatch(relativePattern, relPath)
      ) {
        matches.add(fullPath);
      }
      if (isDir && descend) walk(fullPath, relPath);
    }
  };
  walk(root, "");
  return [...matches].sort(compareStrings);
}

function compareStrings(left: string, right: string): number {
  if (left < right) return -1;
  if (left > right) return 1;
  return 0;
}

function collectFilesFromManifestEntries(
  entries: string[],
  root: string,
): string[] {
  const sourceEntries = entries.filter((entry) => !isOverridePattern(entry));
  const resolved = sourceEntries.flatMap((entry) =>
    hasGlobPattern(entry)
      ? expandPackageGlob(entry, root)
      : [resolve(root, entry)],
  );
  return collectFilesFromPaths(resolved);
}

function manifestEnabledFiles(entries: string[], root: string): string[] {
  const allFiles = collectFilesFromManifestEntries(entries, root);
  const patterns = entries.filter(isOverridePattern);
  const enabled = applyPatterns(allFiles, patterns, root);
  return allFiles.filter((filePath) => enabled.has(filePath));
}

function collectManifestFiles(
  packageRoot: string,
  manifest: PiManifest | null,
): { allFiles: string[]; enabledByManifest: Set<string> } {
  const entries = manifest?.extensions;
  if (entries && entries.length > 0) {
    const allFiles = collectFilesFromManifestEntries(entries, packageRoot);
    const manifestPatterns = entries.filter(isOverridePattern);
    const enabledByManifest =
      manifestPatterns.length > 0
        ? applyPatterns(allFiles, manifestPatterns, packageRoot)
        : new Set(allFiles);
    return { allFiles: Array.from(enabledByManifest), enabledByManifest };
  }
  const conventionDir = join(packageRoot, "extensions");
  if (!existsSync(conventionDir)) {
    return { allFiles: [], enabledByManifest: new Set() };
  }
  const allFiles = collectAutoExtensionEntries(conventionDir);
  return { allFiles, enabledByManifest: new Set(allFiles) };
}

function collectDefaultResources(
  packageRoot: string,
  manifest: PiManifest | null,
): string[] {
  const entries = manifest?.extensions;
  if (entries !== undefined) return manifestEnabledFiles(entries, packageRoot);
  const dir = join(packageRoot, "extensions");
  if (!existsSync(dir)) return [];
  return collectAutoExtensionEntries(dir);
}

function collectPackageResources(
  packageRoot: string,
  filter: { autoload?: boolean; extensions?: string[] } | undefined,
): { paths: string[]; handled: boolean } {
  const manifest = readPiManifest(join(packageRoot, "package.json"));
  if (filter) {
    const paths: string[] = [];
    const patterns = filter.extensions;
    if (filter.autoload === false) {
      if ((patterns ?? []).length > 0) {
        const { allFiles } = collectManifestFiles(packageRoot, manifest);
        const enabledByUser = applyAutoloadDisabledPatterns(
          allFiles,
          patterns ?? [],
          packageRoot,
        );
        for (const [filePath, enabled] of enabledByUser) {
          if (enabled) paths.push(filePath);
        }
      }
    } else if (patterns === undefined) {
      paths.push(...collectDefaultResources(packageRoot, manifest));
    } else if (patterns.length > 0) {
      const { allFiles } = collectManifestFiles(packageRoot, manifest);
      const enabledByUser = applyPatterns(allFiles, patterns, packageRoot);
      for (const filePath of allFiles) {
        if (enabledByUser.has(filePath)) paths.push(filePath);
      }
    }
    return { paths, handled: true };
  }
  if (manifest && hasManifestResourceFields(manifest)) {
    if (manifest.extensions === undefined) {
      return { paths: [], handled: true };
    }
    return {
      paths: manifestEnabledFiles(manifest.extensions, packageRoot),
      handled: true,
    };
  }
  const extensionDir = join(packageRoot, "extensions");
  const paths = existsSync(extensionDir)
    ? collectAutoExtensionEntries(extensionDir)
    : [];
  const hasAnyDir = RESOURCE_FIELDS.some((field) =>
    existsSync(join(packageRoot, field)),
  );
  return { paths, handled: hasAnyDir };
}

type ParsedSource =
  | { type: "npm"; name: string; version?: string }
  | { type: "git"; host: string; path: string }
  | { type: "local"; path: string };

function parseNpmSpec(source: string): ParsedSource | null {
  const spec = source.slice("npm:".length).trim();
  if (!spec) return null;
  let name = spec;
  let version: string | undefined;
  if (spec.startsWith("@")) {
    const slash = spec.indexOf("/");
    if (slash < 0) return null;
    const at = spec.indexOf("@", slash);
    if (at >= 0) {
      name = spec.slice(0, at);
      version = spec.slice(at + 1) || undefined;
    }
  } else {
    const at = spec.indexOf("@");
    if (at >= 0) {
      name = spec.slice(0, at);
      version = spec.slice(at + 1) || undefined;
    }
  }
  if (!name) return null;
  return { type: "npm", name, ...(version === undefined ? {} : { version }) };
}

function safeGitPart(value: string, allowSlash: boolean): boolean {
  let decoded: string;
  try {
    decoded = decodeURIComponent(value);
  } catch {
    return false;
  }
  for (const candidate of [value, decoded]) {
    if (
      candidate.includes("\0") ||
      candidate.includes("\\") ||
      candidate.startsWith("/")
    ) {
      return false;
    }
    if (!allowSlash && candidate.includes("/")) return false;
    if (candidate.split("/").includes("..")) return false;
  }
  return true;
}

function parseGitSource(source: string): ParsedSource | null {
  const trimmed = source.trim();
  const hasGitPrefix = trimmed.startsWith("git:");
  let url = hasGitPrefix ? trimmed.slice("git:".length).trim() : trimmed;
  if (!hasGitPrefix && !/^(https?|ssh|git):\/\//i.test(url)) return null;

  let host = "";
  let rawPath = "";
  const scpLike = url.match(/^git@([^:]+):(.+)$/);
  if (scpLike) {
    host = scpLike[1] ?? "";
    const pathWithRef = scpLike[2] ?? "";
    const refSeparator = pathWithRef.indexOf("@");
    rawPath =
      refSeparator >= 0 ? pathWithRef.slice(0, refSeparator) : pathWithRef;
  } else if (/^(https?|ssh|git):\/\//i.test(url)) {
    let parsed: URL;
    try {
      parsed = new URL(url);
    } catch {
      return null;
    }
    host = parsed.hostname;
    let pathname = parsed.pathname.replace(/^\/+/, "");
    const refSeparator = pathname.indexOf("@");
    if (refSeparator >= 0) pathname = pathname.slice(0, refSeparator);
    rawPath = pathname;
  } else {
    const hosted = url.match(/^(github|gitlab|bitbucket):(.+)$/i);
    if (hosted) {
      const hosts: Record<string, string> = {
        github: "github.com",
        gitlab: "gitlab.com",
        bitbucket: "bitbucket.org",
      };
      host = hosts[hosted[1]!.toLowerCase()] ?? "";
      rawPath = hosted[2] ?? "";
    } else {
      const slashIndex = url.indexOf("/");
      if (slashIndex < 0) return null;
      host = url.slice(0, slashIndex);
      if (!host.includes(".") && host !== "localhost") return null;
      let pathWithRef = url.slice(slashIndex + 1);
      const refSeparator = pathWithRef.indexOf("@");
      if (refSeparator >= 0) pathWithRef = pathWithRef.slice(0, refSeparator);
      rawPath = pathWithRef;
    }
  }

  const normalizedPath = rawPath.replace(/\.git$/, "").replace(/^\/+/, "");
  if (!host || !normalizedPath) return null;
  if (normalizedPath.split("/").length < 2) return null;
  if (!safeGitPart(host, false) || !safeGitPart(normalizedPath, true)) {
    return null;
  }
  return { type: "git", host, path: normalizedPath };
}

function parseSource(source: string): ParsedSource {
  if (source.startsWith("npm:")) {
    return parseNpmSpec(source) ?? { type: "local", path: source };
  }
  const git = parseGitSource(source);
  if (git) return git;
  return { type: "local", path: source };
}

function npmVersionMatches(
  installed: string | undefined,
  constraint: string | undefined,
): boolean {
  if (!constraint) return true;
  if (constraint === "latest" || constraint === "next" || constraint === "canary") {
    return true;
  }
  if (!installed) return false;
  const exact = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/.test(constraint);
  if (exact) return installed === constraint;
  if (constraint.startsWith("^") || constraint.startsWith("~")) {
    return installed.startsWith(constraint.slice(1));
  }
  decline("unsupported npm range");
}

function readInstalledNpmVersion(packageRoot: string): string | undefined {
  const file = join(packageRoot, "package.json");
  if (!existsSync(file)) return undefined;
  try {
    const pkg = JSON.parse(stripBom(readFileSync(file, "utf8"))) as unknown;
    if (isObject(pkg) && typeof pkg.version === "string") return pkg.version;
  } catch {
    decline("invalid package.json");
  }
  return undefined;
}

function packageRootForSource(
  parsed: ParsedSource,
  agentDir: string,
): string | null {
  if (parsed.type === "local") return null;
  if (parsed.type === "npm") {
    const parts = parsed.name.split("/");
    if (
      !parsed.name ||
      parts.some((part) => !part || part === "." || part === "..") ||
      parsed.name.includes("\\")
    ) {
      decline("invalid npm package name");
    }
    const root = resolveManagedPath(
      agentDir,
      "npm",
      "node_modules",
      ...parts,
    );
    if (!existsSync(root)) return null;
    const version = readInstalledNpmVersion(root);
    if (!npmVersionMatches(version, parsed.version)) return null;
    return root;
  }
  const root = resolveManagedPath(
    agentDir,
    "git",
    parsed.host,
    ...parsed.path.split("/"),
  );
  return existsSync(root) ? root : null;
}

function collectSourceMatches(
  packageSetting: PackageSetting,
  agentDir: string,
): string[] {
  const parsed = parseSource(packageSetting.source);
  const filter =
    packageSetting.autoload === undefined &&
    packageSetting.extensions === undefined
      ? undefined
      : {
          ...(packageSetting.autoload === undefined
            ? {}
            : { autoload: packageSetting.autoload }),
          ...(packageSetting.extensions === undefined
            ? {}
            : { extensions: packageSetting.extensions }),
        };
  if (parsed.type === "local") {
    const resolved = resolveFromBase(parsed.path, agentDir);
    if (!existsSync(resolved)) return [];
    let stats: Stats;
    try {
      stats = statSync(resolved);
    } catch {
      return [];
    }
    if (stats.isFile()) return [resolved];
    if (!stats.isDirectory()) return [];
    const { paths, handled } = collectPackageResources(resolved, filter);
    return handled ? paths : [resolved];
  }
  const root = packageRootForSource(parsed, agentDir);
  if (!root) return [];
  const stats = safeStat(root);
  if (!stats?.isDirectory()) return [];
  return collectPackageResources(root, filter).paths;
}

function resolveLocalEntries(entries: string[], baseDir: string): string[] {
  if (entries.length === 0) return [];
  const plain: string[] = [];
  const patterns: string[] = [];
  for (const entry of entries) {
    if (isPattern(entry)) patterns.push(entry);
    else plain.push(entry);
  }
  const resolvedPlain = plain.map((entry) => resolveFromBase(entry, baseDir));
  const allFiles = collectFilesFromPaths(resolvedPlain);
  const enabled = applyPatterns(allFiles, patterns, baseDir);
  return allFiles.filter((filePath) => enabled.has(filePath));
}

interface Candidate {
  path: string;
  rank: number;
  sequence: number;
}

function compareCandidates(left: Candidate, right: Candidate): number {
  if (left.rank !== right.rank) return left.rank - right.rank;
  return left.sequence - right.sequence;
}

function discoverSync(req: Request): Entry[] {
  if (
    typeof req?.agentDir !== "string" ||
    !isAbsolute(req.agentDir) ||
    !existsSync(req.agentDir)
  ) {
    return [];
  }
  const agentDir = resolve(req.agentDir);
  const settings = readSettings(agentDir);
  const candidates: Candidate[] = [];
  let sequence = 0;
  const add = (paths: string[], rank: number) => {
    for (const path of paths) {
      candidates.push({ path, rank, sequence });
      sequence += 1;
    }
  };

  for (const packageSetting of settings.packages) {
    add(collectSourceMatches(packageSetting, agentDir), 4);
  }
  add(resolveLocalEntries(settings.extensions, agentDir), 2);
  const loose = collectAutoExtensionEntries(join(agentDir, "extensions")).filter(
    (filePath) => isEnabledByOverrides(filePath, settings.extensions, agentDir),
  );
  add(loose, 3);

  candidates.sort(compareCandidates);
  const seen = new Set<string>();
  const entries: Entry[] = [];
  for (const candidate of candidates) {
    const key = canonicalKey(candidate.path);
    if (seen.has(key)) continue;
    seen.add(key);
    entries.push({
      id: `global:${candidate.path}`,
      origin: "global",
      source: candidate.path,
      enabled: true,
      dependencies: [],
      assets: [],
      bundle: null,
      chunks: [],
    });
  }
  return entries;
}

export async function discover(req: Request): Promise<Entry[]> {
  try {
    return discoverSync(req);
  } catch {
    return [];
  }
}
