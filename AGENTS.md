# Agent guide

Read [README.md](README.md) for the user contract and
[CONTRIBUTING.md](CONTRIBUTING.md) for build, test and upgrade commands when
changing code, fixtures or release artifacts. The approved design is
[docs/superpowers/specs/2026-12-21-pi-aot-design.md](docs/superpowers/specs/2026-12-21-pi-aot-design.md)
and the task order is
[docs/superpowers/plans/2026-12-21-pi-aot-v1.md](docs/superpowers/plans/2026-12-21-pi-aot-v1.md).
When a task touches upstream Pi layout, Bun compiler behavior or extension
loading, follow the frozen seams in the plan before editing.

## Ownership boundaries

- Edit only paths owned by your task. Cargo manifests, `Cargo.lock` and module
  declarations belong to the foundation or the integrating parent.
- Never inspect or edit installed Pi sources, execute a live Pi installation,
  run real provider prompts, install services or packages, alter PATH, or
  push, tag or publish from a development task.
- Treat historical repository data as read-only. Keep legacy benchmark
  results, root scripts, systemd units and local notes out of public snapshots
  and release artifacts. Leave any local copies untouched.
- Keep user data out of tracked files and tests. Do not reference personal
  home directories, credentials, sessions, copied profiles or private absolute
  paths; tests use only synthetic fixtures under `tests/fixtures` and never
  read the actual user home.
- Run acceptance work only against disposable synthetic homes and deterministic
  local providers. Offline local asset directories are for explicitly
  synthetic fixture tests; real installs need qualification evidence, and no
  fabricated target or live performance claim is allowed.
- Use Python 3.11 or newer with the standard library for Python tooling.
- Never run a removed or obsolete embedded artifact, replay a started Pi
  invocation, or bypass Pi's trust, consent, ownership or update rules.
