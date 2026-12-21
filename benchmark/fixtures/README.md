# Pi AOT corpus fixture

Synthetic, redistributable extension-heavy fixture for benchmark and contract
runs. All fixture code is original and licensed MIT in LICENSE. It contains no
real Pi installation, network sources, credentials, sessions or private paths.

## Materialization

`benchmark/fixture.py` exposes `materialize(root: Path) -> str`. It copies
`tree/` and the pinned metadata files into an empty root and returns the
SHA-256 content digest of every relative path and file byte in sorted order.
Before hashing, it generates twenty global TypeScript entries and adds their
settings, manifest and MIT provenance records. Each imports the shared report
helper and one of four synthetic JSON series (61 samples each). Five operations
per series compute minimum, maximum, mean, median or range at registration.
The checked-in registration snapshot covers all 25 entries independently.
Relative package paths keep the digest identical across fresh roots.

## Pinned files

- `manifest.json`: ordered package manifest covering npm, git, local and loose
  entries, declared resources and the deterministic local provider.
- `provenance.json`: per-entry source and MIT license record.
- `registration.json`: machine-readable expected registration snapshot with
  ordered entries, tools, commands, resources, load errors and provider model.

## Provider

`tree/agent/provider/provider.py` is a deterministic local JSON-RPC provider.
Its `get_state` reply mirrors the registration snapshot. It reads only stdin
and writes only stdout. The fixture manifest marks network and credentials as
false.
