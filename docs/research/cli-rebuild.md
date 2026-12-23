# Pi AOT CLI research — why rebuild returns silently

**ISSUES · `7c7eab2f4c8de76d676d25599404eebb645934c9`** · Eight parallel read-only workers each verified HEAD, read AGENTS.md and statically traced implementation against docs/tests. All eight returned ISSUES with SHA and method; no dropouts. I cross-checked the decision, prompt, status, routing and publication paths. References below are relative to this revision. No live Pi, profiles, prompts, installation, git mutations, project tests or Windows runtime reproduction. These are source findings, not a diagnosis of which branch the reported machine took.

**`y` authorizes a probe. It does not certify a build.** The same blank return and exit 0 follow both activation and a decision not to activate. Show the result where the decision is known, rather than inferring success from exit status, silence, a persisted approval or a pending file. The npm launcher inherits stdio and propagates child status/signals; it does not explain the missing message (`npm/main.js:62–69`).

## What actually happens

1. Management requires a Pi package root for rebuild (a hard error here, despite the lower-level official fallback in `src/reconcile.rs:627–632`). It locks state, uses a usable selected or validated compiler without fetching, and clears automatic exclusions (`src/manage.rs:14–22,168–185,256–260`).
2. Rebuild bypasses holds, the current fast path, prior bundle restoration and native lookup. It forces preparation, retries one attributable preparation failure with an exclusion, compiles and runs trusted smoke **before consent** (`src/reconcile.rs:229–248,290–357,373–435,453–484`). This is not a cold download or a cancellation-before-build prompt. Cached consent is separate from build caching (`README.md:115,127`; `src/consent.rs:79–94`).
3. No enabled global entries means no user probe. Daily defers required probes. Matching permits skip prompting; only setup/rebuild can ask. Refusal, terminal absence or I/O failure collapse to pending; a positive answer persists approval before validation (`src/reconcile.rs:494–511,552–554`; `src/consent.rs:73–119`). Do not claim the user declined unless the input path distinguishes that from EOF or unavailable terminal.
4. Recheck inputs and scope; compare official and candidate registration in distinct disposable environments. Capture failure or mismatch yields unverified; other races may propagate errors. The validator currently returns verified/unverified or error, not the attributed verdict handled by reconciliation (`src/probe.rs:764–804`; `src/reconcile.rs:512–551`).
5. Recheck again, publish, refresh direct shim, clean up and reload current. The active record write precedes shim refresh; a late error does not establish that state was unchanged (`src/reconcile.rs:556–624`; `src/store.rs:918–961`).

| Result | Current rebuild behavior | Recommended wording, illustrative only |
|---|---|---|
| Active | Clears hold and pending, silent 0 | Rebuild complete. Active generation: … |
| Pending | Generic interactive retry, 0 | Validation pending. No approval available. Run `pi-aot rebuild` interactively. |
| Official | Silent 0, e.g. stale consent, changed inputs, incomplete validation or absent reloaded generation | No AOT build confirmed. Validation could not verify extension registration. Check `pi-aot status`. Use the actual reason, not this example in every case. |
| Error | stderr, 1 | Name the failed phase and safe recovery. Check state after a publication error. |

`src/manage.rs:256–272`, `src/main.rs:43–49`, `src/reconcile.rs:503–589`. Approved is intermediate, not a normal rebuild result. Management does not launch an ordinary Pi session on Official; launch dispatch makes that choice separately (`src/app.rs:27–34,78–124`). Do not imply the prior generation was removed. Preserve exit codes initially; making unsuccessful activation nonzero is a separate compatibility decision. A progress line after approval should say validation is starting, not compilation.

## Consent identity and readable paths

`adapter/discover.ts:839–856,980–1011,1066–1120` handles scoped npm and Git locations, deduplicates candidates and emits `global:${candidate.path}`. Package provenance is not retained in `src/model.rs:259–269`. `src/keys.rs:10–26,252–270` builds bundle keys over all snapshot entries, not only embedded ones. `src/consent.rs:35–42,80–104,431–445` uses the IDs as both scope and display. Rust [canonicalization](https://doc.rust-lang.org/std/fs/fn.canonicalize.html) can introduce extended Windows paths (`src/profile.rs:46–51,166–167`); debug escaping independently doubles backslashes. Neither proves exactly which runtime introduced a particular prefix.

**Recommendation:** display the global scope and base once, then use path components relative to the selected agent directory. Keep complete distinguishing suffixes: `extensions/foo/index.ts`, `npm/node_modules/@scope/pkg/extensions/a.ts`, `git/github.com/team/repo/extensions/a.ts`. Group by location, not asserted origin or version. Use the full escaped path outside known roots; disambiguate collisions. Exact package provenance would require adapter/schema work. Preserve order, all runtime-only entries, keys, permits, hashes and I/O paths. Never parse the display back into an identity.

For display only, render recognized `\\?\C:\…` as `C:\…`, `\\?\UNC\server\share\…` as `\\server\share\…`; preserve ordinary UNC, unknown devices, ambiguous special names and Unix literal backslashes. Escape controls, bidi formatting and line breaks visibly without debug-doubling ordinary separators. See [Rust Windows prefixes](https://doc.rust-lang.org/std/path/enum.Prefix.html) and [Microsoft namespaces](https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file#namespaces). Keep the not-a-sandbox, filesystem/network side-effect and approval-only warning, flush, literal `Approve this probe? [y/N] ` and default refusal (`src/consent.rs:107–155`; design `docs/superpowers/specs/2026-12-21-pi-aot-design.md:51–52`).

## Terminal UX audit

**Anti-pattern verdict: pass for restraint.** No decorative dashboard or color-only meanings. The problems are missing results and machine identifiers, not visual excess. Terminal-adapted heuristic **13/20 (acceptable; significant work)**: accessibility 2 (safe default but hard-to-compare entries), output efficiency 3 (line-oriented, repeated long roots), narrow-width readability 1 (concatenated fields), theming 3 (inherits terminal colors, no semantic emphasis), anti-patterns 4. Not a WCAG, contrast or performance measurement. No product/design files or terminal-specific web audit rubric were available; scope is existing CLI behavior, not a product redesign or design-file initialization.

| Severity / category | Evidence and impact | Proposed action |
|---|---|---|
| P1 feedback | Silent active/fallback outcomes above make recovery guesswork | `/clarify` report one truthful disposition and next step |
| P1 accessibility | Internal IDs and duplicate basenames make approval hard to assess (`src/consent.rs:88–110`) | `/layout` group by location with full distinguishing tails |
| P1 terminal safety | Status escapes exclusion reasons but not entry IDs or displayed paths (`src/manage.rs:384–455`); control text can disrupt the transcript | `/harden` apply one control-safe display policy |
| P2 recovery | Pending status checks metadata, not the recorded reason (`src/manage.rs:353–367,426–455`; `src/reconcile.rs:121–148`) | `/clarify` show a validated, safe reason when available, separately from active state |
| P2 readability | Generic command help and wide status rows obscure actions (`src/main.rs:12–26`; `src/manage.rs:438–455`) | `/adapt` contextual help and stacked fields on narrow terminals |

Audit counts: P0 0, P1 3, P2 2, P3 0. Preserve keyboard input, plain text, existing warnings and rollback distinctions. Finish with `/polish` and rerun `/audit` after changes; actions can be taken individually or together.

### Command and stream contract

- **Help/version:** keep version plain and early, before environment resolution. Add manager-specific examples; don't intercept Pi's help after `run --` (`src/main.rs:7–43`; `src/app.rs:15–25`).
- **Setup/rebuild:** retain scheduler warnings; make progress and completion consistent. **Status:** distinguish selected compiler, recorded generation, pending validation, holds, exclusions and recovery. Status currently reads current but does not print its ID, and presence alone is not an execution history (`src/manage.rs:224–271,363–455`).
- **Rollback:** preserve distinct no-retained, restored, official and validation cases. **Update-bun:** distinguish fetched from activated and restored selection. **Daily:** retain quiet scheduled success, per-profile failures and no prompts; opt-in counts instead of banners (`src/manage.rs:274–350`).
- **Shim install/uninstall:** preserve PATH guidance and confirm removal or absence only when known (`src/shim.rs:215–235`). **Uninstall:** retain explicit profile scope and upstream untouched (`src/manage.rs:476–502`). **npm:** launcher resolution/spawn errors precede Rust; address separately (`npm/main.js:81–88`).
- **Run, shim and official forwarding:** no banners, changes to argv, replay or interception of child bytes/status/signals (`src/forward.rs:33–46`; `src/main.rs:88–105`; `SECURITY.md:37–38`). Keep existing stdout results; progress, diagnostics and trace on stderr. Prompt on `/dev/tty` or `CONIN$`/`CONOUT$` only. Redirected stdin/stdout can coexist with a controlling terminal.
- Color by actual destination: text labels first, restrained emphasis only, no cursor animation. Plain on pipes, `TERM=dumb`, nonempty [NO_COLOR](https://no-color.org/) or uncertain Windows VT support. [IsTerminal](https://doc.rust-lang.org/std/io/trait.IsTerminal.html) is not a guarantee of [VT processing](https://learn.microsoft.com/en-us/windows/console/setconsolemode); preserve [console handle access](https://learn.microsoft.com/en-us/windows/console/console-handles) and avoid leaving changed modes for Pi. Prefer a Windows-aware writer or plain fallback over unconditional ANSI.

## Tracing and privacy

`src/model.rs:11–48` stores string causes, not traversable error chains. Some rechecks drop the cause (`src/reconcile.rs:522–527,567–575`). `PI_AOT_DEBUG=1` reveals staging paths and adapter excerpts only in a specific error path (`src/compile.rs:310–357`; `README.md:88–96`); other errors already embed subprocess stderr (`src/compile.rs:107,192,250,427`). Truncation and escaping are not redaction. Pending and exclusion files may contain free text, not safe trace payloads (`src/reconcile.rs:121–148,315,547–550`; `SECURITY.md:33–42`).

Capture stable reasons at the decision site, not by parsing status or replaying work. Prefer opt-in structured stderr events with allowlisted command, phase, outcome, reason code, monotonic elapsed time, attempt, counts and child exit status. Exclude argv, environment, raw IDs/paths, prompts, source, payloads, child text and whole error chains. Keep sensitive debug separate; define whether structured mode replaces human stderr or marks event lines. No automatic trace files initially: privacy, Windows ACLs, ownership, rotation, symlink safety and cleanup otherwise become release requirements. A failed trace write must not affect decisions or replay Pi. A subscriber alone cannot recreate discarded reasons.

## Adjacent issues to triage separately

1. **Destructive stray operands.** `pi-aot uninstall npm:pkg` selects profile removal for a registered profile, not Pi package removal. Reject unexpected manager operands before mutation; preserve `run -- uninstall npm:pkg` and profile selection (`src/route.rs:10–28`; `src/app.rs:27–40`; `src/profile.rs:75–99`; `src/manage.rs:476–496`). Unknown-word forwarding is tested (`src/route.rs:425–441`); malformed shim/run syntax is a separate compatibility choice.
2. **Partial uninstall.** Registry removal precedes filesystem/scheduler/shim cleanup. A subsequent failure can leave cleanup incomplete and a retry refused (`src/manage.rs:476–496`). Design resumable cleanup without weakening ownership or leases. Global shim removal also resolves upstream unnecessarily (`src/app.rs:27–34`; `src/resolve.rs:117–122`; `src/manage.rs:42–46`).
3. **Compiler recovery mismatch.** Pending update B can restore usable compiler A; the suggested rebuild then prefers A. Do not promise B will be validated. Track the pending target separately if that is the intended behavior (`src/manage.rs:168–185,256–260,304–323,727–733`; `src/reconcile.rs:494–509`).

## Architecture and verification

Keep decision reasons first, then consolidate presentation, then pending-record ownership. The shared synchronization seam (`src/lock.rs:11`, `src/model.rs:226`) has several callers; avoid changing launch policy just to render text. Rebuild clears automatic exclusions twice and duplicates hold/pending cleanup (`src/manage.rs:256–267`; `src/reconcile.rs:378–379,582–586`). Removing presentation or tracing should leave decisions intact. Group CLI files behind existing public module paths (`src/lib.rs:1–22`); defer broad moves. Check relative includes (`src/probe.rs:429`, `src/scheduler.rs:18–21`, `src/model.rs:478`), packaged `adapter/main.js` (`release/package.py:289,305`, `release/host_check.py:28`), guide/foundation assertions and CI discovery (`tests/test_guides.py:19–26`, `tests/test_foundation.py:67`, `.github/workflows/check.yml:32–39,67–76`). No tracked glossary or ADR directory found.

**Proposed synthetic regression gates** (not run):

- Extend `src/consent.rs:479–565`, `adapter/discover.test.ts:48,175`, `tests/test_profiles.py:648–706` with loose/Git/scoped npm, external paths, duplicate names, Unicode, device/UNC variants, controls and unchanged permit scope. Preserve reapproval after symlink retarget.
- Extend `tests/test_cache.py:697–742,885`, `src/probe.rs:1208–1260`, `tests/test_faults.py:407–415`: assert phase order, one final result and corresponding state/exit for yes, Enter, EOF, no terminal, reused approval, no globals, stale inputs, capture timeout/mismatch, compile and late publish errors. Cover A→B pending recovery, failed cleanup retry and stray operands.
- Test all manager commands with mixed redirection, plain/color modes and narrow widths. Keep literal prompt (`ci/native_session.py:16,47–60,96–115`), profile digest and pending markers (`tests/test_profiles.py:298,694,729`), `recovery: none` and rollback wording (`ci/lifecycle.py:65–67,100–108`). Check real console behavior in the existing Windows native lane (`.github/workflows/experimental.yml:45–48,119–128`), not Unix PTY alone.
- Assert secret/control canaries absent from normal and trace output, separate sensitive debug expectations, failed trace sink behavior, exact forwarded bytes and RPC JSON (`tests/test_routing.py:248–269`, `ci/native_session.py:203–215`), npm and package layout (`tests/test_package.py:93–119,181–184,229–242`).

**Coverage:** consent, rebuild, terminal, trace, UX, architecture, E2E and adjacent regressions each returned ISSUES. Remaining gaps: actual Windows disposition, terminal rendering, runtime timing and test results. No implementation or approved design implied.