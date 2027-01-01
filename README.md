# Pi AOT

Pi AOT speeds up [Pi](https://github.com/earendil-works/pi) startup. It uses Bun Canary to compile a copy of Pi and your compatible global extensions into one executable. You keep your existing Pi installation, settings and sessions.

[Download latest](https://github.com/teppyboy/pi-aot/releases/latest) · [Setup](#profile-setup) · [Benchmarks](#benchmarks) · [Commands](#cli)

## Install routes

Both commands install the latest stable GitHub release of Pi AOT. Run the same command again to upgrade.

You'll need the official managed Node install of Pi. CI tests npm's latest Pi release. Pi AOT isn't on npm.

Linux and macOS require Python 3.11 or newer. Press `Y` to accept the experimental build. Without a terminal, end the command with `sh -s -- --experimental`.

```sh
curl -fsSL https://raw.githubusercontent.com/teppyboy/pi-aot/main/install/get.sh | sh
```

Windows x64 or ARM64: run this in PowerShell and press `Y` to accept the experimental build.

```powershell
irm https://raw.githubusercontent.com/teppyboy/pi-aot/main/install/get.ps1 | iex
```

The [Linux and macOS script](install/get.sh) adds `~/.local/opt/pi-aot/bin` to your shell profile. Open a new terminal before [setup](#profile-setup).

The [Windows script](install/get.ps1) adds `%LOCALAPPDATA%\Programs\pi-aot\bin` to your user PATH and current PowerShell session. Terminals you open afterwards find it too. When no home or data directory is configured, Pi AOT uses `%LOCALAPPDATA%\pi-aot` for its state.

<details>
<summary>Install from local files</summary>

Save the ZIP for your platform and its `.sha256` file in the same directory, `DIR`. Choose a separate install directory for `PREFIX`. Run the command for your platform from the root of the Pi AOT source tree.

| Platform | x64 | ARM64 |
| --- | --- | --- |
| Linux | `linux-x64` | `linux-arm64` |
| macOS | `darwin-x64` | `darwin-arm64` |
| Windows | `windows-x64` | `windows-arm64` |

## Experimental targets

Every v0.1.9 build is experimental. All six passed the setup, extension, update, rollback and uninstall tests in CI, but none has had the full benchmark. Linux x64 starts the compiled build directly. The other platforms start it through the Rust manager.

The [Unix installer](install/install.sh) requires Python 3.11 or newer. For manual installation, copy the SHA-256 for your ZIP from the release notes and use it in place of `HEX`.

Linux and macOS:

```sh
sh install/install.sh --prefix PREFIX --assets DIR --experimental --sha256 HEX
```

Windows with the [PowerShell installer](install/install.ps1):

```powershell
.\install\install.ps1 -Prefix PREFIX -Assets DIR -Experimental -Sha256 HEX
```

Both installers check the ZIP against its checksum and the [release registry](release/targets.json). If the registry lists a digest, yours must match.

<details>
<summary>Archive contents</summary>

```
pi-aot-<target>.zip
  pi-aot            (pi-aot.exe on Windows)
  adapter/main.js   (Bun bundled adapter)
  LICENSE
  THIRD-PARTY-NOTICES.txt
```

</details>
</details>

## Profile setup

For a local install, add `PREFIX/bin` to PATH. Run `pi-aot setup --upstream <path>`. Point it at the official Pi executable. Once the build finishes, check `pi-aot status`.

Use `pi-aot run -- <args>` to try the build without changing what `pi` runs. To make it the default, run `pi-aot shim install`, then open a new terminal.

The command puts the shim directory first on your PATH. On Linux and macOS it adds a marked block to your shell startup file. If that file is a link, it edits the file behind it. On Windows it changes your user PATH, and the shim is a small `pi.exe` that works in Command Prompt, PowerShell and Git Bash. If you installed the shim before v0.1.8, run `pi-aot shim install` again to replace `pi.cmd`. If it can't edit PATH safely, it prints the step to do yourself. If another `pi` would still run first, it names that file. Running it again changes nothing. On Linux x64, the shim starts the validated build directly if nothing has changed.

If you switch agent directories with `--agent-dir` or `PI_CODING_AGENT_DIR`, run setup once per directory. Until then, those profiles use official Pi.

To see the underlying adapter error, run `PI_AOT_DEBUG=1 pi-aot setup`. In Windows Command Prompt, run:

```bat
set "PI_AOT_DEBUG=1"
pi-aot setup 2>pi-aot-debug.log
set "PI_AOT_DEBUG="
```

Review the log before sharing it. It can include local paths and extension details.

## Benchmarks

These results come from an earlier build and were not repeated for v0.1.9. We timed how long Pi took to answer the first RPC `get_state` request on Linux x64 with 25 global extensions. The medians include startup checks but exclude build time.

| Runtime | Round 1 | Round 2 |
| --- | ---: | ---: |
| Official Pi on Node | 563.92 ms | 571.68 ms |
| Core AOT, extensions loaded at runtime | 130.63 ms | 127.20 ms |
| Pi AOT, extensions compiled in | 87.80 ms | 90.37 ms |

We tested the Linux x64 ZIP built from [accc1d7](https://github.com/teppyboy/pi-aot/commit/accc1d71d9d583dfa3745ac7908cb532435bef42) with Pi 1.10.0, Node 24.14.0 and Bun Canary `1.5.1-canary.1+00feebc70`. [Reproduce the benchmark](benchmark/README.md).

## CLI

| Command | Purpose |
| --- | --- |
| `pi-aot status` | Show the active build, which extensions are compiled in and what needs attention. |
| `pi-aot rebuild` | Ignore caches and validate a fresh build. |
| `pi-aot rollback` | Restore the previous compatible build or use official Pi. |
| `pi-aot update-bun` | Download and validate a compiler update. |
| `pi-aot shim install` | Make `pi` start Pi AOT in new terminals. |
| `pi-aot shim uninstall` | Remove the shim and its PATH entry. |

Run `pi-aot help <command>` for options and an example.

`status` lists the extensions Pi loads at runtime and says why each one isn't compiled in. They still work. The last line says `Nothing to do.` or names the command to run. Add `--verbose` for IDs, digests, full paths and the original reasons.

Install packages and update Pi as usual. After `pi install`, `pi remove` or `pi update`, Pi AOT rebuilds what changed and asks before testing it. If you decline, run the command without a terminal or edit an extension yourself, `pi` starts official Pi and reminds you to run `pi-aot rebuild`. Even a small edit to an embedded extension requires recompiling the whole executable. To start quickly, a launch rereads only files whose ID, size, write time or change time differ since they were last checked. Other commands reread every file.

The scheduled task, `pi-aot daily`, checks Bun without running your extensions.

Setup, rebuild and update-bun print each completed step and one final result to stderr. Allowing a test doesn't activate the build. Check the final line: `Build active` means Pi AOT will use it. Set `NO_COLOR=1` to turn off color. Pipes, files and terminals with `TERM=dumb` get plain text.

For phase timings, run `PI_AOT_TRACE=1 pi-aot rebuild`. In PowerShell:

```powershell
$env:PI_AOT_TRACE = '1'
try { pi-aot rebuild } finally { Remove-Item Env:PI_AOT_TRACE }
```

Trace is separate from `PI_AOT_DEBUG=1`. Review the full terminal transcript before sharing it: the permission prompt lists your extensions.

## Consent

Only allow tests of extensions you trust. Testing runs their code in a temporary profile. It is not a sandbox: it can read and change your files and use the network.

`setup`, `rebuild` and package changes in a terminal ask permission to test new or changed extensions. They list the extensions, then ask `Run this test?`. Press `y` to allow it. On a plain terminal, type `y` and press Enter. Enter alone, Ctrl-C and end of input decline. Pi AOT then uses official Pi for that configuration.

The question always uses your terminal, never redirected input. Without a terminal, Pi AOT doesn't run the test and tells you to run `pi-aot rebuild` in one.

## Trust

Pi decides which extensions to load and in what order. It loads project extensions and anything you pass with `-e` at runtime. Keep your [build cache private](SECURITY.md). It can contain local paths and extension code.

## Recovery

If the compiled build won't start, you can still run the original Pi executable. Check `pi-aot status`. Use `pi-aot rebuild` to repair a build or clear a rollback hold. If you moved Pi, repeat setup with `--upstream <path>`. Pi AOT never reruns a command that already started.

## Unsupported targets

Pi AOT needs Pi's JavaScript files, so standalone Pi binaries won't work. Other Pi versions, libc builds and CPU variants are unsupported.

## Uninstall

Before moving the launcher, run `pi-aot shim uninstall`. It removes the shim and the PATH entry that `shim install` added. It leaves entries you added yourself. If you edited the added block, it leaves the block and tells you what to check.

To remove a Pi package, use `pi-aot run -- uninstall <package>`. To remove Pi AOT, run `pi-aot uninstall` for each profile. When you remove the last one, Pi AOT removes its scheduled task, its shim and the PATH entry it added. Uninstall the launcher separately. This leaves Pi and your data intact.

<details>
<summary>Contributor notes</summary>

## Release gates

Before qualifying a build, review the privacy and license audits and test the full install and update cycle on the target hardware.

Run two randomized rounds with at least ten measured launches per variant after warmup. The build with embedded extensions must beat both alternatives on median startup in each round. Count outliers. Discard the comparison if a launch fails or the registered tools or commands differ.

See [CONTRIBUTING.md](CONTRIBUTING.md), the [design](docs/superpowers/specs/2026-12-21-pi-aot-design.md) and the [implementation plan](docs/superpowers/plans/2026-12-21-pi-aot-v1.md).

## Legacy snapshot isolation

The [publication audit](docs/publication-audit.md) keeps old launchers, services, prototypes and personal benchmark results out of releases. Pi AOT leaves existing deployments untouched and never runs `manage update --self`.

</details>

[MIT license](LICENSE) · [Third-party licenses](docs/licensing.md)
