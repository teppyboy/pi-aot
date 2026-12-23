# Terminal design

Pi AOT is a line-oriented management tool. Keep progress in scrollback. Never clear the screen, redraw previous lines or use color as the only indication of state.

## Reading order

Name the operation, show each real step, then give one result. Build and smoke checks may precede a permission request. A positive answer starts validation; it is not a success message. Show elapsed time for a completed build. When validation does not finish, explain what is pending and how to resume.

## Consent

Give each entry one line. Show its origin and enough of the source path to tell it apart from every other entry, including repeated filenames. Keep the risk statement and default refusal next to the question. Never truncate identifying information to fit a column.

## Output

Use short labels and natural wrapping. Keep the terminal background and default foreground. Apply semantic color to labels only when the destination supports it. Plain text must carry the same information. Leave redirected output free of styling. Keep management diagnostics separate from Pi output and never send them to the RPC stream.
