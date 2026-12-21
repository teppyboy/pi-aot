#!/usr/bin/env node
"use strict";

const { spawnSync } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");

const TARGETS = {
  "linux-x64": { platform: "linux", arch: "x64", package: "pi-aot-linux-x64" },
  "linux-arm64": { platform: "linux", arch: "arm64", package: "pi-aot-linux-arm64" },
  "darwin-x64": { platform: "darwin", arch: "x64", package: "pi-aot-darwin-x64" },
  "darwin-arm64": { platform: "darwin", arch: "arm64", package: "pi-aot-darwin-arm64" },
  "windows-x64": { platform: "win32", arch: "x64", package: "pi-aot-windows-x64" },
  "windows-arm64": { platform: "win32", arch: "arm64", package: "pi-aot-windows-arm64" },
};

const BY_RUNTIME = {};
for (const [target, spec] of Object.entries(TARGETS)) {
  BY_RUNTIME[`${spec.platform}-${spec.arch}`] = { target, ...spec };
}

function selectTarget(platform = process.platform, arch = process.arch) {
  const key = `${platform}-${arch}`;
  if (!Object.prototype.hasOwnProperty.call(BY_RUNTIME, key)) {
    throw new Error(`pi-aot does not support ${key}`);
  }
  return BY_RUNTIME[key];
}

function platformPackage(platform = process.platform, arch = process.arch) {
  return selectTarget(platform, arch).package;
}

function executableName(platform = process.platform) {
  return platform === "win32" ? "pi-aot.exe" : "pi-aot";
}

function resolveExecutable(
  platform = process.platform,
  arch = process.arch,
  resolve = require.resolve,
) {
  const selected = selectTarget(platform, arch);
  const manifest = resolve(`${selected.package}/package.json`);
  const executable = path.join(
    path.dirname(manifest),
    executableName(selected.platform),
  );
  if (!fs.existsSync(executable)) {
    throw new Error(
      `pi-aot platform package ${selected.package} is missing ${path.basename(executable)}`,
    );
  }
  return executable;
}

function main(
  argv = process.argv.slice(2),
  platform = process.platform,
  arch = process.arch,
) {
  const executable = resolveExecutable(platform, arch);
  const result = spawnSync(executable, argv, { stdio: "inherit" });
  if (result.error) throw result.error;
  if (result.signal) {
    process.kill(process.pid, result.signal);
    return 1;
  }
  return result.status === null ? 1 : result.status;
}

module.exports = {
  TARGETS,
  selectTarget,
  platformPackage,
  executableName,
  resolveExecutable,
  main,
};

if (require.main === module) {
  try {
    process.exitCode = main();
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    process.stderr.write(`${message}\n`);
    process.exitCode = 1;
  }
}
