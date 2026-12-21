import { isAbsolute } from "node:path";

export type Op = "inspect" | "prepare";

export interface Entry {
  id: string;
  origin: string;
  source: string;
  enabled: boolean;
  dependencies: string[];
  assets: string[];
  bundle: string | null;
  chunks: string[];
}

export interface Request {
  schema: 1;
  op: Op;
  profileId: string;
  agentDir: string;
  packageRoot: string;
  stageDir: string;
  bundleDir: string;
  bunPath: string;
  entries: Entry[];
  bundleKeys: Record<string, string>;
  excluded: string[];
  force: boolean;
}

export interface Failure {
  entryId: string | null;
  phase: string;
  reason: string;
}

export interface Reply {
  schema: 1;
  entries: Entry[];
  watchPaths: string[];
  cli: string | null;
  workers: string[];
  assets: string[];
  failures: Failure[];
}

function invalid(label: string, expected: string): never {
  throw new Error(`pi-aot model: ${label} must be ${expected}`);
}

function record(value: unknown, label: string): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    invalid(label, "an object");
  }
  return value as Record<string, unknown>;
}

function text(value: unknown, label: string): string {
  if (typeof value !== "string" || !value) invalid(label, "a nonempty string");
  return value;
}

function bool(value: unknown, label: string): boolean {
  if (typeof value !== "boolean") invalid(label, "a boolean");
  return value;
}

function textArray(value: unknown, label: string): string[] {
  if (!Array.isArray(value)) invalid(label, "an array");
  return value.map((item, index) => text(item, `${label}[${index}]`));
}

function exact<T extends object>(input: object, parsed: T): T {
  if (Object.keys(input).some(key => !Object.hasOwn(parsed, key))) {
    invalid("object fields", "known schema 1 fields");
  }
  return parsed;
}

function path(value: unknown, label: string): string {
  const result = text(value, label);
  if (!isAbsolute(result)) invalid(label, "an absolute path");
  return result;
}

function pathArray(value: unknown, label: string): string[] {
  if (!Array.isArray(value)) invalid(label, "an array");
  return value.map((item, index) => path(item, `${label}[${index}]`));
}

function stringMap(value: unknown, label: string): Record<string, string> {
  const object = record(value, label);
  return Object.fromEntries(
    Object.entries(object).map(([key, item]) => [
      text(key, label),
      text(item, `${label}.${key}`),
    ]),
  );
}

function schema(value: unknown): 1 {
  if (value !== 1) invalid("schema", "1");
  return 1;
}

function operation(value: unknown): Op {
  if (value !== "inspect" && value !== "prepare") {
    invalid("request.op", "inspect or prepare");
  }
  return value;
}

function entry(value: unknown, label: string): Entry {
  const object = record(value, label);
  return exact(object, {
    id: text(object.id, `${label}.id`),
    origin: text(object.origin, `${label}.origin`),
    source: path(object.source, `${label}.source`),
    enabled: bool(object.enabled, `${label}.enabled`),
    dependencies: pathArray(object.dependencies, `${label}.dependencies`),
    assets: pathArray(object.assets, `${label}.assets`),
    bundle:
      object.bundle === null ? null : path(object.bundle, `${label}.bundle`),
    chunks: pathArray(object.chunks, `${label}.chunks`),
  });
}

function entryArray(value: unknown, label: string): Entry[] {
  if (!Array.isArray(value)) invalid(label, "an array");
  const entries = value.map((item, index) => entry(item, `${label}[${index}]`));
  if (new Set(entries.map(e => e.id)).size !== entries.length) invalid(label, "unique entries");
  return entries;
}

function failure(value: unknown, label: string): Failure {
  const object = record(value, label);
  return exact(object, {
    entryId:
      object.entryId === null
        ? null
        : text(object.entryId, `${label}.entryId`),
    phase: text(object.phase, `${label}.phase`),
    reason: text(object.reason, `${label}.reason`),
  });
}

function failureArray(value: unknown, label: string): Failure[] {
  if (!Array.isArray(value)) invalid(label, "an array");
  return value.map((item, index) => failure(item, `${label}[${index}]`));
}

export function parse(value: unknown): Request {
  const object = record(value, "request");
  return exact(object, {
    schema: schema(object.schema),
    op: operation(object.op),
    profileId: text(object.profileId, "request.profileId"),
    agentDir: path(object.agentDir, "request.agentDir"),
    packageRoot: path(object.packageRoot, "request.packageRoot"),
    stageDir: path(object.stageDir, "request.stageDir"),
    bundleDir: path(object.bundleDir, "request.bundleDir"),
    bunPath: path(object.bunPath, "request.bunPath"),
    entries: entryArray(object.entries, "request.entries"),
    bundleKeys: stringMap(object.bundleKeys, "request.bundleKeys"),
    excluded: textArray(object.excluded, "request.excluded"),
    force: bool(object.force, "request.force"),
  });
}

export function parseReply(value: unknown): Reply {
  const object = record(value, "reply");
  return exact(object, {
    schema: schema(object.schema),
    entries: entryArray(object.entries, "reply.entries"),
    watchPaths: pathArray(object.watchPaths, "reply.watchPaths"),
    cli:
      object.cli === null ? null : path(object.cli, "reply.cli"),
    workers: pathArray(object.workers, "reply.workers"),
    assets: pathArray(object.assets, "reply.assets"),
    failures: failureArray(object.failures, "reply.failures"),
  });
}

function decodeText(input: Uint8Array | ArrayBuffer | string): string {
  if (typeof input === "string") return input;
  if (input instanceof Uint8Array || input instanceof ArrayBuffer) {
    return new TextDecoder("utf-8", { fatal: true }).decode(input);
  }
  throw new Error("pi-aot model: input must be UTF-8 JSON bytes or a string");
}

function decodeAs<T>(
  input: Uint8Array | ArrayBuffer | string,
  convert: (value: unknown) => T,
): T {
  const raw = decodeText(input);
  let value: unknown;
  try {
    value = JSON.parse(raw);
  } catch {
    throw new Error("pi-aot model: invalid JSON");
  }
  return convert(value);
}

export function decode(input: Uint8Array | ArrayBuffer | string): Request {
  return decodeAs(input, parse);
}

export function decodeReply(input: Uint8Array | ArrayBuffer | string): Reply {
  return decodeAs(input, parseReply);
}
