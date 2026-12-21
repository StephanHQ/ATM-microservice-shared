#!/usr/bin/env python
"""Audit the Phase-2 SFP sweep census against bars rebuilt from the RAW TAPE.

Verifies that every event in `exports/sfp_census/<run>/data/custom/SfpSweepEvent/`
is a real sweep of the level it claims — independently of the engine that wrote it.
The census is the SFP program's primary research artifact; nothing downstream is
worth running if the events are not what they say they are.

Independence is the point. The census stores the engine's own view of the bar
(bar_open/high/low/close). This script does NOT trust those: it re-aggregates 1m
bars straight from the trades catalog and checks the census against them. Group A
would pass trivially if we compared the census to itself.

Usage:
    python scripts/audit_sfp_census.py [--census DIR] [--month 2024-08]

Exit code 0 = all checks passed.

── The two conventions this script exists to pin ────────────────────────────────

Both were gotten WRONG on the first attempt, and both failed loudly rather than
subtly, which is the only reason they were caught. Phase 3 builds a forward-return
panel keyed on these events; if it re-derives bars with either default, it silently
compares each sweep against the WRONG BAR:

  1. label="right"  — Nautilus bars are CLOSE-labelled: ts_event is the END of the
     interval. polars `group_by_dynamic` defaults to label="left". Getting this
     wrong joins every event to the bar AFTER it. Measured cost here: 338/358
     phantom "violations" — but in a forward-return panel it does not error, it
     just leaks one bar of future into P(T), in the favourable direction.
  2. closed="right" — the engine's interval is (t-1m, t], not [t-1m, t). A trade
     landing exactly on the boundary ns belongs to the EARLIER bar. Cf. commit
     1ff8087 ("attribute threshold-crossing tick to the new bar"). Rare — it moved
     exactly 1 of 358 events — but it is a real, silent, one-tick lookahead.

The price decoder is reused from verify_tape.py (Phase 1): Nautilus stores Price
as raw i128 fixed-point in a FixedSizeBinaryArray. SCALE is asserted, not assumed —
a wrong scale is otherwise a plausible-looking number.
"""
from __future__ import annotations

import argparse
import glob
import os
import sys

import numpy as np
import polars as pl
import pyarrow.parquet as pq

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from verify_tape import _i128_parts, to_float  # noqa: E402

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TRADES = "/Volumes/ATM_project/nautilus_catalog/data/trades/BTCUSD-INVERSE.BYBIT"
DEFAULT_CENSUS = f"{REPO}/exports/sfp_census/sanity"

# Nautilus high-precision mode: i128 raw / 1e16.
SCALE = 10**16
# price_precision = 1 (0.5 tick) → half a tick of slack.
TOL = 0.51
# Must match the strategy's break_pct.
BREAK_PCT = 0.002


def tape_bars(month: str) -> pl.DataFrame:
    files = sorted(glob.glob(f"{TRADES}/{month}-*.parquet"))
    if not files:
        sys.exit(f"no trade files for {month} under {TRADES}")
    tb = pq.ParquetDataset(files).read(columns=["price", "ts_event"])
    lo, hi = _i128_parts(tb.column("price"))
    px = to_float(lo, hi, SCALE)
    med = float(np.median(px))
    if not 1_000 < med < 500_000:
        sys.exit(f"i128 scale looks wrong: median price {med} — check SCALE")
    print(f"tape: {len(px):,} trades over {len(files)} days, median {med:,.1f} (scale 1e16 verified)")
    t = (
        pl.DataFrame({"px": px, "ts": tb.column("ts_event").to_numpy()})
        .with_columns(pl.from_epoch("ts", time_unit="ns").alias("t"))
        .sort("t")
    )
    # closed="right", label="right" — see the module docstring. Do not "simplify".
    return t.group_by_dynamic("t", every="1m", closed="right", label="right").agg(
        [
            pl.col("px").max().alias("h"),
            pl.col("px").min().alias("l"),
            pl.col("px").last().alias("c"),
        ]
    )


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--census", default=DEFAULT_CENSUS)
    ap.add_argument("--month", default="2024-08")
    a = ap.parse_args()

    files = glob.glob(f"{a.census}/data/custom/SfpSweepEvent/*.parquet")
    if not files:
        sys.exit(f"no census parquet under {a.census}")
    cen = pl.concat([pl.read_parquet(f) for f in files])
    bars = tape_bars(a.month)
    print(f"independent 1m bars rebuilt from tape: {len(bars):,}")

    j = cen.with_columns(
        pl.from_epoch("ts_event", time_unit="ns").dt.truncate("1m").alias("t")
    ).join(bars, on="t", how="left")
    matched = int(j["c"].is_not_null().sum())
    print(f"census events {len(cen)} | matched to a real tape bar: {matched}\n")
    if matched != len(cen):
        print("FAIL  some events have no tape bar — wrong --month, or a fabricated ts")
        return 1

    fails = 0

    def chk(name: str, expr: pl.Expr) -> None:
        nonlocal fails
        n = len(j.filter(expr))
        fails += n > 0
        print(f"{'PASS' if n == 0 else 'FAIL'}  {name:<52} violations={n}")

    b = pl.col("swept_boundary")
    short, long = pl.col("side") == "short", pl.col("side") == "long"

    print("A. the census's stored bar == the real tape bar")
    chk("bar_high  == tape high", (pl.col("bar_high") - pl.col("h")).abs() > TOL)
    chk("bar_low   == tape low", (pl.col("bar_low") - pl.col("l")).abs() > TOL)
    chk("bar_close == tape close", (pl.col("bar_close") - pl.col("c")).abs() > TOL)

    print("\nB. every event is a REAL poke of the level it claims")
    chk("short: tape high >= boundary", short & (pl.col("h") < b - TOL))
    chk("long : tape low  <= boundary", long & (pl.col("l") > b + TOL))
    chk("short: sweep_extreme == tape high", short & ((pl.col("sweep_extreme") - pl.col("h")).abs() > TOL))
    chk("long : sweep_extreme == tape low", long & ((pl.col("sweep_extreme") - pl.col("l")).abs() > TOL))

    print(f"\nC. the arm follows from the real tape close (break_pct={BREAK_PCT})")
    arm = pl.col("arm")
    chk(
        "reclaimed <=> closed back inside",
        (short & (arm == "reclaimed") & (pl.col("c") >= b)) | (long & (arm == "reclaimed") & (pl.col("c") <= b)),
    )
    chk(
        "broke     <=> closed beyond break_pct",
        (short & (arm == "broke") & (pl.col("c") <= b * (1 + BREAK_PCT)))
        | (long & (arm == "broke") & (pl.col("c") >= b * (1 - BREAK_PCT))),
    )
    chk(
        "limbo     <=> closed in the dead band",
        (short & (arm == "limbo") & ~((pl.col("c") >= b) & (pl.col("c") <= b * (1 + BREAK_PCT))))
        | (long & (arm == "limbo") & ~((pl.col("c") <= b) & (pl.col("c") >= b * (1 - BREAK_PCT)))),
    )

    print("\nD. invariants")
    chk("entered => reclaimed", pl.col("entered") & (arm != "reclaimed"))
    chk("entered => divergence present", pl.col("entered") & ~pl.col("div_any"))
    chk("entered => strategy was flat", pl.col("entered") & (pl.col("in_position") | pl.col("exit_bar")))
    chk("arm is one of the three", ~arm.is_in(["reclaimed", "limbo", "broke"]))

    print("\nE. census composition (reported, not gated)")
    print(j.group_by("arm").len().sort("arm").to_pandas().to_string(index=False))
    print(
        f"  entered={int(j['entered'].sum())}  in_position={int(j['in_position'].sum())}  "
        f"exit_bar={int(j['exit_bar'].sum())}"
    )
    # The kill gate counts EPISODES. (range_lo, range_hi) is not episode identity —
    # the boundaries ratchet, so one range mints many tuples. Reported side by side
    # because the gap is the whole reason episode_seq exists.
    eps = j["episode_seq"].n_unique()
    tup = j.group_by(["range_lo", "range_hi"]).len().height
    print(f"  distinct episode_seq={eps}  vs distinct (range_lo,range_hi) tuples={tup}"
          f"  -> tuples overcount episodes {tup / max(eps, 1):.1f}x")

    print(f"\n{'>>> ALL CHECKS PASSED' if fails == 0 else f'>>> {fails} CHECK(S) FAILED'}")
    return 0 if fails == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
