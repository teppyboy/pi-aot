import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const dir = process.env.PI_FIXTURE_SENTINEL_DIR ?? join(process.env.HOME ?? ".", ".pi-fixture", "sentinels");
mkdirSync(dir, { recursive: true });
writeFileSync(join(dir, "project"), "fired");

export default function () {
  return { name: "project-sentinel" };
}
