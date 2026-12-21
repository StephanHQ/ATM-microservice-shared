#!/usr/bin/env python3
"""Keeps backtest results in experiments/exports/, the folder that is committed.

  results.py archive <run_id | path/to/run_<id>.json>
      Copy the files of one run out of exports/, where later runs overwrite them.
  results.py index
      Rewrite experiments/exports/README.md, the table of all archived runs.

Called by bt.sh. Needs nothing but the standard library.
"""
import csv
import json
import shutil
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
WORK_DIR = REPO / "exports"
ARCHIVE = REPO / "experiments" / "exports"
RUN_RECORDS = REPO / "experiments" / "runs"

# One trade label can be longer than the csv module's default field limit.
csv.field_size_limit(10_000_000)


def archive(run):
    manifest_path = Path(run) if run.endswith(".json") else WORK_DIR / f"run_{run}.json"
    if not manifest_path.is_file():
        sys.exit(f"no manifest at {manifest_path}")
    manifest = json.loads(manifest_path.read_text())
    run_id = manifest["run_id"]
    target = ARCHIVE / run_id
    target.mkdir(parents=True, exist_ok=True)

    # All runs with the same label and dates share this one file, a row each.
    summary = f"{manifest['label']}_{manifest['period_start']}_{manifest['period_end']}.csv"
    for name in manifest["files"]:
        source = manifest_path.parent / name
        with open(source, newline="") as f:
            rows = csv.reader(f)
            header = next(rows)
            id_column = header.index("run_id")
            if name == summary:
                own = [row for row in rows if row[id_column] == run_id]
                with open(target / name, "w", newline="") as out:
                    csv.writer(out, lineterminator="\n").writerows([header, *own])
                continue
            first = next(rows, None)
        if first is not None and first[id_column] != run_id:
            sys.exit(
                f"{name} now belongs to run {first[id_column]}, not {run_id}: a later run "
                "with the same label and dates has overwritten it"
            )
        shutil.copyfile(source, target / name)

    shutil.copyfile(manifest_path, target / "manifest.json")
    print(f"archived {len(manifest['files'])} files to {target.relative_to(REPO)}")


def note_for(manifest):
    record = RUN_RECORDS / f"{manifest['run_id']}.json"
    parts = [json.loads(record.read_text()).get("note") if record.is_file() else None]
    parts += [manifest.get("note"), *manifest.get("problems", [])]
    return " ".join(p.strip().rstrip(".") + "." for p in parts if p).replace("|", "/")


def shown(value, pattern):
    """The engine reports no value for some statistics, e.g. without any losing trade."""
    return "–" if value is None else pattern.format(value)


def before_fees(run_id):
    """Average result of a trade, % of the position, without its fees. None without a trade list."""
    for path in (ARCHIVE / run_id).glob("trade_exits*.csv"):
        with open(path, newline="") as f:
            rows = csv.reader(f)
            column = next(rows).index("pnl_pct")
            results = [float(row[column]) for row in rows]
        return sum(results) / len(results) if results else None


def table(manifests):
    lines = [
        "| Run | Strategy | Version | Nautilus | Period | Trades | Before fees | PnL (USD) | Max drawdown | Status | Notes |",
        "|---|---|---|---|---|--:|--:|--:|--:|---|---|",
    ]
    for m in manifests:
        stats = m["stats"]
        status = m.get("state") or ("incomplete" if m.get("problems") else "done")
        cells = [
            f"[{m['run_id']}]({m['run_id']}/)",
            f"{m['strategy']}<br>`{m['label']}`",
            f"`{m['strategy_version']}`",
            m["engine_version"],
            f"{m['period_start']} to {m['period_end']}",
            shown(stats["round_trips"], "{:,}"),
            shown(before_fees(m["run_id"]), "{:+.3f} %"),
            shown(stats["total_pnl_usd"], "{:,.0f}"),
            shown(stats["max_dd_pct"], "{:,.1%}"),
            status if status == "done" else f"**{status}**",
            note_for(m),
        ]
        lines.append("| " + " | ".join(cells) + " |")
    return "\n".join(lines)


def index():
    manifests = [json.loads(p.read_text()) for p in ARCHIVE.glob("*/manifest.json")]
    adhoc = [m for m in manifests if m["run_id"].startswith("adhoc-")]
    numbered = [m for m in manifests if m not in adhoc]
    newest_first = {"key": lambda m: m["run_id"], "reverse": True}

    text = f"""# Backtest results

<!-- Written by `scripts/bt/bt.sh index`. Edits by hand are lost. -->

One folder per run. `manifest.json` in it names the strategy, its version, all settings and the
files. Every row of every CSV ends with `run_id`, `strategy`, `strategy_version` and
`engine_version`, so a file still says where it came from after it has been copied elsewhere.

**Version** is the date and commit of the strategy code. `2026-12-19-75035e8` can be restored with
`git checkout 75035e8`. `-dirty` means the code also had edits that were not committed, and
`unrecorded` that nobody noted the version. Neither can be restored exactly.

**Before fees** is what the average trade made, as a share of its position. Bybit takes 0.075 to
0.11 % per round trip, so a strategy needs clearly more than that.

**Void** and **invalid** runs are kept for the record. Don't use their numbers.

**Runs before mid-June 2026 charged no trading fees**: run011 to run018, and all from May to
2026-06-06 under "Other runs". Their profits are not real.

**Runs up to run028** differ from later ones in more ways. Don't compare them directly:
- Funding costs are only in run019 to run022.
- `cctr` and `cctr_zone_fib` left entry orders waiting after the trade they belonged to was over.
- Up to run025 there was no open interest, and every bar of these two carried the OBV of the bar
  before.
- The trade lists of `cctr_zone_fib` and `range_trading` have no direction, label or stop, also up to
  run032.
- `range_trading` closed nothing at its targets inside the range, also up to run035. The exchange
  refused those orders.

## Numbered runs

{table(sorted(numbered, **newest_first))}

## Other runs

{table(sorted(adhoc, **newest_first))}
"""
    if (ARCHIVE / "history.csv").is_file():
        text += """
## Older runs without trade files

[history.csv](history.csv) has the totals of every run recorded on the first laptop up to
2026-07-18, including the many whose trade files were overwritten by a later run. Those before
mid-June have no trading fees either.
"""
    (ARCHIVE / "README.md").write_text(text)
    print(f"indexed {len(manifests)} runs in {(ARCHIVE / 'README.md').relative_to(REPO)}")


if __name__ == "__main__":
    args = sys.argv[1:]
    if len(args) == 2 and args[0] == "archive":
        archive(args[1])
    elif args == ["index"]:
        index()
    else:
        sys.exit(__doc__)
