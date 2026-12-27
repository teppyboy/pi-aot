# CLI interface, argument parsing and shim PATH

Follows the [step log design](2026-12-24-cli-design.md). That release fixed what the CLI reports. The output is still hard to read: `status` prints every ID and digest, and joins all exclusions into one paragraph.

## Approaches

- **cliclack with clap (chosen by the user from a rendered prototype).** Framed step output, spinners and prompts from a maintained library. Output stays in scrollback.
- **Spinners without the frame.** Less visual structure for multi-section output such as `status`.
- **Full-screen ratatui.** Scrolling and selection, but wrong for commands that print a result and exit.

## Output

`src/cli` owns all presentation and is the only module that uses cliclack or console.

- `status` answers three questions: is a compiled build active, which extensions are compiled in, and what needs attention. It groups extensions by Local, Git and npm using short names, and gives each runtime-loaded extension one plain-language reason. `status --verbose` adds IDs, digests, full paths and original reasons.
- `setup`, `rebuild` and `update-bun` show a spinner for the running step and leave one completed line with its duration. They end with one result.
- The consent prompt lists the extensions and the risk, then asks. The default stays No. It uses the controlling terminal, never redirected input. Entries that share a short name show enough of the path to tell them apart.
- Every other manager command, including `rollback`, `shim`, `uninstall` and errors, uses the same style.
- Without a terminal, output is plain text: no spinner, frame, cursor movement or color. `NO_COLOR` and `TERM=dumb` are honored. Color is never the only signal.
- Control and bidirectional characters in paths and reasons stay escaped.
- `PI_AOT_TRACE=1` and `PI_AOT_DEBUG=1` keep their meaning and privacy rules.
- Pi launches, forwarded commands and RPC streams are untouched.

## Arguments

clap parses manager commands, help, version, and errors with suggestions. It does not parse Pi arguments: everything after `run --`, and every invocation through the `pi` shim, reaches Pi byte for byte, including non-UTF-8 values. A manager command rejects unexpected arguments before changing anything.

## Shim and PATH

- `shim install` puts the shim directory first in the user's PATH. On Windows this is the user `Path` registry value, keeping its type and unexpanded entries, followed by a settings-change broadcast. On Unix it is a marked block in the shell startup file, matching `install/get.sh`.
- It records that Pi AOT made the change. `shim uninstall`, and `uninstall` of the last profile, remove only that recorded change. An entry the user already had is left alone.
- Installing twice changes nothing and prints no repeated notice.
- A process cannot change its parent shell, so the command says to open a new terminal. If another `pi` would still win, for example from the machine PATH on Windows, it names that file.
- If PATH cannot be edited safely, the shim is still installed and the command prints the exact manual step.

This replaces the earlier rule that the shim only prints PATH instructions.

## Acceptance

Tests cover terminal, piped, `NO_COLOR` and narrow output; `status` with many exclusions; consent yes, no, end of input and no terminal; help, typos and stray arguments; exact forwarding; and PATH install, repeat install, pre-existing entry, removal, unusual registry types and unwritable startup files. Native checks on all six targets exercise shim PATH install and removal on the disposable runner.
