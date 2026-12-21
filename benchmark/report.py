import html
import json
import statistics
from pathlib import Path

from benchmark import gate

DEFINITIONS = (
    ("rpcMs", "monotonic launch to the matching RPC get_state reply"),
    ("cpuMs", "cumulative CPU time for the measured process tree"),
    ("peakRssBytes", "platform-reported peak resident set size (RSS) high-water mark"),
    ("mainPssBytes", "proportional set size (PSS) of the main process at +8 s on Linux"),
    ("treePssBytes", "PSS summed over the process tree at +8 s on Linux"),
    ("binaryBytes", "on-disk executable artifact size in bytes"),
    ("phaseMs", "recorded build or scenario phase duration"),
)

STYLE = """
:root { color-scheme: dark; }
body { background: #0b1220; color: #fff; font: 14px/1.5 system-ui, sans-serif; margin: 0; padding: 24px; }
main { max-width: 1100px; margin: 0 auto; }
a { color: #93c5fd; }
h1, h2, h3 { line-height: 1.25; }
section { margin: 28px 0; }
table { border-collapse: collapse; width: 100%; margin: 8px 0 16px; }
th, td { border: 1px solid #334155; padding: 4px 8px; text-align: left; vertical-align: top; }
th { background: #172033; }
figure { margin: 12px 0; padding: 12px; border: 1px solid #334155; background: #101929; }
.chart { display: grid; gap: 6px; }
.row { display: grid; grid-template-columns: 120px 1fr 240px; gap: 8px; align-items: center; }
.track { height: 16px; position: relative; background: #1e293b; border-radius: 2px; }
.bar { position: absolute; top: 2px; height: 12px; background: var(--bar); border-radius: 1px; }
.range { position: absolute; top: 7px; height: 2px; background: #e2e8f0; opacity: 0.6; }
.mono { font-family: ui-monospace, monospace; }
"""


def _esc(value):
    if value is None:
        return "null"
    return html.escape(str(value), quote=True)


def _num(value):
    if value is None:
        return "n/a"
    return str(value)


def _outliers(values):
    if len(values) < 4:
        return []
    ordered = sorted(values)
    mid = len(ordered) // 2
    q1 = statistics.median(ordered[:mid])
    q3 = statistics.median(ordered[mid:])
    span = q3 - q1
    low = q1 - 1.5 * span
    high = q3 + 1.5 * span
    return [value for value in ordered if value < low or value > high]


def _miss(row):
    metric = "phaseMs" if row["phase"] in ("full-build", "js-cache") else "rpcMs"
    return row["error"] is not None or row[metric] is None


def _round_failure(rows, round_no):
    part = [row for row in rows if row["round"] == round_no]
    reasons = []
    misses = [row for row in part if _miss(row)]
    if misses:
        reasons.append(f"{len(misses)} miss(es)")
    warm = [row for row in part if row["phase"] == "warm"]
    if not warm:
        return reasons
    if any(len({row[key] for row in warm}) != 1 for key in ("runId", "seed", *gate.SHARED_FIELDS)):
        reasons.append("inconsistent round identity")
    medians = {}
    blocks = set()
    for variant in gate.VARIANTS:
        subset = [row for row in warm if row["variant"] == variant]
        measured = [row["block"] for row in subset if not row["warmup"]]
        if len(subset) - len(measured) != 1 or len(measured) < 10:
            reasons.append(f"{variant}: expected one warmup and at least ten samples")
        if len(set(measured)) != len(measured):
            reasons.append(f"{variant}: duplicate block")
        blocks.add(frozenset(measured))
        values = [
            row["rpcMs"]
            for row in part
            if row["phase"] == "warm"
            and row["variant"] == variant
            and not row["warmup"]
            and row["error"] is None
            and row["rpcMs"] is not None
        ]
        if values:
            medians[variant] = statistics.median(values)
    if len(blocks) != 1:
        reasons.append("unmatched sample blocks")
    if all(variant in medians for variant in gate.VARIANTS):
        if not (
            medians["embedded-aot"] < medians["node"]
            and medians["embedded-aot"] < medians["core-aot"]
        ):
            reasons.append("embedded-aot median is not below both baselines")
    else:
        reasons.append("incomplete warm measured samples")
    return reasons


def _metric_block(rows, metric, fixture, phase, round_no):
    variants = [v for v in gate.VARIANTS if any(r["variant"] == v for r in rows)]
    variants += sorted({r["variant"] for r in rows} - set(variants))
    stats = []
    for variant in variants:
        variant_rows = [r for r in rows if r["variant"] == variant]
        warmups = [r for r in variant_rows if r["warmup"]]
        measured = [r for r in variant_rows if not r["warmup"]]
        values = [
            r[metric]
            for r in measured
            if r["error"] is None and r[metric] is not None
        ]
        warm_values = [
            r[metric]
            for r in warmups
            if r["error"] is None and r[metric] is not None
        ]
        misses = len(measured) - len(values)
        stats.append(
            {
                "variant": variant,
                "values": values,
                "warm_values": warm_values,
                "warm_count": len(warmups),
                "misses": misses,
            }
        )

    peak = max((max(s["values"]) for s in stats if s["values"]), default=0)
    chart = []
    table = []
    for entry in stats:
        variant = entry["variant"]
        values = entry["values"]
        palette = {
            "node": "#fbbf24",
            "core-aot": "#a78bfa",
            "embedded-aot": "#34d399",
        }
        color = palette.get(variant, "#38bdf8")
        if values:
            low, high = min(values), max(values)
            median = statistics.median(values)
            denom = peak if peak > 0 else 1
            left = low / denom * 100
            width = (high - low) / denom * 100
            bar_width = median / denom * 100
            chart.append(
                f'<div class="row"><span>{_esc(variant)}</span>'
                f'<div class="track"><span class="range" style="left:{left:.2f}%;'
                f'width:{width:.2f}%"></span><span class="bar" style="--bar:{color};'
                f'width:{bar_width:.2f}%"></span></div>'
                f'<span class="mono">median {_num(median)} (range {_num(low)} to {_num(high)})</span></div>'
            )
            outliers = _outliers(values)
            summary = (
                f"<td>{_esc(variant)}</td><td>{len(values)}</td>"
                f"<td>{entry['warm_count']}: {_esc(entry['warm_values']) if entry['warm_values'] else 'n/a'}</td>"
                f"<td>{entry['misses']}</td><td>{_num(low)}</td>"
                f"<td>{_num(median)}</td><td>{_num(high)}</td>"
                f"<td>{len(outliers)}: {_esc(outliers) if outliers else ''}</td>"
            )
        else:
            chart.append(
                f'<div class="row"><span>{_esc(variant)}</span>'
                f'<div class="track"></div><span>no measured samples</span></div>'
            )
            summary = (
                f"<td>{_esc(variant)}</td><td>0</td>"
                f"<td>{entry['warm_count']}: {_esc(entry['warm_values']) if entry['warm_values'] else 'n/a'}</td>"
                f"<td>{entry['misses']}</td><td>n/a</td><td>n/a</td><td>n/a</td><td>0</td>"
            )
        table.append(f"<tr>{summary}</tr>")

    aria = (
        f"{metric} chart for fixture {fixture}, phase {phase}, round {round_no}: "
        "median bars and min to max ranges by variant"
    )
    return (
        f'<figure id="metric-{_esc(metric)}"><figcaption>{_esc(metric)} (independent)</figcaption>'
        f'<div class="chart" role="img" aria-label="{_esc(aria)}">{"".join(chart)}</div>'
        "<table><thead><tr><th>Variant</th><th>Measured n</th><th>Warmups</th>"
        "<th>Misses</th><th>Min</th><th>Median</th><th>Max</th><th>Outliers (retained)</th>"
        f'</tr></thead><tbody>{"".join(table)}</tbody></table></figure>'
    )


def render(rows: list[dict], out: Path) -> None:
    if not isinstance(rows, list):
        raise ValueError("rows must be a list")
    for row in rows:
        if not isinstance(row, dict) or set(row) not in (gate.FIELDS, gate.NATIVE_FIELDS):
            raise ValueError("row does not match the benchmark schema")
    contract = any(str(row["runId"]).startswith("contract-") for row in rows)
    try:
        gate_ok = gate.evaluate_contract(rows) if contract else gate.evaluate(rows)
    except Exception:
        gate_ok = False

    groups = {}
    for row in rows:
        key = (row["fixtureHash"], row["phase"], row["round"])
        groups.setdefault(key, []).append(row)
    ordered = sorted(
        groups.items(),
        key=lambda item: (str(item[0][0]), str(item[0][1]), item[0][2]),
    )

    failed = []
    for round_no in sorted({row["round"] for row in rows}):
        reasons = _round_failure(rows, round_no)
        if reasons:
            failed.append((round_no, reasons))

    parts = [
        "<!doctype html>",
        '<html lang="en"><head><meta charset="utf-8">',
        '<meta name="viewport" content="width=device-width, initial-scale=1">',
        "<title>Pi AOT benchmark charts</title>",
        f"<style>{STYLE}</style></head><body><main>",
        "<h1>Pi AOT benchmark charts</h1>",
        f'<p>{"Synthetic contract only" if contract else "Release gate"}: '
        f'<strong>{"PASS" if gate_ok else "FAIL"}</strong>. '
        f"Rows: {len(rows)}. Independent summaries are grouped by fixture, phase and round; "
        "rows from different groups are never pooled.</p>",
        '<p><a href="#method">Method and definitions</a> · '
        '<a href="#failed-rounds">Failed rounds</a> · '
        '<a href="#raw">Raw rows</a></p>',
        '<section id="method"><h2>Method and definitions</h2>',
        "<p>Warmups are counted and shown separately, excluded from measured statistics. "
        "Misses are measured rows with an error or an unavailable metric. "
        "Outliers use Tukey 1.5 IQR fences and remain in the medians and ranges. "
        "Charts use white text on dark backgrounds and each has a text table alternative. "
        "Raw rows are embedded offline; no historical results are pooled and no external scripts are loaded.</p>",
        "<ul>",
    ]
    for name, description in DEFINITIONS:
        parts.append(f"<li><span class='mono'>{_esc(name)}</span>: {_esc(description)}</li>")
    parts.append(
        "</ul><p>Null metrics are unavailable for that row and are shown as misses; "
        "the error field records the reason when one was recorded.</p></section>"
    )

    parts.append('<section id="failed-rounds"><h2>Failed rounds</h2>')
    if failed:
        parts.append("<ul>")
        for round_no, reasons in failed:
            parts.append(
                f"<li>Failed round {_esc(round_no)}: {_esc('; '.join(reasons))}</li>"
            )
        parts.append("</ul>")
    elif not gate_ok:
        parts.append("<p>Gate failed: check row schema, two independent warm rounds, matching identities and launchers.</p>")
    else:
        parts.append("<p>None.</p>")
    misses = [row for row in rows if _miss(row)]
    if misses:
        parts.append(
            "<table><thead><tr><th>Round</th><th>Variant</th><th>Block</th>"
            "<th>Warmup</th><th>Error</th><th>rpcMs</th></tr></thead><tbody>"
        )
        for row in misses:
            parts.append(
                f"<tr><td>{_esc(row['round'])}</td><td>{_esc(row['variant'])}</td>"
                f"<td>{_esc(row['block'])}</td><td>{_esc(row['warmup'])}</td>"
                f"<td>{_esc(row['error'])}</td><td>{_esc(row['rpcMs'])}</td></tr>"
            )
        parts.append("</tbody></table>")
    parts.append("</section>")

    for index, ((fixture, phase, round_no), group_rows) in enumerate(ordered):
        gid = f"g{index}"
        parts.append(f'<section id="group-{gid}">')
        parts.append(
            f"<h2>Fixture {_esc(fixture)} · phase {_esc(phase)} · round {_esc(round_no)}</h2>"
        )
        identity = []
        for field in (
            "target",
            "pi",
            "bun",
            "adapter",
            "artifact",
            "profileHash",
            "registrationHash",
            "launcher",
            "runId",
            "seed",
        ):
            values = sorted({_esc(row[field]) for row in group_rows})
            if values:
                identity.append(f"{_esc(field)}=<span class='mono'>{', '.join(values)}</span>")
        parts.append(f"<p>{' · '.join(identity)}</p>")
        parts.append(f'<p><a href="#raw-{gid}">raw rows</a></p>')
        for metric in gate.METRIC_FIELDS:
            parts.append(_metric_block(group_rows, metric, fixture, phase, round_no))
        parts.append("</section>")

    parts.append('<section id="raw"><h2>Raw rows</h2>')
    parts.append("<p>Embedded offline input rows by independent group.</p>")
    for index, ((fixture, phase, round_no), group_rows) in enumerate(ordered):
        gid = f"g{index}"
        payload = json.dumps(group_rows, indent=2, sort_keys=True)
        parts.append(
            f'<details id="raw-{gid}"><summary>Raw rows: fixture {_esc(fixture)}, '
            f"phase {_esc(phase)}, round {_esc(round_no)}</summary>"
            f'<pre class="mono">{_esc(payload)}</pre></details>'
        )
    parts.append("</section></main></body></html>")

    out = Path(out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text("\n".join(parts) + "\n", encoding="utf-8")
