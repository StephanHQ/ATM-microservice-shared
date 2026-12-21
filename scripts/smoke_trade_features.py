#!/usr/bin/env python3
"""Smoke test for CCTR per-trade feature CSV.

Usage:
    python scripts/smoke_trade_features.py trade_features_cctr_*.csv

Accepts one or more CSV paths.  Prints per-column null counts, exit_type
breakdown, MAE/MFE summary, and tier × direction breakdown.
Exits 1 if any assertion fails.
"""

import sys
import pandas as pd


def run(paths: list[str]) -> int:
    frames = []
    for p in paths:
        try:
            frames.append(pd.read_csv(p, low_memory=False))
        except Exception as e:
            print(f"ERROR loading {p}: {e}", file=sys.stderr)
            return 1

    if not frames:
        print("ERROR: no CSV files provided", file=sys.stderr)
        return 1

    df = pd.concat(frames, ignore_index=True)
    n = len(df)
    print(f"\n=== trade_features smoke test  ({n} rows from {len(paths)} file(s)) ===\n")

    # 1. Per-column null counts
    nulls = df.isnull().sum()
    null_cols = nulls[nulls > 0]
    if not null_cols.empty:
        print("Null counts per column:")
        print(null_cols.to_string())
    else:
        print("No null values found.")
    print()

    # 2. Exit type breakdown
    if "exit_reason" in df.columns:
        breakdown = df.groupby("exit_reason", dropna=False).agg(
            count=("trade_id", "count"),
            mean_pnl=("realized_pnl", "mean"),
        ).sort_values("count", ascending=False)
        print("Exit type breakdown:")
        print(breakdown.to_string())
        print()

    # 3. MAE/MFE summary
    for col in ["mae_pct", "mfe_pct"]:
        if col in df.columns:
            s = df[col].describe(percentiles=[0.25, 0.75, 0.95])
            print(f"{col}: mean={s['mean']:.4f}  p25={s['25%']:.4f}  p75={s['75%']:.4f}  p95={s['95%']:.4f}")
    print()

    # 4. Tier × direction breakdown
    if "tier" in df.columns and "direction" in df.columns:
        td = df.groupby(["tier", "direction"], dropna=False)["trade_id"].count().rename("count")
        print("Tier × Direction:")
        print(td.to_string())
        print()

    # 5. Assertions
    failures = []
    if "mfe_pct" in df.columns:
        bad = (df["mfe_pct"] < 0).sum()
        if bad > 0:
            failures.append(f"mfe_pct has {bad} negative values")
    if "mae_pct" in df.columns:
        bad = (df["mae_pct"] < 0).sum()
        if bad > 0:
            failures.append(f"mae_pct has {bad} negative values")
    if "bars_held" in df.columns:
        bad = (df["bars_held"] < 1).sum()
        if bad > 0:
            failures.append(f"bars_held has {bad} values < 1")

    if failures:
        print("ASSERTIONS FAILED:")
        for f in failures:
            print(f"  - {f}")
        return 1

    print("All assertions passed.")
    return 0


if __name__ == "__main__":
    if len(sys.argv) < 2:
        print(f"Usage: {sys.argv[0]} <trade_features_cctr_*.csv> ...", file=sys.stderr)
        sys.exit(1)
    sys.exit(run(sys.argv[1:]))
