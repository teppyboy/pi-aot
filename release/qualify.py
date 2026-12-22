import json
import re
import statistics
import sys
from pathlib import Path

if __name__ == "__main__":
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from benchmark.gate import evaluate
from benchmark.native import valid_version

TARGETS = {
    "linux-x64": ("linux", "x64"),
    "linux-arm64": ("linux", "arm64"),
    "darwin-x64": ("darwin", "x64"),
    "darwin-arm64": ("darwin", "arm64"),
    "windows-x64": ("windows", "x64"),
    "windows-arm64": ("windows", "arm64"),
}
SHA256 = re.compile(r"^[0-9a-f]{64}$")
VARIANTS = ("node", "core-aot", "embedded-aot")
WORKERS = ("imageResize", "codemode")


def _sha(value):
    return isinstance(value, str) and bool(SHA256.fullmatch(value))


def has_synthetic_data(value):
    if isinstance(value, dict):
        return value.get("synthetic", False) is not False or any(
            has_synthetic_data(item) for item in value.values()
        )
    return isinstance(value, list) and any(has_synthetic_data(item) for item in value)


def _passed(value):
    return isinstance(value, dict) and value.get("passed") is True


def _number(value):
    return (
        isinstance(value, (int, float))
        and not isinstance(value, bool)
        and value < 2**63
        and value > 0
    )


def _check_round(round_record, seen):
    if not isinstance(round_record, dict):
        return False
    number = round_record.get("round")
    if isinstance(number, bool) or not isinstance(number, int) or number in seen:
        return False
    seen.add(number)
    if round_record.get("passed") is not True:
        return False
    medians = round_record.get("medians")
    if not isinstance(medians, dict) or set(medians) != set(VARIANTS):
        return False
    if not all(_number(medians[variant]) for variant in VARIANTS):
        return False
    return medians["embedded-aot"] < medians["node"] and medians[
        "embedded-aot"
    ] < medians["core-aot"]


def _check(record):
    if not isinstance(record, dict):
        return False
    if type(record.get("schema")) is not int or record["schema"] != 1 or record.get("synthetic") is not False:
        return False
    target = record.get("target")
    if not isinstance(target, str) or target not in TARGETS:
        return False
    host = record.get("host")
    os_name, arch = TARGETS[target]
    if not isinstance(host, dict) or host.get("os") != os_name or host.get("arch") != arch:
        return False
    pi = record.get("pi")
    if (
        not isinstance(pi, dict)
        or pi.get("layout") != "managed"
        or not valid_version(pi.get("version"))
    ):
        return False
    compiler = record.get("compiler")
    if not isinstance(compiler, dict) or not _sha(compiler.get("digest")):
        return False
    artifact = record.get("artifact")
    if (
        not isinstance(artifact, dict)
        or artifact.get("target") != target
        or artifact.get("file") != f"pi-aot-{target}.zip"
        or not _sha(artifact.get("sha256"))
    ):
        return False
    acceptance = record.get("acceptance")
    if (
        not isinstance(acceptance, dict)
        or acceptance.get("passed") is not True
        or not isinstance(acceptance.get("suite"), str)
        or not acceptance["suite"].strip()
        or acceptance.get("artifactSha256") != artifact["sha256"]
    ):
        return False
    workers = record.get("workers")
    if not isinstance(workers, dict) or not all(
        _passed(workers.get(name)) for name in WORKERS
    ):
        return False
    fallback = record.get("fallback")
    if not isinstance(fallback, dict) or not _passed(fallback.get("launch")):
        return False
    gate = record.get("gate")
    if not isinstance(gate, dict):
        return False
    rounds = gate.get("rounds")
    if not isinstance(rounds, list) or len(rounds) != 2:
        return False
    seen = set()
    if not all(_check_round(item, seen) for item in rounds):
        return False
    rows = gate.get("rows")
    if not isinstance(rows, list) or not evaluate(rows):
        return False
    warm = [row for row in rows if row["phase"] == "warm"]
    if {row["round"] for row in warm} != seen:
        return False
    if any(row["target"] != target or row["pi"] != pi["version"] or
           row["native"]["compilerSha256"] != compiler["digest"] or
           (row["variant"] == "embedded-aot" and row["artifact"] != artifact["sha256"])
           for row in rows):
        return False
    return all(
        statistics.median(row["rpcMs"] for row in warm
                          if row["round"] == item["round"] and row["variant"] == variant
                          and not row["warmup"]) == item["medians"][variant]
        for item in rounds for variant in VARIANTS
    )


def qualify(record: object) -> bool:
    return not has_synthetic_data(record) and _check(record)


def main(argv=None):
    args = sys.argv[1:] if argv is None else argv
    if len(args) != 1:
        print("usage: release/qualify.py <record.json>", file=sys.stderr)
        return 2
    try:
        record = json.loads(Path(args[0]).read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        print(f"cannot read record: {exc}", file=sys.stderr)
        return 2
    if not qualify(record):
        print("qualification failed", file=sys.stderr)
        return 1
    print(f"{record['target']} qualified")
    return 0


if __name__ == "__main__":
    sys.exit(main())
