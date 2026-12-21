import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { decode, decodeReply, parse, parseReply } from "./model";
import type { Reply, Request } from "./model";

const corpus = JSON.parse(
  readFileSync(new URL("../contracts/v1.json", import.meta.url), "utf8"),
) as { request: Request; reply: Reply };

function clone<T>(value: T): T {
  return structuredClone(value);
}

function rejectRequest(mutate: (request: any) => void): void {
  const request = clone(corpus.request);
  mutate(request);
  expect(() => parse(request)).toThrow();
}

function rejectReply(mutate: (reply: any) => void): void {
  const reply = clone(corpus.reply);
  mutate(reply);
  expect(() => parseReply(reply)).toThrow();
}

test("reject_v2", () => {
  expect(parse(corpus.request)).toEqual(corpus.request);
  expect(parseReply(corpus.reply)).toEqual(corpus.reply);

  const encodedRequest = new TextEncoder().encode(JSON.stringify(corpus.request));
  const encodedReply = new TextEncoder().encode(JSON.stringify(corpus.reply));
  expect(decode(encodedRequest)).toEqual(corpus.request);
  expect(decode(JSON.stringify(corpus.request))).toEqual(corpus.request);
  expect(decodeReply(encodedReply)).toEqual(corpus.reply);
  expect(parse(corpus.request).agentDir).toBe("/tmp/Pi α");
  expect(parse(corpus.request).entries[0].source).toBe("/tmp/Pi α/x.ts");

  rejectRequest((request) => { request.schema = 2; });
  rejectReply((reply) => { reply.schema = 2; });
  rejectRequest((request) => { request.schema = "1"; });
  rejectRequest((request) => { delete request.schema; });
  rejectReply((reply) => { delete reply.schema; });

  rejectRequest((request) => { request.op = "compile"; });
  rejectRequest((request) => { request.op = null; });
  rejectRequest((request) => { request.profileId = 7; });
  rejectRequest((request) => { request.agentDir = "tmp/Pi α"; });
  rejectRequest((request) => { request.packageRoot = "pkg"; });
  rejectRequest((request) => { request.stageDir = "stage"; });
  rejectRequest((request) => { request.bundleDir = "bundles"; });
  rejectRequest((request) => { request.bunPath = "bun"; });
  rejectRequest((request) => { request.force = "false"; });
  rejectRequest((request) => { delete request.force; });
  rejectRequest((request) => { request.excluded = "x"; });
  rejectRequest((request) => { request.excluded = [1]; });
  rejectRequest((request) => { request.excluded = [null]; });
  rejectRequest((request) => { request.bundleKeys = ["key"]; });
  rejectRequest((request) => { request.bundleKeys = { x: 1 }; });
  rejectRequest((request) => { delete request.bundleKeys; });
  rejectRequest((request) => { request.entries = {}; });
  rejectRequest((request) => { request.entries = [null]; });
  rejectRequest((request) => { delete request.entries; });
  rejectRequest((request) => { request.entries[0].id = 1; });
  rejectRequest((request) => { delete request.entries[0].id; });
  rejectRequest((request) => { request.entries[0].origin = 1; });
  rejectRequest((request) => { request.entries[0].origin = null; });
  rejectRequest((request) => { request.entries[0].source = "Pi α/x.ts"; });
  rejectRequest((request) => { request.entries[0].enabled = "true"; });
  rejectRequest((request) => { request.entries[0].dependencies = "lib.js"; });
  rejectRequest((request) => { request.entries[0].dependencies = ["lib.js"]; });
  rejectRequest((request) => { request.entries[0].dependencies = [1]; });
  rejectRequest((request) => { request.entries[0].assets = "asset.js"; });
  rejectRequest((request) => { request.entries[0].assets = [1]; });
  rejectRequest((request) => { delete request.entries[0].bundle; });
  rejectRequest((request) => { request.entries[0].bundle = 0; });
  rejectRequest((request) => { request.entries[0].chunks = {}; });
  rejectRequest((request) => { request.entries[0].chunks = [null]; });

  rejectReply((reply) => { reply.entries = {}; });
  rejectReply((reply) => { reply.entries = [{ id: "x" }]; });
  rejectReply((reply) => { reply.watchPaths = "path"; });
  rejectReply((reply) => { reply.watchPaths = ["relative/path"]; });
  rejectReply((reply) => { reply.watchPaths = [1]; });
  rejectReply((reply) => { reply.cli = 1; });
  rejectReply((reply) => { reply.cli = "stage/cli.js"; });
  rejectReply((reply) => { delete reply.cli; });
  rejectReply((reply) => { reply.workers = {}; });
  rejectReply((reply) => { reply.workers = [1]; });
  rejectReply((reply) => { reply.assets = "assets"; });
  rejectReply((reply) => { reply.assets = [false]; });
  rejectReply((reply) => { reply.failures = {}; });
  rejectReply((reply) => { reply.failures = [null]; });
  rejectReply((reply) => { reply.failures = [{ entryId: 1, phase: "inspect", reason: "bad" }]; });
  rejectReply((reply) => { reply.failures = [{ entryId: "x", phase: 1, reason: "bad" }]; });
  rejectReply((reply) => { reply.failures = [{ entryId: "x", phase: "inspect" }]; });
  rejectReply((reply) => { reply.failures = [{ entryId: "x", phase: "inspect", reason: null }]; });

  rejectRequest(r => { r.entries.push(r.entries[0]); });
  rejectRequest(r => { r.entries[0].bundle = "relative"; });
  rejectRequest(r => { r.entries[0].origin = ""; });
  rejectReply(r => { r.workers = ["relative"]; });
  rejectReply(r => { r.extra = true; });
  expect(() => parse(null)).toThrow();
  expect(() => parse([])).toThrow();
  expect(() => parseReply("reply")).toThrow();
  expect(() => decode("{")).toThrow();
  expect(() => decode("")).toThrow();
  expect(() => decode(new Uint8Array([0xff]))).toThrow();
  expect(() => decodeReply("{")).toThrow();

  const prepared: Request = {
    ...clone(corpus.request),
    op: "prepare",
    excluded: ["x"],
    force: true,
  };
  expect(parse(prepared)).toEqual(prepared);
  const richReply: Reply = {
    schema: 1,
    entries: clone(corpus.request.entries),
    watchPaths: ["/tmp/Pi α/x.ts"],
    cli: "/tmp/stage/cli.js",
    workers: ["/tmp/stage/worker.ts"],
    assets: ["/tmp/stage/asset.wasm"],
    failures: [{ entryId: null, phase: "inspect", reason: "runtime-only" }],
  };
  expect(parseReply(richReply)).toEqual(richReply);
});
