# Terminal design

Pi AOT is a line-oriented management tool. Keep completed steps, answers and results in scrollback. Only the running step and an open question may redraw, and only their own lines. They must leave nothing behind. Never clear the screen or use color as the only indication of state.

## Reading order

Name the operation, show each real step, then give one result. A running step shows a spinner and leaves one completed line with its duration. A failed step never shows its completed text. Build and smoke checks may precede a permission request. A positive answer starts validation; it is not a success message. The result is the last line and includes the elapsed time. When validation does not finish, explain what is pending and how to resume.

`status` answers three questions in order: is a compiled build active, which extensions are compiled in, and what needs attention. Its last line says there is nothing to do or names the command to run. Keep IDs, digests and full paths behind `--verbose`.

## Consent

List every extension by origin with a short name. When names clash, show enough of the path to tell them apart. Wrap long names; never truncate or omit them. Keep the risk statement next to the question and select No by default. Ask on the controlling terminal, never through redirected input, and discard anything typed before the question appears.

## Output

On a capable terminal, use cliclack's default frame: an intro, sections joined by a left bar and a closing line. Wrap text inside the frame down to narrow widths. Everywhere else, print the same words as plain lines without a frame, spinner or escape codes. `NO_COLOR` removes color and keeps the frame.

Use short labels and natural wrapping. Keep the terminal background and default foreground. Apply semantic color to labels only when the destination supports it. Keep management diagnostics separate from Pi output and never send them to the RPC stream.
