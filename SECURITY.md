# Security policy

Pi AOT is a reversible accelerator for an existing official Pi installation.
It never owns Pi's update, trust or package-manager semantics. The threat model
assumes user extensions are untrusted code that Pi's normal rules and explicit
consent govern, and that caches, archives and local state can be tampered with
or left stale.

## Trust boundaries

- Official Pi remains authoritative for updates, resource selection, project
  trust, extension loading, settings, sessions and package management. pi-aot
  forwards management commands unchanged and never bypasses Pi's prompts or
  trust decisions.
- Only matching approved global extension identities may dispatch to embedded
  code. Ambiguous, project and command-line extensions stay on Pi's unchanged
  runtime loader; a project entry with the same basename must never select
  embedded code. Never execute removed or obsolete embedded code.
- Build and probe inputs fail closed. Verify upstream versions, compiler
  checksums, manifest targets, archive safety and owned paths before
  extraction or execution; recheck cached bytes on reuse. Unsafe paths,
  unexpected executables, ownership conflicts and unsupported layouts decline
  acceleration and forward to official Pi.
- Consent is explicit, interactive and bound to the profile, graph digest,
  probe key and scope. The prompt warns that the disposable probe profile is
  not a sandbox and that extension startup can access files, use the network or
  cause side effects. Refusal or noninteractive modes leave candidates pending;
  scheduled validation never executes user extensions.
- Unchanged launches perform no network work. Download and compiler update
  checks verify checksums before extraction and activate only verified
  artifacts with bounded reads, redirects and extraction. Never fetch different
  Pi sources on the user's behalf.
- Private state and caches hold only owned files with private permissions and
  can embed user paths or code. Never upload caches, copy personal profiles,
  sessions, credentials or local notes into releases, or log secrets in
  diagnostics.
- Diagnostics stay on stderr and never pollute RPC stdout. A started Pi
  invocation is never replayed automatically. Interrupted mutations keep a
  durable dirty marker and never activate an incomplete generation.
- Publishing requires privacy, license and history audits plus human review.
  Never rewrite Git history to hide a finding, and never publish unapproved
  JSONL, binaries, credentials or private paths.

## Reporting

Report suspected vulnerabilities privately to the repository maintainers. If
no private channel is published yet, open a minimal non-sensitive issue asking
for a private contact method. Do not include credentials, session data,
personal paths, private extension source or live profile contents in an issue,
pull request or test fixture. Use synthetic reproduction steps and disposable
homes; never test against a live Pi installation, real provider account or
another person's state without authorization.

## Sensitive data in tests and artifacts

Tests use only synthetic fixtures and disposable temporary homes. Never read
the actual user home, copy real profiles or sessions, run live provider prompts
or commit local benchmark logs. Fixture provenance must be recorded, and any
unknown shipped file blocks a release until reviewed.
