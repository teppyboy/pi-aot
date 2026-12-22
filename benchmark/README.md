# Pi AOT benchmark runner

`benchmark/run.py` runs the two-round warm benchmark gate described in the
approved design. Use a fresh private run directory and two distinct seeds.
Exit status `0` means both warm rounds passed the selected gate. Status `1`
means a prerequisite, measurement, schema or gate failed. Status `2` means
invalid arguments. Neither mode creates a qualification record.

## Native Linux x64 run

On a disposable Linux x64 host, supply the immutable candidate and its
prerequisites in a private JSON file. Leave `PI_AOT_BENCH_CONFIG` unset.

```
python3 benchmark/run.py --root <private-run-dir> --seeds 173 941 --native <config.json>
```

Use six string fields. Supply absolute paths for `archive` (standalone
candidate ZIP built from this checkout), `node` (trusted Node executable),
`upstream` (disposable managed Pi root matching the CI run containing `current-version`
and `releases/`) and `compiler` (Bun Canary executable). Set `sha256` to the trusted
archive digest and `compilerSha256` to the trusted compiler digest, each as
64 lowercase hexadecimal characters. Never point this run at a live install
or profile. Missing prerequisites block the run without falling back to
configured commands. Setup requires a controlling terminal for interactive
probe consent. A declined or incomplete probe blocks activation. The runner
provides an isolated child search path for Node and Pi only. It does not
change the invoking shell or install a service.

After setup the runner checks the active manifest's compiler, direct adapter
version, bundle selection and executable checksum. It runs `pi-aot shim install`
in each disposable AOT environment and launches `state/bin/pi` directly. The
link must resolve to the prepared binary. The launcher fields identify the
shared management tool, not a process included in the warm measurement.

After readiness and PSS capture the sampler checks the registration writer PID
against the spawned PID and hashes `/proc/<pid>/exe` after matching its inode.
A bootstrap fallback marker or Rust launch record invalidates the sample, as
does a mismatch between actual factory dispatch and the prepared bundle set.
The pinned profile contains three package entries, two loose extensions and
20 generated global metric extensions. Every variant must register all 25 tools
and commands; embedded AOT must dispatch all 25 factories and core AOT none.
Use fresh roots for both rounds. Five-entry results have different fixture and
profile hashes and cannot qualify this corpus.

Each round gets a fresh `native-` ID followed by 32 random lowercase hex
digits. Successful rows add a `native` object to `benchmark.gate.FIELDS`:

- `nodeSha256`, `launcherSha256` and `compilerSha256` identify the binaries.
- `executableSha256` identifies the executable selected for that sample.
  For Node it equals `nodeSha256`. For AOT it identifies the selected build,
  distinct from the archive digest.
- `tools`, `commands`, `embedded` and `dispatched` are lists of observed names
  or paths.

`benchmark.gate.evaluate` checks native evidence. Changing a contract run ID
cannot turn synthetic timings into native evidence. A passing benchmark alone
cannot qualify a target.

## Contract-only run

Use `run(root: Path, seeds: tuple[int, int])` or the CLI without `--native`:

```
python3 benchmark/run.py --root <private-run-dir> --seeds 173 941
```

This mode uses `benchmark.gate.evaluate_contract`. Use only isolated fixtures
and deterministic local providers. The corpus under `benchmark/fixtures/` is materialized
through `benchmark.fixture.materialize(root)`, whose returned SHA-256 content
digest becomes `fixtureHash`. Contract runs never support a performance or
qualification claim.

### Contract variants and prerequisites

With `PI_AOT_BENCH_CONFIG` set to a JSON file, `build_variants` prepares
isolated `node`, `core-aot` and `embedded-aot` variants for each fresh round.
Each variant receives private `home`, XDG config/data/state/cache, `tmp` and
`work` directories and a complete, unmerged environment. Missing prerequisites
fail the run as BLOCKED rather than skipping a variant.

The configuration is a JSON object with these required top-level fields:
`target`, `pi`, `bun`, `adapter`, `artifact` (the standalone archive SHA-256),
`launcher` (the shared native launcher path), `compiler` (the shared compiler
identity), `profileHash`, and `variants` containing exactly `node`, `core-aot` and
`embedded-aot`. Each variant supplies `command` (argv list), `env` (complete
string map), optional `binary`, `cwd`, `timeoutMs`, `pssDelaySeconds`,
`prepare` (ordered argv lists executed in the isolated work directory),
`profileHash`, `compiler` and `artifact`. Configured `registrationHash` values are ignored.

The core-aot variant records `runtime-exclusions.json` in its private directory
listing the canonical absolute entry paths in the copied agent tree, and exposes its
path as `PI_AOT_BENCH_RUNTIME_EXCLUSIONS_FILE`. Core-aot must use the same
`launcher` and `compiler` as embedded-aot. Each accelerated sample requires a fresh `PI_AOT_BENCH_LAUNCH_FILE` with
`mode` set to `aot`, the selected executable SHA-256 in `artifact` and exactly
the expected `embedded` paths (none for core, all for embedded). A successful
RPC response alone cannot prove acceleration.

The fixture records `getAllTools()` names at session start in a private file.
After readiness and PSS capture the sampler requests `get_commands` and hashes
the observed ordered tool and command names. Missing fixture names fail the
sample. Every variant’s identity fields
(`profileHash`, `registrationHash`) must match across variants for the parity
gate to pass. The embedded-aot `artifact` gate field is forced to the standalone
archive SHA-256, distinct from the selected executable digest. Synthetic
`contract-` run IDs are rejected by the release gate even if both rounds win.

## Rounds and rows

Each seed is one independent round with a fresh `round-<n>` root and a fresh
materialized fixture. Every round records:

- one discarded warmup per variant, tagged `warmup: true`, before the blocks;
- ten blocks, each launching one randomized ordering of the three variants;
- all rows in `raw.jsonl` before gate evaluation or report rendering.

Contract rows use exactly `benchmark.gate.FIELDS`. Each launch writes a
per-sample `measure.json` following `benchmark/measure.py` with metadata limited
to the non-measured gate fields and a complete environment; the runner calls
`benchmark.measure.sample(variant, "warm", root)`. Raw rows are preserved even
when a measurement fails or the gate fails. Rows that fail schema validation
are not passed to `benchmark.report.render`; schema-valid rows are rendered to
`charts.html` on both pass and failure. A parity loss fails the run even when
embedded-aot is faster than both baselines.

Unavailable PSS metrics stay null in the row, are shown as report misses, and
are flagged in `diagnostics.jsonl` plus stderr. When Linux PSS is unavailable
because the RPC reply arrived at or after `pssDelaySeconds`, the diagnostic
reason is `late PSS unavailable on slow RPC`; it is not replaced with a guessed
value and does not become a fabricated gate error.

## Cold and cache scenarios

The gate rounds above measure only the warm, warm-filesystem scenario with
warmups discarded and outliers retained. Do not pool them with other phases:

- Cold runs use a separate documented run root and explicit cache conditions.
  Never drop system caches on shared machines; record the cold phase and the
  conditions with the rows.
- Cache and build scenarios are reported separately from warm launches:
  `full-build` (forced native rebuild), `js-cache` (rebuild reusing prebundled
  JavaScript), `binary-hit` (validated artifact reuse), and `launch-overhead`
  (direct Node versus launcher cost). Build time and launcher overhead are
  never folded into the warm median.
- The two AOT variants share the launcher and compiler; direct official Node is
  reported separately. Rows from different fixtures or phases are never pooled.
