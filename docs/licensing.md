# Licensing

Pi AOT is an independent project. Its original code is released under the MIT
License in `LICENSE`. Third-party software, upstream projects, and historical
artifacts keep their own licenses and are never relicensed by this repository.

## Original project code

The Rust launcher, TypeScript adapters, Python release and test tooling,
contracts, documentation, and original synthetic fixtures are Copyright (c)
2026 pi-aot contributors and licensed under MIT. The `LICENSE` file is the
complete text for that original code.

## Third-party notices

- Pi (`@earendil-works/pi-coding-agent` and related packages) is official
  upstream software. It is not vendored, forked, or relicensed here. Pi
  binaries and package sources remain under their upstream license and notices
  when installed by the user.
- Bun is official upstream software. Its compiler is not redistributed in this
  repository and is not relicensed here. Any redistributed Bun artifact keeps
  Bun's upstream license and notices.
- Historical patches and benchmark artifacts, including `opencode-aot.patch`
  and the recorded prototype data, are not relicensed. They stay under their
  original terms and are excluded from release exports unless explicitly
  cleared with provenance.
- Names and interfaces of Pi and Bun are referenced only to preserve
  compatibility. Referencing them grants no license to relicense their code.

## Fixture provenance inventory

Every file under `benchmark/fixtures/` or `tests/fixtures/` that ships in a
release must appear below with its origin, license, and provenance evidence.
A shipped file without a row blocks release. Original rows describe code
authored for pi-aot. Third-party rows must name their source and a
redistributable license; missing or placeholder provenance fails closed.
The original benchmark fixtures use the MIT license in `benchmark/fixtures/LICENSE`.

| Path | Origin | License | Evidence |
| --- | --- | --- | --- |
| `benchmark/fixtures/LICENSE` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/README.md` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/manifest.json` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/provenance.json` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/registration.json` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/tree/agent/extensions/loose-delta.ts` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/tree/agent/extensions/loose-epsilon.ts` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/tree/agent/packages/git-beta/extensions/index.ts` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/tree/agent/packages/git-beta/package.json` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/tree/agent/packages/git-beta/prompts/beta.md` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/tree/agent/packages/git-beta/themes/beta.json` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/tree/agent/packages/local-gamma/extensions/index.ts` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/tree/agent/packages/local-gamma/package.json` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/tree/agent/packages/local-gamma/resources/notes.txt` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/tree/agent/packages/local-gamma/themes/gamma.json` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/tree/agent/packages/npm-alpha/extensions/index.ts` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/tree/agent/packages/npm-alpha/package.json` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/tree/agent/packages/npm-alpha/prompts/review.md` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/tree/agent/packages/npm-alpha/themes/alpha.json` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/tree/agent/provider/provider.py` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `benchmark/fixtures/tree/agent/metrics/latency.json` | original | MIT | Synthetic metric data authored for the pi-aot extension corpus. |
| `benchmark/fixtures/tree/agent/metrics/memory.json` | original | MIT | Synthetic metric data authored for the pi-aot extension corpus. |
| `benchmark/fixtures/tree/agent/metrics/queue.json` | original | MIT | Synthetic metric data authored for the pi-aot extension corpus. |
| `benchmark/fixtures/tree/agent/metrics/report.ts` | original | MIT | Synthetic report helper authored for the pi-aot extension corpus. |
| `benchmark/fixtures/tree/agent/metrics/traffic.json` | original | MIT | Synthetic metric data authored for the pi-aot extension corpus. |
| `benchmark/fixtures/tree/agent/models.json` | original | MIT | Synthetic loopback model for prompt-free RPC startup. |
| `benchmark/fixtures/tree/agent/settings.json` | original | MIT | Synthetic corpus, see `benchmark/fixtures/provenance.json`. |
| `tests/fixtures/bun/bun` | original | MIT | Synthetic fake Bun CLI authored for pi-aot tests. |
| `tests/fixtures/deps/ext-a/index.js` | original | MIT | Synthetic dependency fixture authored for pi-aot tests. |
| `tests/fixtures/deps/ext-a/node_modules/shared/index.js` | original | MIT | Synthetic dependency fixture authored for pi-aot tests. |
| `tests/fixtures/deps/ext-a/node_modules/shared/package.json` | original | MIT | Synthetic dependency fixture authored for pi-aot tests. |
| `tests/fixtures/deps/ext-a/package.json` | original | MIT | Synthetic dependency fixture authored for pi-aot tests. |
| `tests/fixtures/deps/ext-b/index.js` | original | MIT | Synthetic dependency fixture authored for pi-aot tests. |
| `tests/fixtures/deps/ext-b/node_modules/shared/index.js` | original | MIT | Synthetic dependency fixture authored for pi-aot tests. |
| `tests/fixtures/deps/ext-b/node_modules/shared/package.json` | original | MIT | Synthetic dependency fixture authored for pi-aot tests. |
| `tests/fixtures/deps/ext-b/package.json` | original | MIT | Synthetic dependency fixture authored for pi-aot tests. |
| `tests/fixtures/deps/hoisted/shared/index.js` | original | MIT | Synthetic dependency fixture authored for pi-aot tests. |
| `tests/fixtures/deps/hoisted/shared/package.json` | original | MIT | Synthetic dependency fixture authored for pi-aot tests. |
| `tests/fixtures/export-html/template.css` | original | MIT | Synthetic export template fixture authored for pi-aot tests. |
| `tests/fixtures/export-html/template.html` | original | MIT | Synthetic export template fixture authored for pi-aot tests. |
| `tests/fixtures/export-html/template.js` | original | MIT | Synthetic export template fixture authored for pi-aot tests. |
| `tests/fixtures/export-html/vendor/highlight.min.js` | original | MIT | Synthetic vendor placeholder authored for pi-aot tests. |
| `tests/fixtures/export-html/vendor/marked-cjk-friendly.min.js` | original | MIT | Synthetic vendor placeholder authored for pi-aot tests. |
| `tests/fixtures/export-html/vendor/marked.min.js` | original | MIT | Synthetic vendor placeholder authored for pi-aot tests. |
| `tests/fixtures/extensions/cli-sentinel.ts` | original | MIT | Synthetic sentinel extension authored for pi-aot tests. |
| `tests/fixtures/extensions/global-sentinel.ts` | original | MIT | Synthetic sentinel extension authored for pi-aot tests. |
| `tests/fixtures/extensions/project-sentinel.ts` | original | MIT | Synthetic sentinel extension authored for pi-aot tests. |
| `tests/fixtures/managed/echo-pi.sh` | original | MIT | Synthetic managed Pi command authored for pi-aot tests. |
| `tests/fixtures/managed/launcher.sh` | original | MIT | Synthetic managed launcher authored for pi-aot tests. |
| `tests/fixtures/rpc/provider.py` | original | MIT | Synthetic RPC provider authored for pi-aot tests. |
| `tests/fixtures/tty/mock_tty.py` | original | MIT | Synthetic TTY fixture authored for pi-aot tests. |
| `tests/fixtures/workers/dist/extensions/codemode/quickjs.txt` | original | MIT | Synthetic text placeholder authored for pi-aot tests. |
| `tests/fixtures/workers/dist/extensions/codemode/worker.js` | original | MIT | Synthetic worker fixture authored for pi-aot tests. |
| `tests/fixtures/workers/dist/utils/exif-orientation.js` | original | MIT | Synthetic worker fixture authored for pi-aot tests. |
| `tests/fixtures/workers/dist/utils/image-resize-core.js` | original | MIT | Synthetic worker fixture authored for pi-aot tests. |
| `tests/fixtures/workers/dist/utils/image-resize-worker.js` | original | MIT | Synthetic worker fixture authored for pi-aot tests. |
| `tests/fixtures/workers/dist/utils/photon.js` | original | MIT | Synthetic worker fixture authored for pi-aot tests. |
| `tests/fixtures/workers/dist/utils/photon_rs_bg.txt` | original | MIT | Synthetic wasm placeholder authored for pi-aot tests. |

## Dependency license report

The following direct dependency versions come from `Cargo.lock`. Their licenses are
permissive and compatible with distribution under MIT; each crates.io package
ships its own license text, which must accompany any binary release alongside
the Pi AOT MIT notice.

| Crate | Version | Declared license |
| --- | --- | --- |
| clap | 4.6.10 | MIT OR Apache-2.0 |
| cliclack | 0.5.8 | MIT |
| console | 0.16.8 | MIT |
| textwrap | 0.16.4 | MIT |
| fs2 | 0.4.3 | MIT OR Apache-2.0 |
| sha2 | 0.10.9 | MIT OR Apache-2.0 |
| tempfile | 3.27.0 | MIT OR Apache-2.0 |
| serde | 1.0.230 | MIT OR Apache-2.0 |
| serde_json | 1.0.157 | MIT OR Apache-2.0 |
| ureq | 3.6.0 | MIT OR Apache-2.0 |
| zip | 9.10.0 | MIT |
| libc | 0.2.192 | MIT OR Apache-2.0 |
| windows-sys | 0.61.2 | MIT OR Apache-2.0 |

Transitive crates are pinned in `Cargo.lock` and keep their upstream licenses.
The release build must collect their license notices from cargo metadata; this
repository does not relicense any crate. Python tooling uses only the standard
library. Bun is an external compiler and is not linked into the Rust launcher.
README.md and local historical artifacts are not dependency inputs.
