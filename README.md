# Pi AOT

Pi AOT aims to speed up an existing official Pi installation without modifying it.
**Qualified: Linux x64. Experimental: Linux ARM64, macOS x64/ARM64 and Windows x64/ARM64.**

The [release registry](release/targets.json) pins one
qualified standalone ZIP built from [16c891c](https://github.com/teppyboy/pi-aot/commit/16c891c48ada492878a496567a56f5931b5bb090).
Qualification covers managed Pi 1.10.0, Node 24.14.0 and Bun Canary
`1.5.1-canary.1+00feebc70`. It does not qualify other builds or compiler revisions.
On Linux x64, the optional `pi` command can start the active AOT executable
directly. A small startup check compiled into that executable runs before Pi.
Rust manages generations, updates and fallback. A TypeScript build adapter
stages a disposable copy of Pi and prepares embedded global extensions. The official Pi CLI, settings, extensions, sessions and
package manager stay authoritative. Original pi-aot code is MIT licensed; see
[LICENSE](LICENSE) and [docs/licensing.md](docs/licensing.md).

[GitHub v0.1.0](https://github.com/teppyboy/pi-aot/releases/tag/v0.1.0) provides a ZIP and checksum for each of the six targets. Download the pair for your platform into one directory. Use the installer from the matching source tag. There is no npm release. See [CONTRIBUTING.md](CONTRIBUTING.md) to build and test locally.
For architecture and scope, read the [design](docs/superpowers/specs/2026-12-21-pi-aot-design.md)
and [implementation plan](docs/superpowers/plans/2026-12-21-pi-aot-v1.md).

## Install routes

Release delivery uses the same version-matched Rust executable and TypeScript
resources through npm platform packages and standalone archives. npm installs
select exactly one platform package through optional dependencies, with no
postinstall network access and no automatic shim. Standalone delivery publishes
`pi-aot-<target>.zip` plus `pi-aot-<target>.zip.sha256` for the target names
`linux-x64`, `linux-arm64`, `darwin-x64`, `darwin-arm64`, `windows-x64` and
`windows-arm64`. The checksum file holds the archive digest as lowercase hex,
two spaces, then the archive filename.

The archive is flat:

```
pi-aot-<target>.zip
  pi-aot            (pi-aot.exe on Windows)
  adapter/main.js   (Bun bundled adapter)
  LICENSE
  THIRD-PARTY-NOTICES.txt
```

Use the [Unix installer](install/install.sh) with Python 3.11 or newer, or the
[Windows installer](install/install.ps1) with PowerShell. Both read local assets
and check the archive against its checksum and the trusted release registry
next to the installer tree. Keep the installer and registry from the same trusted
release. A checksum supplied with the archive alone is not sufficient.

For a qualified release, run one of these commands from the release root:

`sh install/install.sh --prefix PREFIX --assets DIR` (Unix) or
`.\install\install.ps1 -Prefix PREFIX -Assets DIR` (Windows).
Use a dedicated prefix. The installer keeps the archive layout in `PREFIX/bin`
and records file hashes for later upgrades. Launching needs neither Python nor
a Rust toolchain.

Add the bin directory reported by the installer to your user PATH manually.
If you want `pi` to use the accelerator, run `pi-aot shim install` and put the
shim directory it prints first on PATH. Neither command edits shell profiles or
the system PATH. The shim refuses to replace a foreign command and leaves the
official Pi executable in place.

With a validated direct-capable generation on Linux x64, the shim is a symlink.
For an unchanged profile, `pi` runs without a Rust parent process. Changes to
watched inputs, a different profile or a package command can send control to
`pi-aot` before Pi starts. `pi-aot run -- <args>` explicitly uses the manager.
Other platforms retain the managed launch path. If the operating system cannot
start the binary, its startup check cannot run either. Use official Pi directly
and run `pi-aot rebuild` to repair the generation.

## Profile setup

An installation becomes accelerated only after explicit per-profile setup.
Run `pi-aot setup --upstream <path>` to select the official Pi executable and
record a profile keyed by the canonical stable official install root and the
effective Pi agent directory. Pi's `--agent-dir` override and
`PI_CODING_AGENT_DIR` select the agent directory; the current project and the
versioned release directory are not identity inputs. Run setup under each
desired profile to enroll multiple profiles. Profiles keep separate state,
consent, caches, active and previous generations, compiler selection, rollback
holds and update results.

Setup performs no elevation, resolves Pi outside shim directories, re-resolves
after official Pi updates, and reports unavailable scheduling with a manual
retry path. Opaque standalone Pi executables and unknown layouts are forwarded
to official Pi with an explanation. Unknown profiles pass straight through to
official Pi without compilation.

## CLI

Management commands act on the selected profile:

- `pi-aot setup --upstream <path>` enrolls or refreshes a profile, installs
  available user integration and performs an initial build.
- `pi-aot status` reports upstream executable and layout, target, compiler,
  holds, pending validation, exclusions and recovery steps.
- `pi-aot rebuild` forces full discovery and hashing, bypasses metadata and
  build caches, and allows interactive validation.
- `pi-aot rollback` swaps to the compatible previous generation or falls back
  to official Pi when the previous generation no longer matches inputs.
- `pi-aot update-bun` stages and validates a compiler update.
- `pi-aot shim install` creates the user shim and prints PATH instructions.
- `pi-aot shim uninstall` removes only the owned shim. It does not edit PATH.
- `pi-aot uninstall` removes only owned integration and profile state.
- `pi-aot daily` is the internal scheduled verb; users invoke the installed
  daily user task, not this verb directly.
- `pi-aot run -- <args>` forwards an arbitrary Pi invocation with argv,
  environment, working directory, stdin, TTY, exit codes and signals preserved.
  Diagnostics go to stderr and a started invocation is never replayed.

`pi install`, `remove`, `uninstall`, `update` and `list` are sent to the
official CLI with all options unchanged. Pi owns update semantics and prompts.
After a mutation, pi-aot inspects actual state even on partial failure,
preserves Pi's exit status, warns when acceleration failed despite package
success, and reconciles shared Pi or global package changes synchronously
before returning. Models-only, help, list and project-only changes start no
native rebuild.

## Trust

Official Pi owns package updates, resource selection, extension trust and
project trust. pi-aot accelerates only global entries discovered with Pi's
resource rules for the effective agent directory; it never scans the invoking
project as a build input and preserves Pi's runtime filtering, ordering,
disabled entries, trust decisions and `-e` behavior. Embedded modules dispatch
only for matching approved global identities, lazily, while ambiguous, project
and command-line entries stay on Pi's unchanged runtime loader. A project
override with the same basename cannot select embedded code.

User caches are private because binaries can embed paths and user code. No
cache is uploaded, and no network work runs on an unchanged launch path. For Bun Canary, pi-aot reads the asset ID and SHA-256 digest from the same
GitHub release response. It downloads by ID and rejects checksum mismatches
and unsafe archive paths before execution. Live provider checks are opt-in; deterministic local fixtures are
the default.

## Consent

Before activating a new or changed enabled global extension graph, pi-aot asks
for explicit permission to probe those entries. The prompt names the affected
entries and warns that the disposable probe profile is not a sandbox: startup
can read or write files, use the network or cause other side effects. The
default answer is no. Consent is available only interactively on the
controlling terminal during `setup` or `rebuild`, never on scheduled or RPC
streams.

Approval is bound to the profile, graph digest, probe key and scope, is
rechecked against fresh observation before probing and activation, and covers
the probe only rather than validation success. A changed symlink after
approval invalidates it. Refusal, missing approval or a noninteractive mode
leaves the candidate pending and uses official Pi for changed inputs; a
compiler-only change may keep a matching validated generation. The daily task
never executes user extensions and uses only trusted fixture smoke checks.

## Recovery

The direct official Pi executable remains the escape route at all times.
`pi-aot status` prints recovery guidance for missing upstream installations,
missing compilers, pending validation and active rollback holds. Failed or
incomplete probes never verify a candidate. An attributed final failure retries
once with affected entries excluded; a second or unlocalized failure uses
official Pi. A live failure reports recovery through official Pi and
runtime-only exclusions without replaying the command. Manual runtime-only
exclusions are recorded per profile and reconsidered when inputs change or on
forced `rebuild`.

Interrupted or half-finished mutations leave a durable dirty marker that the
next launch reconciles. Revalidate a fallback candidate under the same consent
scope before activation. If inspection fails, use official Pi rather than a
stale cache. Reinstall official Pi or pass `--upstream <path>` to `setup` when
the recorded upstream vanished, and run interactive `rebuild` to clear pending
validation or a rollback hold.

## Legacy snapshot isolation

The public source snapshot excludes the original Linux launcher, updater,
systemd units, prototype scripts and personal benchmark results. Those files are read-only references and are never migrated,
overwritten or used as release inputs. The deployed copy on any machine is
independent of this checkout. pi-aot keeps its state in private per-user
locations, never invokes the legacy `manage update --self` flow, and does not
copy personal profiles, sessions, binaries or local notes into releases. See
[docs/publication-audit.md](docs/publication-audit.md).

## Experimental targets

Linux ARM64, macOS x64/ARM64 and Windows x64/ARM64 have user-reported startup
success, not native qualification or verified speedups. They retain managed
launch. Use the experimental ZIP and its matching .sha256 sidecar from the
release. Replace HEX below with the digest from the trusted release notes.
The original v0.1.0 tag predates the experimental uploads; its installer
requires this explicit digest. The Windows builds include a stable Rust
metadata fix and rehash watched inputs instead of relying on file IDs.

```sh
sh install/install.sh --prefix PREFIX --assets DIR --experimental --sha256 HEX
```

```powershell
.\install\install.ps1 -Prefix PREFIX -Assets DIR -Experimental -Sha256 HEX
```

Experimental opt-in cannot override a registry pin.

## Unsupported targets

All targets require the
readable managed Node layout of official Pi 1.10.0. Alternate libc, CPU variants,
other Pi versions and opaque standalone Pi layouts remain unsupported.

## Uninstall

`pi-aot uninstall` removes only owned integration and private profile state for
the selected profile. It leaves official Pi, its settings, extensions and
sessions untouched. Run `pi-aot shim uninstall` before moving the launcher:
the shim records its absolute path, and a different launcher will leave it in
place. Remove the shim directory from your PATH manually if you added it solely
for the shim. Removing the last registered profile removes the shared daily task
and owned shim; shared integration stays until then. Removing the pi-aot
launcher package remains the job of its original installer.

## Release gates

Release requires privacy, license and history audits with explicit human
review, clean synthetic fixtures with recorded provenance, and a qualification
record per target. Real host tests must cover compiler availability, launch,
workers, updates, locking, rollback and uninstall before a target claims
acceleration. Performance is a gate for every advertised accelerated target: in
each of two independent rounds on the same documented public extension-heavy
fixture, at least ten interleaved randomized measured launches per variant
after warmups, matching Pi, profile, tools, commands, Bun revision and startup
mechanism, median launch-to-RPC `get_state` including freshness checks must
be strictly lower than both official Node and core-only Bun AOT. Retain
outliers; failures or registration parity mismatches invalidate the claim.
Report build time and launcher overhead separately, and publish both rounds
including misses. No real services, live provider prompts or private data are
used during release validation. See [SECURITY.md](SECURITY.md) and
[CONTRIBUTING.md](CONTRIBUTING.md).
