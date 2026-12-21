import { isAbsolute } from "node:path";
import type { Entry } from "./model";

const MARKER = "pi-aot patch v1";

function jsString(value: string): string {
  return JSON.stringify(value)
    .replace(/\u2028/g, "\\u2028")
    .replace(/\u2029/g, "\\u2029");
}

function dispatchTable(entries: Entry[]): string {
  const grouped = new Map<string, Entry[]>();
  for (const entry of entries) {
    const list = grouped.get(entry.source);
    if (list) list.push(entry);
    else grouped.set(entry.source, [entry]);
  }

  const candidates: { source: string; bundle: string }[] = [];
  for (const [source, list] of grouped) {
    if (list.length !== 1) continue;
    const entry = list[0];
    if (!entry.enabled || entry.origin !== "global") continue;
    if (typeof entry.bundle !== "string" || !isAbsolute(source) || !isAbsolute(entry.bundle)) continue;
    if (entry.bundle === source) continue;
    candidates.push({ source, bundle: entry.bundle });
  }

  const bundles = new Map<string, number>();
  for (const candidate of candidates) {
    bundles.set(candidate.bundle, (bundles.get(candidate.bundle) ?? 0) + 1);
  }

  const lines = candidates
    .filter(candidate => bundles.get(candidate.bundle) === 1)
    .map(
      candidate =>
        `    [${jsString(candidate.source)}, () => import(${jsString(candidate.bundle)})],\n`,
    );
  return `const __piAotEmbedded = new Map([\n${lines.join("")}]);`;
}

function replacements(table: string): { anchor: string; replacement: string }[] {
  const injected = `/* ${MARKER} */
${table}
function __piAotOrigin(origins, extensionPath) {
    if (!origins)
        return undefined;
    let value;
    if (origins instanceof Map) {
        value = origins.get(extensionPath);
    }
    else if (typeof origins === "object" && Object.prototype.hasOwnProperty.call(origins, extensionPath)) {
        value = origins[extensionPath];
    }
    if (typeof value === "string")
        return value;
    if (value && typeof value === "object" && !Array.isArray(value) && typeof value.origin === "string")
        return value.origin;
    return undefined;
}
function __piAotEmbeddedFactory(extensionPath, origin) {
    if (origin !== "global")
        return undefined;
    const loader = __piAotEmbedded.get(extensionPath);
    return loader ? loader() : undefined;
}
async function loadExtensionModule(extensionPath, cacheToken, origin) {
    const embedded = __piAotEmbeddedFactory(extensionPath, origin);
    if (embedded) {
        const module = await embedded;
        const factory = module.default;
        if (typeof factory !== "function") {
            return undefined;
        }
        const dispatch = process.env.PI_AOT_BENCH_DISPATCH_FILE;
        if (dispatch) {
            const { appendFileSync } = await import("node:fs");
            appendFileSync(dispatch, JSON.stringify(extensionPath) + "\\n");
        }
        return factory;
    }`;

  return [
    {
      anchor: "async function loadExtensionModule(extensionPath, cacheToken) {",
      replacement: injected,
    },
    {
      anchor: "async function loadExtension(extensionPath, cwd, eventBus, runtime, cacheToken) {",
      replacement:
        "async function loadExtension(extensionPath, cwd, eventBus, runtime, cacheToken, origin) {",
    },
    {
      anchor: "const factory = await loadExtensionModule(resolvedPath, cacheToken);",
      replacement: "const factory = await loadExtensionModule(resolvedPath, cacheToken, origin);",
    },
    {
      anchor:
        "const { extension, error } = await loadExtension(extPath, resolvedCwd, resolvedEventBus, resolvedRuntime, cacheToken);",
      replacement:
        "const origin = __piAotOrigin(origins, extPath);\n        const { extension, error } = await loadExtension(extPath, resolvedCwd, resolvedEventBus, resolvedRuntime, cacheToken, origin);",
    },
    {
      anchor:
        "async function loadExtensionsInternal(paths, cwd, eventBus, runtime, useCache = false) {",
      replacement:
        "async function loadExtensionsInternal(paths, cwd, eventBus, runtime, useCache = false, origins) {",
    },
    {
      anchor: `export async function loadExtensions(paths, cwd, eventBus, runtime) {
    return loadExtensionsInternal(paths, cwd, eventBus, runtime);
}`,
      replacement: `export async function loadExtensions(paths, cwd, eventBus, runtime, origins) {
    return loadExtensionsInternal(paths, cwd, eventBus, runtime, false, origins);
}`,
    },
    {
      anchor: `export async function loadExtensionsCached(paths, cwd, eventBus, runtime) {
    return loadExtensionsInternal(paths, cwd, eventBus, runtime, true);
}`,
      replacement: `export async function loadExtensionsCached(paths, cwd, eventBus, runtime, origins) {
    return loadExtensionsInternal(paths, cwd, eventBus, runtime, true, origins);
}`,
    },
  ];
}

function count(haystack: string, needle: string): number {
  let count = 0;
  let index = haystack.indexOf(needle);
  while (index !== -1) {
    count++;
    index = haystack.indexOf(needle, index + needle.length);
  }
  return count;
}

export function patch(loader: string, entries: Entry[]): string {
  if (loader.includes(MARKER)) {
    throw new Error(`pi-aot patch: loader is already patched (${MARKER})`);
  }
  const edits = replacements(dispatchTable(entries));
  for (const edit of edits) {
    const matches = count(loader, edit.anchor);
    if (matches !== 1) {
      throw new Error(
        `pi-aot patch: anchor matched ${matches} times, expected 1: ${JSON.stringify(edit.anchor)}`,
      );
    }
  }
  let patched = loader;
  for (const edit of edits) {
    patched = patched.replace(edit.anchor, () => edit.replacement);
  }
  return patched;
}
