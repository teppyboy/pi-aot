import hashlib
import json
import re
import statistics

from benchmark.fixture import FIXTURES

FIXTURE_HASH = "a4a6d173633ba45a614aef9b249ce57a38a46e0566c9ce43e1605e9fc4cb83fb"
PROFILE_HASH = "8f7c80d2ffe012741b4339c79adb08646ea92c729b9b772bd0492777b2f4f382"

FIELDS = frozenset(
    {
        "runId",
        "seed",
        "round",
        "block",
        "warmup",
        "variant",
        "phase",
        "target",
        "pi",
        "bun",
        "adapter",
        "artifact",
        "fixtureHash",
        "profileHash",
        "registrationHash",
        "launcher",
        "rpcMs",
        "cpuMs",
        "peakRssBytes",
        "mainPssBytes",
        "treePssBytes",
        "binaryBytes",
        "phaseMs",
        "error",
    }
)
TEXT_FIELDS = (
    "runId",
    "target",
    "pi",
    "bun",
    "adapter",
    "artifact",
    "fixtureHash",
    "profileHash",
    "registrationHash",
    "launcher",
)
METRIC_FIELDS = (
    "rpcMs",
    "cpuMs",
    "peakRssBytes",
    "mainPssBytes",
    "treePssBytes",
    "binaryBytes",
    "phaseMs",
)
VARIANTS = ("node", "core-aot", "embedded-aot")
PHASES = {"warm", "cold", "full-build", "js-cache", "binary-hit", "launch-overhead"}
SHARED_FIELDS = (
    "target",
    "pi",
    "bun",
    "adapter",
    "fixtureHash",
    "profileHash",
    "registrationHash",
)


def _is_int(value):
    return isinstance(value, int) and not isinstance(value, bool)


def _is_metric(value):
    return (
        isinstance(value, (int, float))
        and not isinstance(value, bool)
        and value < 2**63
        and value >= 0
    )


NATIVE_FIELDS = FIELDS | {"native"}
DIGESTS = ("nodeSha256", "launcherSha256", "compilerSha256", "executableSha256")
OBSERVATIONS = ("tools", "commands", "embedded", "dispatched")


def _valid_row(row, fields):
    if not isinstance(row, dict) or set(row) != fields:
        return False
    if any(not isinstance(row[key], str) or not row[key] for key in TEXT_FIELDS):
        return False
    if row["registrationHash"] == "unobserved":
        return False
    if not _is_int(row["seed"]):
        return False
    if not _is_int(row["round"]) or not _is_int(row["block"]) or row["block"] < 0:
        return False
    if type(row["warmup"]) is not bool:
        return False
    if not isinstance(row["phase"], str) or row["phase"] not in PHASES:
        return False
    if row["variant"] not in VARIANTS:
        return False
    if any(row[key] is not None and not _is_metric(row[key]) for key in METRIC_FIELDS):
        return False
    return row["error"] is None or isinstance(row["error"], str)


def evaluate(rows: list[dict]) -> bool:
    if not _evaluate(rows, NATIVE_FIELDS):
        return False
    try:
        expected = json.loads((FIXTURES / "registration.json").read_bytes())
        sources = {entry["source"] for entry in expected["entries"]}
    except (OSError, ValueError, KeyError, TypeError):
        return False
    if len({row["artifact"] for row in rows if row["variant"] != "node"}) != 1:
        return False
    identities = set()
    selections = {}
    for row in rows:
        if not re.fullmatch(r"native-[0-9a-f]{32}", row["runId"]) or row["error"] is not None:
            return False
        if row["fixtureHash"] != FIXTURE_HASH or row["profileHash"] != PROFILE_HASH:
            return False
        native = row["native"]
        if not isinstance(native, dict) or set(native) != set(DIGESTS + OBSERVATIONS):
            return False
        for key in DIGESTS:
            if not isinstance(native[key], str) or not re.fullmatch(r"[0-9a-f]{64}", native[key]):
                return False
        identities.add((native["nodeSha256"], native["launcherSha256"], native["compilerSha256"]))
        for key in OBSERVATIONS:
            names = native[key]
            if (not isinstance(names, list) or not all(isinstance(n, str) and n.strip() for n in names)
                    or len(set(names)) != len(names)):
                return False
        observed = {key: native[key] for key in ("tools", "commands")}
        if any(not set(expected[key]).issubset(names) for key, names in observed.items()):
            return False
        if not all(observed.values()) or hashlib.sha256(
            json.dumps(observed, sort_keys=True).encode()
        ).hexdigest() != row["registrationHash"]:
            return False
        variant = row["variant"]
        entries = frozenset(native["embedded"])
        if bool(entries) != (variant == "embedded-aot") or entries != set(native["dispatched"]):
            return False
        if entries and (len(entries) != len(sources) or any(
            not any(path.endswith("/" + source) for path in entries) for source in sources
        )):
            return False
        executable = native["executableSha256"]
        if (executable == native["nodeSha256"]) != (variant == "node"):
            return False
        if executable in (native["launcherSha256"], native["compilerSha256"]):
            return False
        if row["phase"] == "warm":
            key = (row["round"], variant)
            selection = (executable, entries)
            if selections.setdefault(key, selection) != selection:
                return False
    return len(identities) == 1 and all(
        selections[number, "core-aot"][0] != selections[number, "embedded-aot"][0]
        for number, _ in selections
    )


def evaluate_contract(rows: list[dict]) -> bool:
    return _evaluate(rows) and all(row["runId"].startswith("contract-") for row in rows)


def _evaluate(rows: list[dict], fields=FIELDS) -> bool:
    if not isinstance(rows, list) or not rows or not all(_valid_row(row, fields) for row in rows):
        return False

    warm = [row for row in rows if row["phase"] == "warm"]
    rounds = sorted({row["round"] for row in warm})
    if len(rounds) != 2:
        return False

    keys = [
        (row["round"], row["variant"], row["warmup"], row["block"])
        for row in warm
    ]
    if len(keys) != len(set(keys)):
        return False

    identities = []
    for round_no in rounds:
        part = [row for row in warm if row["round"] == round_no]
        if len({row["runId"] for row in part}) != 1:
            return False
        if len({row["seed"] for row in part}) != 1:
            return False
        identities.append((part[0]["runId"], part[0]["seed"]))
    if any(a == b for a, b in zip(*identities, strict=True)):
        return False

    if any(len({row[key] for row in warm}) != 1 for key in SHARED_FIELDS):
        return False
    for variant in VARIANTS:
        variant_rows = [row for row in warm if row["variant"] == variant]
        if not variant_rows:
            return False
        for key in ("artifact", "launcher"):
            if len({row[key] for row in variant_rows}) != 1:
                return False
    launchers = {
        row["variant"]: row["launcher"]
        for row in warm
        if row["variant"] in ("core-aot", "embedded-aot")
    }
    if launchers.get("core-aot") != launchers.get("embedded-aot"):
        return False

    for round_no in rounds:
        blocks_by_variant = {}
        for variant in VARIANTS:
            subset = [
                row
                for row in warm
                if row["round"] == round_no and row["variant"] == variant
            ]
            warmups = [row for row in subset if row["warmup"]]
            samples = [row for row in subset if not row["warmup"]]
            if len(warmups) != 1 or len(samples) < 10:
                return False
            if any(
                row["error"] is not None or row["rpcMs"] is None or not _is_metric(row["rpcMs"])
                for row in subset
            ):
                return False
            blocks = [row["block"] for row in samples]
            if len(blocks) != len(set(blocks)):
                return False
            blocks_by_variant[variant] = set(blocks)
        if len({frozenset(blocks) for blocks in blocks_by_variant.values()}) != 1:
            return False

        medians = {
            variant: statistics.median(
                row["rpcMs"]
                for row in warm
                if row["round"] == round_no
                and row["variant"] == variant
                and not row["warmup"]
            )
            for variant in VARIANTS
        }
        if not (
            medians["embedded-aot"] < medians["node"]
            and medians["embedded-aot"] < medians["core-aot"]
        ):
            return False

    return True
