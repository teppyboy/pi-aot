# Publication audit

Scope: the initial public repository is a clean source snapshot. The original development history stays private. Binary releases require separate qualification.

## Export boundary

`release/export.py export --staging <empty directory>` reads the Git-tracked allowlist in `release/allowlist.txt` and copies only matching tracked files into a clean staging directory outside the repository and outside any Git worktree. It never writes to Git history. The staging directory is audited after copying; a finding removes the staging tree and fails closed.

The allowlist covers v1 source, public synthetic fixtures and public documentation. Historical root benchmark data, raw JSONL logs, `results-bolt/` and machine-local notes are excluded and must stay local.

## Privacy audit

`release/export.py audit <root>` returns path-only findings and never prints matched secret values. It rejects:

- personal home paths in file contents, paths and archive members;
- private key material, token patterns, key file names and secret assignments;
- session directories, transcript paths and session-like files;
- binary files by signature or extension;
- JSONL files that are not allowlisted, have invalid UTF-8 or fail the public benchmark result schema.

Archives are inspected in memory without extraction, including zip, tar and gzip containers and nested archives. Finding text names the file or archive member and the category only.

Permitted JSONL files are limited to allowlisted, schema-checked public benchmark results with the frozen fields and variants. Public synthetic fixture JSON and text pass only when they match the allowlist and contain no rejected content.

## History audit

`release/export.py history --repo <repository>` audits all reachable Git objects separately from the working tree. It reports path, object context and category only, redacting secret values. History findings block publication; they are never fixed by rewriting history. Any decision to publish a clean boundary belongs to a human reviewer.

## Human review gate

Review the audit output, allowlist changes and history boundary before authorizing publication. Exporting files does not grant permission to publish the original repository, create a release or publish packages.
