#!/usr/bin/env python3
"""Adds the volume profile of every day until the end of 2024 to the catalog, for the chart window.

    python3 scripts/write_daily_profiles.py        (a few seconds)

The value areas in DailyProfileEvent are wrong, and so are many days of 2022, see points 8 and 9 in
.claude/rules/backtest-engine.md. This calculates the profiles from the prices of the quick check. They
go into a folder of their own, DailyVolumeProfile. Files that are in the catalog already never change.

Shape and score follow daily_context.rs. With the stored value areas and the same rounding of prices they
come out as stored on all 1,630 days that the aggregator read right.
"""

import sys
from pathlib import Path

import numpy as np
import pandas as pd
import pyarrow as pa
import pyarrow.parquet as pq
from numba import njit

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "research"))
from market import CATALOG, INSTRUMENT, Market, rows_at  # noqa: E402

FOLDER = CATALOG / "data/custom/DailyVolumeProfile"


@njit(cache=True)
def half_dollars(time, price, buy, sell):
    """Price and volume of every traded $0.50, and whether it was traded in a single half hour only."""
    first = price.min() // 5
    volume = np.zeros(price.max() // 5 - first + 1)
    half_hours = np.zeros(len(volume), np.int64)  # one bit for each, counted from the first trade
    for i in range(len(price)):
        row = price[i] // 5 - first
        volume[row] += buy[i] + sell[i]
        half_hours[row] |= 1 << ((time[i] - time[0]) // 1_800_000)
    rows = np.flatnonzero(half_hours)
    single = half_hours[rows] & (half_hours[rows] - 1) == 0
    return (first + rows) / 2, volume[rows], single


def shape(volume):
    """Where the volume is: "P" at the top, "b" at the bottom, "B" in two places, otherwise "D"."""
    half, most = len(volume) // 2, volume.max()
    peaks = volume[:half].max(initial=0), volume[half:].max()
    if min(peaks) >= 0.6 * most and volume[max(half - 1, 0) : half + 1].min() <= 0.35 * most:
        return "B"
    highest = np.flatnonzero(volume == most)[-1] / max(len(volume) - 1, 1)
    return "P" if highest >= 0.66 else "b" if highest <= 0.33 else "D"


def score(day, before):
    """Score of a day from -5 to 5, its label and its reasons. `before` are the days before it."""
    points, reasons = 0, []

    def add(value, reason):
        nonlocal points
        points += value
        reasons.append(reason)

    if before:
        last = before[-1]
        if day.open > last.vah:
            add(1, "Open above prior VAH")
        elif day.open < last.val:
            add(-1, "Open below prior VAL")
        else:
            add(0, "Open inside prior value")
        if day.close > last.vah:
            add(2, "Close accepted above VAH")
        elif day.close < last.val:
            add(-2, "Close accepted below VAL")
        if day.poc > last.poc * 1.005:
            add(1, "POC migrating higher")
        elif day.poc < last.poc * 0.995:
            add(-1, "POC migrating lower")
    else:
        add(0, "No prior day")
    if day.prints_below > day.prints_above:
        add(1, "Single-print buying tail")
    elif day.prints_above > day.prints_below:
        add(-1, "Single-print selling tail")
    if len(before) >= 3:
        drift = (day.vah + day.val) / (before[-3].vah + before[-3].val) - 1
        if drift > 0.01:
            add(1, "Value migrating up")
        elif drift < -0.01:
            add(-1, "Value migrating down")

    points = max(-5, min(5, points))
    strength = "Strong" if abs(points) >= 4 else "Moderate"
    label = f"{strength} {'Bullish' if points > 0 else 'Bearish'}" if points else "Neutral/Balanced"
    return points, label, "; ".join(reasons)


def describe(market, days):
    """Adds shape and score to a table with `start`, `time`, `poc`, `vah` and `val` of every day."""
    days = days.merge(market.candles("1D")[["time", "open", "close"]], on="time")
    edges = np.append(rows_at(market.time, days.start.to_numpy()), len(market.time))
    tape, facts = (market.time, market.price, market.buy, market.sell), []
    for day, a, b in zip(days.itertuples(), edges, edges[1:]):
        price, volume, single = half_dollars(*(column[a:b] for column in tape))
        facts.append((shape(volume), (single & (price > day.vah)).sum(), (single & (price < day.val)).sum()))
    days[["profile_shape", "prints_above", "prints_below"]] = facts
    rows = list(days.itertuples())
    days[["context_score", "context_label", "context_reasons"]] = [score(day, rows[:k]) for k, day in enumerate(rows)]
    return days


def main():
    market = Market.load()
    days = describe(market, market.profiles.rename(columns={"value_high": "vah", "value_low": "val"}))
    first, last = (f"{pd.Timestamp(ms, unit='ms'):%Y-%m-%dT%H-%M-%S}-000000000Z" for ms in days.time.iloc[[0, -1]])
    path = FOLDER / f"{first}_{last}.parquet"
    if path.exists():
        raise SystemExit(f"Nothing written, the file exists: {path}")
    days = days.assign(instrument_id=INSTRUMENT, ts_event=days.time.to_numpy(np.uint64) * np.uint64(1_000_000))
    columns = ["instrument_id", "ts_event", "poc", "vah", "val", "profile_shape"]
    columns += ["context_score", "context_label", "context_reasons"]
    path.parent.mkdir(exist_ok=True)
    pq.write_table(pa.Table.from_pandas(days[columns], preserve_index=False), path)
    print(f"{len(days):,} days written to {path}")


if __name__ == "__main__":
    main()
