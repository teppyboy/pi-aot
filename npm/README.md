# pi-aot npm packaging

`release/package.py` builds the standalone archives and npm package archives
from a staged input root. `pack(target, root)` accepts the six target names:
`linux-x64`, `linux-arm64`, `darwin-x64`, `darwin-arm64`, `windows-x64`,
`windows-arm64`.

## Build inputs

The candidate generator must stage these files under `root`:

- `bin/pi-aot`, or `bin/pi-aot.exe` for Windows targets. The executable must
  match the requested target OS and architecture.
- `adapter/main.js`: the Bun-bundled adapter resource.
- `LICENSE`: project license text.
- `THIRD-PARTY-NOTICES.txt`: third-party notices shipped with release builds.
- `VERSION`: package version, or a `Cargo.toml` with `[package] version`.

`npm/main.js`, `npm/package.json`, and `npm/platform-package.json` are the
committed manifest and wrapper templates used by `release/package.py`.

## Outputs

`pack(target, root)` writes deterministic archives and `.sha256` sidecars
(`<hex>  <filename>`) under `root/dist`:

- `pi-aot-<target>.zip`: flat archive containing `pi-aot` (or `pi-aot.exe`),
  `adapter/main.js`, `LICENSE`, and `THIRD-PARTY-NOTICES.txt`. Returns this
  archive path.
- `npm/pi-aot-<version>.tgz`: main package. `optionalDependencies` pins every
  platform package to the same version. The main wrapper selects exactly one
  platform package for the running OS and CPU.
- `npm/pi-aot-<target>-<version>.tgz`: platform package with the same native
  executable, bundled adapter, license, and notices as the standalone archive.

## Install behavior

The npm packages contain no `scripts`, no postinstall network access, and no
automatic shim installation. The `pi-aot` bin wrapper only resolves and spawns
the platform executable. Accelerated `pi` launches use the native Rust shim
installed explicitly by `pi-aot shim install`, keeping the Node wrapper out of
the accelerated timing path.

Publication requires real qualification evidence for each target. Local asset
directories and synthetic packaging fixtures do not qualify a target.
