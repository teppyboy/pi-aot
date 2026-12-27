# Contributing

Pi AOT is an independent MIT project. Upstream Pi, Bun and historical patches
keep their own licenses; see [docs/licensing.md](docs/licensing.md). Read
[AGENTS.md](AGENTS.md) for ownership boundaries and [README.md](README.md) for
the user-facing install, consent and release contract.

## Contributor commands

Run from the repository root. Python tooling uses the standard library on
Python 3.11 or newer; Rust is locked to `Cargo.lock`.

```sh
git diff --check BASE..HEAD
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
bun test ./adapter
python3 -m unittest discover -s tests -v
```

Run `python3 ci/check.py` to execute the workflow checks with your local
toolchains. It does not install or change the default Rust toolchain.

Focused suites use the same forms, for example
`cargo test --locked route::tests::` or
`python3 -m unittest discover -s tests -p 'test_guides.py' -v`. Every behavior
change starts with a failing test or executable assertion, then the smallest
implementation that makes it pass. If a prerequisite such as a native host or
verified Bun binary is missing, report the check as blocked rather than
skipping it silently.

Use synthetic fixtures only. The fixture harness in
`tests/support.py` builds disposable managed Pi releases from
`tests/fixtures/managed/launcher.sh` and never reads the real user home.
Fixtures under `tests/fixtures/` and `benchmark/fixtures/` require provenance
rows in [docs/licensing.md](docs/licensing.md); a shipped file without
provenance blocks release. Keep personal paths, credentials, sessions, copied
profiles and raw local logs out of tracked files.

## Adapter upgrade workflow

The adapter speaks schema 1 JSON defined by `contracts/v1.json` and implemented
in `adapter/model.ts`. The launcher executes the bundled adapter only during
inspection, preparation and validation, not on the unchanged launch path.

1. For protocol changes, update `contracts/v1.json`, `adapter/model.ts`, the
   Rust model boundary and their round-trip tests together, then bump the
   adapter version recorded in snapshots and keys.
2. Verify the supported Pi version and layout before enabling changes. Keep
   `adapter/stage.ts` limited to supported layouts and required upstream
   assets, including image resize helpers, Codemode worker entrypoints, export
   templates and Photon WASM. Probe a new layout instead of guessing paths.
3. Update the staged loader patch in `adapter/patch.ts` only with verified
   anchors and expected match counts. Reject zero or duplicate anchors, keep
   provenance checks, lazy import dispatch, default exports, module identity,
   ordering and jiti fallback intact. Never edit installed Pi.
4. Recheck compiler capabilities against the verified Bun Canary revision when
   changing flags or worker entrypoints. Keep the native invocation flags,
   three entrypoints and output confinement to the private stage.
5. Cover each behavior change with a synthetic fixture test that fails before
   the change and passes after it. Exercise worker and asset fixtures without
   a build tree, without live provider prompts and without real services.
6. Run the contributor commands. Re-run qualification and both mandatory
   benchmark rounds on each affected target before claiming support; an adapter
   change invalidates prior validation, consent fingerprints and performance
   evidence for affected profiles.

When a fix touches `release/` or packaging, keep the standalone archive flat and
version-matched to the adapter and executable, with its checksum file using
hex, two spaces, filename, and keep npm and standalone artifacts byte-identical
for the launcher and adapter. Packaging changes are not qualification evidence.

## Native qualification preflight

On each target host, use Python 3.11+ and a ZIP digest from the trusted build:

```sh
python3 release/host_check.py <standalone-zip> <trusted-sha256>
python3 release/host_check.py <standalone-zip> <trusted-sha256> --evidence <private-run-dir>
```

The first command checks host, archive layout, digest and executable architecture.
It does not run Pi or qualify a target. The second also validates a completed
`manifest.json` and its referenced files using the release gates. Neither changes
the registry. Use `py -3` instead of `python3` on Windows if needed.

The native benchmark and worker runners currently support Linux x64 only.
Other hosts still need native measurement and worker support. Do not relabel
Linux results, CI matrix checks or a successful interactive launch as evidence.

## Release and publication

Use only the `release-candidate-<commit>` artifact from a successful
`release-gate` job in this repository's trusted push run. It contains the six
ZIPs, checksums, per-target receipts and `native-gate.json`. Individual matrix
artifacts are diagnostic only. Never use a pull request artifact for release.
The gate rejects skipped, cancelled or failed jobs and mismatched archives.
It does not publish, grant qualification or prevent manual GitHub uploads.

CI resolves the official npm `latest` tag once per run. All six runners verify
the same tarball against npm's SHA-512 integrity value. Each uses a disposable
managed layout. It tests the bootstrap with local assets, PATH persistence
(a substitute user registry on Windows), setup, scheduler registration,
the reviewed 25-extension corpus, local RPC and tool execution, Git updates,
rollback, rebuild and uninstall. It also installs the `pi` shim, finds it from
a new shell and checks that removal restores the PATH setting. Unix runners use
a startup file in a synthetic home. Windows runners change the real user `Path`
value and restore it afterwards. This does not test the public download URLs
or the upstream installer. Do not run this destructive suite on a workstation.
The manual candidate workflow only stages synthetic tests.

After the separate qualification and registry review, extract the bundle
outside the checkout and check the exact binary before tagging:

```sh
python3 ci/candidate.py linux-x64 --promote --record <record.json> \
  --archive <bundle>/tested-linux-x64/pi-aot-linux-x64.zip
```

Development tasks do not push, tag, publish, install a service, modify PATH or
run a release. Release candidates come from a clean checkout, pass the privacy,
license and history audits in [docs/publication-audit.md](docs/publication-audit.md),
and require explicit human approval. Acceptance evidence must come from real
hosts with two passing benchmark rounds per target; synthetic tests and
fabricated records never qualify a target. Publish raw failures and misses with
passing claims, never pool different fixture sets, and keep private caches,
profiles and local artifacts out of releases.
