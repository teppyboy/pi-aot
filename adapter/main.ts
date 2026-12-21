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
  extname,
  isAbsolute,
  join,
  relative,
  resolve,
} from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { bundle } from "./bundle";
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
import { stage } from "./stage";

declare const Bun: {
  resolveSync(specifier: string, parent: string): string;
};

const RESOURCE_LOADER_MARKER = "pi-aot resource origins v1";
const SUPPORTED_PI_VERSION = "1.10.0";
const SCRIPT_EXTENSIONS = new Set([
  ".js",
  ".mjs",
  ".cjs",
  ".jsx",
  ".ts",
  ".mts",
  ".cts",
  ".tsx",
]);
const HOST_ALIASES = new Set([
  "@earendil-works/pi-coding-agent",
  "@mariozechner/pi-coding-agent",
  "@earendil-works/pi-ai",
  "@earendil-works/pi-ai/compat",
  "@mariozechner/pi-ai",
  "@mariozechner/pi-ai/compat",
]);
const REGEX_KEYWORDS = new Set([
  "return",
  "throw",
  "case",
  "delete",
  "void",
  "typeof",
  "instanceof",
  "in",
  "of",
  "yield",
  "await",
  "else",
  "do",
  "new",
]);
const DECLARATION_STOPS = new Set([
  "import",
  "export",
  "const",
  "let",
  "var",
  "function",
  "class",
  "return",
]);

interface Token {
  kind: "id" | "string" | "number" | "punct" | "regex";
  value: string;
}

interface TokenizeResult {
  tokens: Token[];
  ambiguousImportMetaUrl: string | null;
}

interface ModuleScan {
  specifiers: string[];
  assetSpecifiers: string[];
  failure?: string;
}

interface GraphResult {
  dependencies: string[];
  assets: string[];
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

function isIdStart(char: string): boolean {
  return /[A-Za-z_$]/.test(char) || char.charCodeAt(0) > 127;
}

function isIdPart(char: string): boolean {
  return /[A-Za-z0-9_$]/.test(char) || char.charCodeAt(0) > 127;
}

function decodeEscapes(raw: string): string {
  let out = "";
  for (let index = 0; index < raw.length; index += 1) {
    const char = raw[index]!;
    if (char !== "\\") {
      out += char;
      continue;
    }
    index += 1;
    if (index >= raw.length) {
      out += "\\";
      break;
    }
    const escaped = raw[index]!;
    switch (escaped) {
      case "n":
        out += "\n";
        break;
      case "r":
        out += "\r";
        break;
      case "t":
        out += "\t";
        break;
      case "b":
        out += "\b";
        break;
      case "f":
        out += "\f";
        break;
      case "v":
        out += "\v";
        break;
      case "0":
        out += "\0";
        break;
      case "x": {
        const hex = raw.slice(index + 1, index + 3);
        if (/^[0-9a-fA-F]{2}$/.test(hex)) {
          out += String.fromCharCode(Number.parseInt(hex, 16));
          index += 2;
        } else {
          out += "x";
        }
        break;
      }
      case "u": {
        if (raw[index + 1] === "{") {
          const end = raw.indexOf("}", index + 2);
          const hex = end === -1 ? "" : raw.slice(index + 2, end);
          if (end !== -1 && /^[0-9a-fA-F]+$/.test(hex)) {
            try {
              out += String.fromCodePoint(Number.parseInt(hex, 16));
              index = end;
            } catch {
              out += "u";
            }
          } else {
            out += "u";
          }
        } else {
          const hex = raw.slice(index + 1, index + 5);
          if (/^[0-9a-fA-F]{4}$/.test(hex)) {
            out += String.fromCharCode(Number.parseInt(hex, 16));
            index += 4;
          } else {
            out += "u";
          }
        }
        break;
      }
      case "\r":
        if (raw[index + 1] === "\n") index += 1;
        break;
      case "\n":
        break;
      default:
        out += escaped;
    }
  }
  return out;
}

function tokenize(source: string): TokenizeResult {
  const tokens: Token[] = [];
  let ambiguousImportMetaUrl: string | null = null;
  const flag = (message: string) => {
    if (!ambiguousImportMetaUrl) ambiguousImportMetaUrl = message;
  };
  const canStartRegex = (): boolean => {
    const previous = tokens[tokens.length - 1];
    if (!previous) return true;
    if (previous.kind === "punct") {
      return !(previous.value === ")" || previous.value === "]" || previous.value === ".");
    }
    if (previous.kind === "id") return REGEX_KEYWORDS.has(previous.value);
    return false;
  };

  const scan = (start: number, stopAtTemplateBrace: boolean): number => {
    let index = start;
    let braceDepth = 0;
    while (index < source.length) {
      const char = source[index]!;
      if (
        char === " " ||
        char === "\t" ||
        char === "\r" ||
        char === "\n" ||
        char === "\f" ||
        char === "\v" ||
        char === "\uFEFF"
      ) {
        index += 1;
        continue;
      }
      if (char === "/" && source[index + 1] === "/") {
        index += 2;
        while (index < source.length && source[index] !== "\n" && source[index] !== "\r") {
          index += 1;
        }
        continue;
      }
      if (char === "/" && source[index + 1] === "*") {
        index += 2;
        while (
          index < source.length &&
          !(source[index] === "*" && source[index + 1] === "/")
        ) {
          index += 1;
        }
        index = index < source.length ? index + 2 : index;
        continue;
      }
      if (char === "'" || char === '"') {
        const quote = char;
        let cursor = index + 1;
        let raw = "";
        let closed = false;
        while (cursor < source.length) {
          const current = source[cursor]!;
          if (current === "\\") {
            raw += current;
            cursor += 1;
            if (cursor < source.length) {
              raw += source[cursor]!;
              cursor += 1;
            }
            continue;
          }
          if (current === quote) {
            closed = true;
            cursor += 1;
            break;
          }
          if (current === "\n" || current === "\r") break;
          raw += current;
          cursor += 1;
        }
        if (!closed) {
          index = cursor;
          continue;
        }
        if (raw.includes("import.meta.url")) {
          flag("ambiguous resource rewrite: import.meta.url appears in a string literal");
        }
        tokens.push({ kind: "string", value: decodeEscapes(raw) });
        index = cursor;
        continue;
      }
      if (char === "`") {
        let cursor = index + 1;
        let hadExpression = false;
        let raw = "";
        while (cursor < source.length) {
          const current = source[cursor]!;
          if (current === "\\") {
            raw += current;
            cursor += 1;
            if (cursor < source.length) {
              raw += source[cursor]!;
              cursor += 1;
            }
            continue;
          }
          if (current === "`") {
            if (raw.includes("import.meta.url")) {
              flag(
                "ambiguous resource rewrite: import.meta.url appears in a template literal",
              );
            }
            if (hadExpression) {
              tokens.push({ kind: "punct", value: "`" });
            } else {
              tokens.push({ kind: "string", value: decodeEscapes(raw) });
            }
            cursor += 1;
            break;
          }
          if (current === "$" && source[cursor + 1] === "{") {
            if (raw.includes("import.meta.url")) {
              flag(
                "ambiguous resource rewrite: import.meta.url appears in a template literal",
              );
            }
            raw = "";
            const opening = !hadExpression;
            if (opening) {
              tokens.push({ kind: "punct", value: "`" });
              hadExpression = true;
            }
            cursor = scan(cursor + 2, true);
            raw = "";
            continue;
          }
          raw += current;
          cursor += 1;
        }
        index = cursor;
        continue;
      }
      if (char === "/" && canStartRegex()) {
        let cursor = index + 1;
        let body = "";
        let closed = false;
        let inClass = false;
        while (cursor < source.length) {
          const current = source[cursor]!;
          if (current === "\\") {
            body += current;
            cursor += 1;
            if (cursor < source.length) {
              body += source[cursor]!;
              cursor += 1;
            }
            continue;
          }
          if (current === "\n" || current === "\r") break;
          if (current === "[") inClass = true;
          else if (current === "]") inClass = false;
          else if (current === "/" && !inClass) {
            closed = true;
            cursor += 1;
            break;
          }
          body += current;
          cursor += 1;
        }
        if (closed) {
          while (cursor < source.length && /[A-Za-z]/.test(source[cursor]!)) {
            body += source[cursor]!;
            cursor += 1;
          }
          if (body.includes("import.meta.url")) {
            flag("ambiguous resource rewrite: import.meta.url appears in a regex literal");
          }
          tokens.push({ kind: "regex", value: body });
          index = cursor;
          continue;
        }
      }
      if (isIdStart(char)) {
        let cursor = index + 1;
        while (cursor < source.length && isIdPart(source[cursor]!)) cursor += 1;
        tokens.push({ kind: "id", value: source.slice(index, cursor) });
        index = cursor;
        continue;
      }
      if (/[0-9]/.test(char)) {
        let cursor = index + 1;
        while (cursor < source.length && /[0-9A-Za-z_.]/.test(source[cursor]!)) {
          cursor += 1;
        }
        tokens.push({ kind: "number", value: source.slice(index, cursor) });
        index = cursor;
        continue;
      }
      if (char === "{" && stopAtTemplateBrace) {
        braceDepth += 1;
        tokens.push({ kind: "punct", value: "{" });
        index += 1;
        continue;
      }
      if (char === "}" && stopAtTemplateBrace) {
        if (braceDepth === 0) {
          tokens.push({ kind: "punct", value: "}" });
          return index + 1;
        }
        braceDepth -= 1;
        tokens.push({ kind: "punct", value: "}" });
        index += 1;
        continue;
      }
      tokens.push({ kind: "punct", value: char });
      index += 1;
    }
    return index;
  };

  scan(0, false);
  return { tokens, ambiguousImportMetaUrl };
}

function isPunct(token: Token | undefined, value: string): boolean {
  return token?.kind === "punct" && token.value === value;
}

function isId(token: Token | undefined, value: string): boolean {
  return token?.kind === "id" && token.value === value;
}

function isImportMetaUrlAt(tokens: Token[], start: number): boolean {
  return (
    isId(tokens[start], "import") &&
    isPunct(tokens[start + 1], ".") &&
    isId(tokens[start + 2], "meta") &&
    isPunct(tokens[start + 3], ".") &&
    isId(tokens[start + 4], "url")
  );
}

function containsImportMetaUrl(tokens: Token[]): boolean {
  for (let index = 0; index < tokens.length; index += 1) {
    if (isImportMetaUrlAt(tokens, index)) return true;
  }
  return false;
}

function findMatchingParen(tokens: Token[], open: number): number {
  let depth = 0;
  for (let index = open; index < tokens.length; index += 1) {
    if (isPunct(tokens[index], "(")) depth += 1;
    else if (isPunct(tokens[index], ")")) {
      depth -= 1;
      if (depth === 0) return index;
    }
  }
  return -1;
}

function findFromSpecifier(tokens: Token[], start: number): string | undefined {
  let depth = 0;
  for (let index = start; index < tokens.length && index < start + 256; index += 1) {
    const token = tokens[index]!;
    if (token.kind === "punct") {
      if (token.value === ";") return undefined;
      if (token.value === "=" && depth === 0) return undefined;
      if (token.value === "{" || token.value === "(" || token.value === "[") {
        depth += 1;
        continue;
      }
      if (token.value === "}" || token.value === ")" || token.value === "]") {
        if (depth === 0) return undefined;
        depth -= 1;
        continue;
      }
    }
    if (depth === 0 && isId(token, "from")) {
      const next = tokens[index + 1];
      return next?.kind === "string" ? next.value : undefined;
    }
    if (depth === 0 && token.kind === "id" && index > start && DECLARATION_STOPS.has(token.value)) {
      return undefined;
    }
    if (
      depth === 0 &&
      index === start &&
      token.kind === "id" &&
      new Set(["const", "let", "var", "function", "class", "default", "return"]).has(
        token.value,
      )
    ) {
      return undefined;
    }
  }
  return undefined;
}

function scanModuleSource(source: string): ModuleScan {
  const { tokens, ambiguousImportMetaUrl } = tokenize(source);
  const specifiers: string[] = [];
  const assetSpecifiers: string[] = [];
  let failure = ambiguousImportMetaUrl ?? undefined;

  for (let index = 0; index < tokens.length; index += 1) {
    const token = tokens[index]!;
    const previous = tokens[index - 1];

    if (isId(token, "new") && isId(tokens[index + 1], "URL") && isPunct(tokens[index + 2], "(")) {
      const close = findMatchingParen(tokens, index + 2);
      if (close !== -1) {
        const inside = tokens.slice(index + 3, close);
        if (containsImportMetaUrl(inside)) {
          const normalized = inside.slice();
          if (isPunct(normalized[normalized.length - 1], ",")) normalized.pop();
          const matches =
            normalized.length === 7 &&
            normalized[0]?.kind === "string" &&
            isPunct(normalized[1], ",") &&
            isImportMetaUrlAt(normalized, 2);
          if (matches) {
            assetSpecifiers.push(normalized[0]!.value);
          } else if (!failure) {
            failure =
              "ambiguous resource rewrite: unsupported new URL(..., import.meta.url) expression";
          }
        }
      }
    }

    if (previous && isPunct(previous, ".")) continue;

    if (isId(token, "import")) {
      const next = tokens[index + 1];
      if (isPunct(next, "(")) {
        const first = tokens[index + 2];
        const after = tokens[index + 3];
        if (first?.kind === "string" && (isPunct(after, ")") || isPunct(after, ","))) {
          specifiers.push(first.value);
        } else if (!failure) {
          failure = "unsafe dynamic import: specifier must be a single string literal";
        }
      } else if (isPunct(next, ".")) {
        if (isId(tokens[index + 2], "meta")) {
          const afterMeta = tokens[index + 3];
          if (isPunct(afterMeta, ".") && isId(tokens[index + 4], "url")) {
            // Recognized import.meta.url expression rewrite.
          } else if (
            isPunct(afterMeta, "[") &&
            tokens[index + 4]?.kind === "string" &&
            tokens[index + 4]!.value === "url"
          ) {
            failure ??= "ambiguous resource rewrite: computed import.meta.url access";
          } else if (
            isPunct(afterMeta, "?") &&
            isPunct(tokens[index + 4], ".") &&
            isId(tokens[index + 5], "url")
          ) {
            failure ??= "ambiguous resource rewrite: optional import.meta.url access";
          }
        }
      } else if (next?.kind === "string") {
        specifiers.push(next.value);
      } else if (next?.kind === "id" || isPunct(next, "{") || isPunct(next, "*")) {
        const specifier = findFromSpecifier(tokens, index + 1);
        if (specifier !== undefined) specifiers.push(specifier);
      }
      continue;
    }

    if (isId(token, "export")) {
      const next = tokens[index + 1];
      const after = tokens[index + 2];
      if (
        isPunct(next, "*") ||
        isPunct(next, "{") ||
        (isId(next, "type") && (isPunct(after, "{") || isPunct(after, "*")))
      ) {
        const specifier = findFromSpecifier(tokens, index + 1);
        if (specifier !== undefined) specifiers.push(specifier);
      }
      continue;
    }

    if (isId(token, "require") && isPunct(tokens[index + 1], "(")) {
      const first = tokens[index + 2];
      const after = tokens[index + 3];
      if (first?.kind === "string" && isPunct(after, ")")) {
        specifiers.push(first.value);
      } else if (!failure) {
        failure = "unsafe dynamic require: specifier must be a single string literal";
      }
    }
  }

  return { specifiers, assetSpecifiers, ...(failure ? { failure } : {}) };
}

function isScriptFile(path: string): boolean {
  return SCRIPT_EXTENSIONS.has(extname(path).toLowerCase());
}

function resolveDependency(
  specifier: string,
  issuer: string,
): { path?: string; error?: string } {
  if (!specifier) return { error: `empty import specifier in ${issuer}` };
  if (HOST_ALIASES.has(specifier)) return {};
  if (specifier.startsWith("node:") || specifier.startsWith("bun:")) return {};
  if (specifier.startsWith("http:") || specifier.startsWith("https:") || specifier.startsWith("data:")) {
    return { error: `unsupported import specifier ${specifier} in ${issuer}` };
  }
  let target: string;
  try {
    if (specifier.startsWith("file:")) {
      target = fileURLToPath(specifier);
    } else if (isAbsolute(specifier)) {
      target = specifier;
    } else {
      target = Bun.resolveSync(specifier, dirname(issuer));
    }
  } catch {
    return { error: `cannot resolve ${specifier} from ${dirname(issuer)}` };
  }
  let canonical: string;
  try {
    canonical = realpathSync(target);
  } catch {
    return { error: `unreadable dependency ${specifier} from ${issuer}` };
  }
  let stats: ReturnType<typeof statSync>;
  try {
    stats = statSync(canonical);
  } catch {
    return { error: `unreadable dependency ${specifier} from ${issuer}` };
  }
  if (!stats.isFile()) {
    return { error: `dependency is not a file ${specifier} from ${issuer}` };
  }
  return { path: canonical };
}

function resolveAsset(
  literal: string,
  issuer: string,
): { path?: string; error?: string } {
  let url: URL;
  try {
    url = new URL(literal, pathToFileURL(issuer));
  } catch {
    return { error: `ambiguous resource rewrite: invalid URL ${literal} in ${issuer}` };
  }
  if (url.protocol !== "file:") return {};
  let target: string;
  try {
    target = resolve(fileURLToPath(url));
  } catch {
    return { error: `cannot resolve asset ${literal} from ${issuer}` };
  }
  let stats: ReturnType<typeof statSync>;
  try {
    stats = statSync(target);
  } catch {
    return { error: `cannot resolve asset ${literal} from ${issuer}` };
  }
  if (!stats.isFile()) {
    return { error: `asset is not a file ${literal} from ${issuer}` };
  }
  return { path: target };
}

function inspectEntryGraph(source: string): GraphResult {
  const dependencies = new Set<string>();
  const assets = new Set<string>();
  if (!isAbsolute(source)) {
    return { dependencies: [], assets: [], failure: "entry source must be absolute" };
  }
  let rootCanonical: string;
  try {
    const stats = statSync(source);
    if (!stats.isFile()) {
      return { dependencies: [], assets: [], failure: `entry source is not a file ${source}` };
    }
    rootCanonical = realpathSync(source);
  } catch {
    return { dependencies: [], assets: [], failure: `missing entry source ${source}` };
  }

  const queue: string[] = [rootCanonical];
  const visited = new Set<string>([rootCanonical]);
  let failure: string | undefined;

  while (queue.length > 0 && !failure) {
    const current = queue.shift()!;
    let text: string;
    try {
      text = readFileSync(current, "utf8");
    } catch {
      failure = `unreadable source ${current}`;
      break;
    }
    const scanned = scanModuleSource(text);
    if (scanned.failure) {
      failure = scanned.failure;
      break;
    }
    for (const specifier of scanned.specifiers) {
      const resolved = resolveDependency(specifier, current);
      if (resolved.error) {
        failure = resolved.error;
        break;
      }
      if (!resolved.path) continue;
      const canonical = resolved.path;
      if (canonical === rootCanonical) continue;
      dependencies.add(canonical);
      if (!visited.has(canonical) && isScriptFile(canonical)) {
        visited.add(canonical);
        queue.push(canonical);
      }
    }
    if (failure) break;
    for (const specifier of scanned.assetSpecifiers) {
      const resolved = resolveAsset(specifier, current);
      if (resolved.error) {
        failure = resolved.error;
        break;
      }
      if (resolved.path) assets.add(resolved.path);
    }
  }

  return {
    dependencies: [...dependencies].sort(compareStrings),
    assets: [...assets].sort(compareStrings),
    ...(failure ? { failure } : {}),
  };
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
    const manifest = JSON.parse(readFileSync(join(stagePath, "package.json"), "utf8")) as unknown;
    if (
      typeof manifest !== "object" ||
      manifest === null ||
      Array.isArray(manifest) ||
      (manifest as { version?: unknown }).version !== SUPPORTED_PI_VERSION
    ) {
      return false;
    }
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
  const failures: Failure[] = [];
  const entries: Entry[] = [];
  for (const found of discovered) {
    const graph = inspectEntryGraph(found.source);
    const entry: Entry = {
      ...found,
      dependencies: graph.dependencies,
      assets: graph.assets,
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
  const graphs = new Map<string, GraphResult>();
  const finalEntries: Entry[] = [];

  for (const input of req.entries) {
    const graph = inspectEntryGraph(input.source);
    graphs.set(input.id, graph);
    finalEntries.push({
      ...input,
      dependencies: graph.dependencies,
      assets: graph.assets,
      bundle: null,
      chunks: [],
    });
  }

  const eligible = new Set<string>();
  for (const entry of finalEntries) {
    const graph = graphs.get(entry.id)!;
    if (excluded.has(entry.id)) {
      failures.push({
        entryId: entry.id,
        phase: "exclude",
        reason: "explicitly excluded by request",
      });
      continue;
    }
    if (!entry.enabled) {
      failures.push({ entryId: entry.id, phase: "exclude", reason: "disabled entry" });
      continue;
    }
    if (entry.origin !== "global") {
      failures.push({
        entryId: entry.id,
        phase: "exclude",
        reason: `origin ${entry.origin} is not global`,
      });
      continue;
    }
    if (graph.failure) {
      failures.push({ entryId: entry.id, phase: "inspect", reason: graph.failure });
      continue;
    }
    eligible.add(entry.id);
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

  for (let index = 0; index < finalEntries.length; index += 1) {
    const entry = finalEntries[index]!;
    if (!eligible.has(entry.id)) continue;
    try {
      const result = await bundle(req, entry);
      verifyBundleOutputs(req, result);
      const dependencies = [
        ...new Set([...entry.dependencies, ...result.dependencies]),
      ].sort(compareStrings);
      finalEntries[index] = {
        ...entry,
        bundle: result.bundle,
        chunks: result.chunks,
        dependencies,
        assets: entry.assets,
      };
    } catch (error) {
      failures.push({ entryId: entry.id, phase: "bundle", reason: reasonOf(error) });
      finalEntries[index] = { ...entry, bundle: null, chunks: [] };
    }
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
