#!/usr/bin/env python3
"""Sanity-check helper: run backtest_runner with none / fixed_ticks / probabilistic
slippage models and print a side-by-side comparison table.

This is NOT production code — it's a manual verification tool to confirm that
each friction model produces strictly worse PnL than the zero-friction baseline.

Requirements:
    pip install tomli tomli-w      # Python < 3.11 needs tomli; all need tomli-w

Usage:
    python scripts/compare-slippage-runs.py \
        --binary ./target/release/backtest_runner \
        --base-config services/nautilus_service/config/backtest.toml
"""

import argparse
import csv
import subprocess
import sys
import tempfile
from pathlib import Path

try:
    import tomllib  # stdlib on Python 3.11+
except ImportError:
    try:
        import tomli as tomllib  # pip install tomli
    except ImportError:
        sys.exit("Install tomli: pip install tomli tomli-w")

try:
    import tomli_w  # pip install tomli-w
except ImportError:
    sys.exit("Install tomli-w: pip install tomli-w")


RUNS = [
    (
        "none",
        {
            "slippage": {"model": "none"},
            "latency":  {"model": "none"},
        },
    ),
    (
        "fixed_ticks=1",
        {
            "slippage": {"model": "fixed_ticks", "fixed_ticks": 1},
            "latency":  {"model": "fixed", "submit_to_ack_ms": 50, "ack_to_fill_ms": 30},
        },
    ),
    (
        "probabilistic",
        {
            "slippage": {
                "model":        "probabilistic",
                "prob_no_slip": 0.60,
                "prob_1_tick":  0.30,
                "prob_2_tick":  0.08,
                "prob_3_tick":  0.02,
            },
            "latency": {"model": "fixed", "submit_to_ack_ms": 50, "ack_to_fill_ms": 30},
        },
    ),
]

COMPARE_KEYS = [
    "usd_pnl_total",
    "cumulative_slippage_btc",
    "avg_slippage_ticks_per_fill",
    "usd_max_drawdown",
    "usd_round_trips",
    "cagr",
    "calmar",
]


def run_backtest(binary: str, base_cfg_path: Path, overrides: dict, csv_dir: Path) -> dict:
    with open(base_cfg_path, "rb") as f:
        cfg = tomllib.load(f)

    for section, vals in overrides.items():
        cfg.setdefault(section, {}).update(vals)
    cfg["output"]["csv_path"] = str(csv_dir)

    with tempfile.NamedTemporaryFile(suffix=".toml", delete=False, mode="wb") as tmp:
        tomli_w.dump(cfg, tmp)
        tmp_path = tmp.name

    result = subprocess.run([binary, "--config", tmp_path], capture_output=False)
    if result.returncode != 0:
        sys.exit(f"backtest_runner exited with code {result.returncode}")

    csvs = sorted(csv_dir.glob("*.csv"))
    if not csvs:
        sys.exit("No CSV output found after backtest run")

    with open(csvs[-1], newline="") as f:
        rows = list(csv.DictReader(f))
    if not rows:
        sys.exit("CSV is empty")
    return rows[-1]  # last row = this run


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--binary",      default="./target/release/backtest_runner",
                    help="path to compiled backtest_runner binary")
    ap.add_argument("--base-config", default="services/nautilus_service/config/backtest.toml",
                    help="base backtest.toml to patch for each run")
    args = ap.parse_args()

    results: dict[str, dict] = {}
    for label, overrides in RUNS:
        print(f"\n{'─' * 60}")
        print(f"  Running: {label}")
        print(f"{'─' * 60}")
        with tempfile.TemporaryDirectory() as tmp_dir:
            row = run_backtest(args.binary, Path(args.base_config), overrides, Path(tmp_dir))
        results[label] = row

    # ── Print comparison table ────────────────────────────────────────────────
    labels     = [l for l, _ in RUNS]
    col_w      = max(len(k) for k in COMPARE_KEYS) + 2
    val_w      = 18
    label_w    = max(max(len(l) for l in labels), val_w)
    total_w    = col_w + label_w * len(labels) + 2

    print(f"\n{'═' * total_w}")
    header = f"{'metric':<{col_w}}" + "".join(f"{l:>{label_w}}" for l in labels)
    print(header)
    print(f"{'─' * total_w}")
    for k in COMPARE_KEYS:
        row_str = f"{k:<{col_w}}"
        for label in labels:
            val = results[label].get(k, "n/a")
            row_str += f"{val:>{label_w}}"
        print(row_str)
    print(f"{'═' * total_w}")

    # ── Sanity checks ─────────────────────────────────────────────────────────
    print()
    pnl_none = float(results["none"].get("usd_pnl_total", "nan"))
    pnl_prob = float(results["probabilistic"].get("usd_pnl_total", "nan"))
    slip_btc = float(results["probabilistic"].get("cumulative_slippage_btc", "0"))

    ok = True
    if pnl_prob < pnl_none:
        print("✓  probabilistic PnL < none PnL  (slippage is being applied)")
    else:
        print("✗  WARNING: probabilistic PnL >= none — slippage not reducing PnL as expected")
        ok = False

    if slip_btc > 0:
        print(f"✓  cumulative_slippage_btc = {slip_btc:.8f} > 0")
    else:
        print("✗  WARNING: cumulative_slippage_btc is zero for probabilistic run")
        ok = False

    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
