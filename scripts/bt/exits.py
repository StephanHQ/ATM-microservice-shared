#!/usr/bin/env python3
"""Judges the entries of a backtest apart from its exits. Made for the CCTR study.

For anything new use the quick check, which takes seconds: python3 research/check.py <run_id>

  python3 scripts/bt/exits.py <run_id> [--from 2021-12-09] [--to 2024-12-31] [--days 7]

Follows price on every raw trade after each entry of the run and answers two questions:

1. How often does price run 2, 5, 10 ... 100 times the risk before it reaches the stop? Big
   winners alone prove nothing, a coin flip gets 10 times its risk in one of 11 cases. So the same
   is counted for random entries: same side, same stop distance, 1 to 30 minutes later.
2. What would the entries have earned with other exits, after fees?

The list of exits is fixed on purpose (H020 and H025 in experiments/hypotheses.md): the best of many
exits, chosen afterwards, always looks good. Every trade ends after one day at the latest, with
--days 7 after a week.

Needs numpy, pandas, pyarrow and numba, and the catalog the run used. Five years take a few
minutes.
"""
import argparse
import json
from datetime import date, timedelta
from functools import lru_cache
from multiprocessing import Pool
from pathlib import Path

import numpy as np
import pandas as pd
import pyarrow.parquet as pq
from numba import njit

RUNS = Path(__file__).resolve().parents[2] / "experiments" / "exports"
MINUTE = 60_000
DAY = 24 * 60 * MINUTE
OFF = np.inf  # switches a rule off
MULTIPLES = [2, 5, 10, 20, 50, 100]


def exits(risk, range_5m, range_10m):
    """Distances from the entry price: take half, stop to entry, take the rest, trail by, trail from."""
    rules = {
        "half at the 5-min range, stop to entry, rest at the 10-min range":
            (range_5m, range_5m, range_10m, OFF, OFF),
        "half at the 5-min range, stop to entry, rest trails 2 ranges":
            (range_5m, range_5m, OFF, 2 * range_5m, range_5m),
        "nothing early, stop to entry after 1 range, trails 3 ranges":
            (OFF, range_5m, OFF, 3 * range_5m, range_5m),
        "everything at 10 times the risk":
            (OFF, OFF, 10 * risk, OFF, OFF),
        "everything at 50 times the risk":
            (OFF, OFF, 50 * risk, OFF, OFF),
        "no target, closed at the end":
            (OFF, OFF, OFF, OFF, OFF),
        "half at the 5-min range, stop stays, rest trails 3 ranges":
            (range_5m, OFF, OFF, 3 * range_5m, range_5m),
    }
    if np.isnan(range_5m).any():  # only CCTR writes its ranges into the trade list
        rules = {name: distances for name, distances in rules.items() if "range" not in name}
    return rules


@njit(cache=True)
def follow(ts, px, rows, hold, side, risk, half, to_entry, target, trail, trail_from):
    """Result as a share of the entry price, the part closed at a target, and the best gain.

    A stop fills at the next traded price. A target fills at its own price, once price trades
    beyond it.
    """
    out = np.empty((len(rows), 3))
    for j, row in enumerate(rows):
        entry, end = px[row], ts[row] + hold
        stop, left, result, at_target, gain, best = -risk[j], 1.0, 0.0, 0.0, 0.0, 0.0
        for i in range(row + 1, len(px)):
            if ts[i] > end:
                break
            gain = side[j] * (px[i] - entry)
            if gain <= stop:
                break
            if left == 1.0 and gain > half[j]:
                left = at_target = 0.5
                result = 0.5 * half[j]
            if gain > target[j]:
                result += left * target[j]
                at_target += left
                left = 0.0
                best = max(best, gain)
                break
            best = max(best, gain)
            if best > to_entry[j]:
                stop = max(stop, 0.0)
            if best >= trail_from[j]:
                stop = max(stop, best - trail[j])
        out[j] = ((result + left * gain) / entry, at_target, best)
    return out


def price_changes(ts, px):
    changed = np.diff(px, prepend=0.0) != 0.0
    return ts[changed], px[changed]


@lru_cache(maxsize=16)
def raw_trades(folder, day):
    """Time (ms) and price of every price change on this day."""
    parts = [(np.empty(0, np.int64), np.empty(0))]
    for path in sorted(folder.glob(f"{day}T*.parquet")):
        table = pq.read_table(path, columns=["ts_event", "price"])
        ts, px = table["ts_event"].to_numpy().astype(np.int64) // 1_000_000, []
        for chunk in table["price"].chunks:  # 128-bit integers, scaled by 1e16
            raw = np.frombuffer(chunk.buffers()[1], "<u8").reshape(-1, 2).astype(float)
            raw = raw[chunk.offset : chunk.offset + len(chunk)]
            px.append(np.round((raw[:, 0] + raw[:, 1] * 2.0**64) / 1e16, 4))
        parts.append(price_changes(ts, np.concatenate(px)))
    return tuple(np.concatenate(column) for column in zip(*parts))


def one_day(job):
    """Follows the entries of one day, and as many random ones, with every exit."""
    folder, day, entries, days = job
    window = [raw_trades(folder, day + timedelta(days=n)) for n in range(days + 1)]
    ts, px = price_changes(*(np.concatenate(column) for column in zip(*window)))
    moment = entries.entry_ts_ms.to_numpy()
    later = np.random.default_rng(day.toordinal()).integers(MINUTE, 30 * MINUTE, len(entries))
    side = entries.side.to_numpy()
    off = np.full(len(entries), OFF)

    out = {"day": np.full(len(entries), day.toordinal())}
    for kind, when in (("run", moment), ("random", moment + later)):
        rows = np.maximum(np.searchsorted(ts, when, side="right") - 1, 0)
        risk = entries.sl_distance_pct.to_numpy() * px[rows]
        ranges = entries.acr_5m.to_numpy(), entries[["acr_5m", "acr_10m"]].max(axis=1).to_numpy()
        out[kind, "risk"] = risk / px[rows]
        out[kind, "multiple"] = follow(ts, px, rows, days * DAY, side, risk, off, off, off, off, off)[:, 2] / risk
        for name, rules in exits(risk, *ranges).items():
            rules = [np.broadcast_to(rule, len(entries)).astype(float) for rule in rules]
            result = follow(ts, px, rows, days * DAY, side, risk, *rules)
            out[kind, name, "result"], out[kind, name, "at target"] = result[:, 0], result[:, 1]
    return pd.DataFrame(out)


def mean_and_error(values, groups):
    """Trades of the same time are not independent of each other, so the error is per group."""
    mean = values.mean()
    by_group = np.bincount(groups - groups.min(), weights=values - mean)
    return mean, np.sqrt((by_group**2).sum()) / len(values)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    parser.add_argument("run")
    parser.add_argument("--from", dest="start", type=date.fromisoformat, default=date.min)
    parser.add_argument("--to", dest="end", type=date.fromisoformat, default=date.max)
    parser.add_argument("--days", type=int, default=1, help="a trade ends after this many days")
    args = parser.parse_args()

    manifest = json.loads((RUNS / args.run / "manifest.json").read_text())
    config = manifest["config"]
    taker = config["instrument"].get("taker_fee_pct", 0.00055)
    maker = config["instrument"].get("maker_fee_pct", 0.0002)
    folder = Path(config["data"]["catalog_path"]) / "data" / "trades" / manifest["instrument"]

    path = next((RUNS / args.run).glob("trade_entries*.csv"))
    columns = ["entry_ts_ms", "direction", "sl_distance_pct", "acr_5m", "acr_10m"]
    entries = pd.read_csv(path, usecols=columns).dropna(subset=["direction", "sl_distance_pct"])
    entries["date"] = pd.to_datetime(entries.entry_ts_ms, unit="ms").dt.date
    entries = entries[(entries.date >= args.start) & (entries.date <= args.end)]
    if entries.empty:
        raise SystemExit(f"{args.run} has no trades with a direction and a stop in this period. Lists written "
                         "before 2026-12-19 only have them for CCTR: repeat the run.")
    entries["side"] = np.where(entries.direction.str.lower() == "long", 1.0, -1.0)

    jobs = [(folder, day, group, args.days) for day, group in entries.groupby("date")]
    with Pool() as pool:
        # Neighbouring days go to the same process, which then reads their trades only once.
        trades = pd.concat(pool.imap(one_day, jobs, chunksize=args.days + 3), ignore_index=True)

    percent = 100
    group = 1 if args.days == 1 else 4 * args.days  # days. Long trades overlap much longer
    groups = trades["day"].to_numpy() // group
    risk = trades["run", "risk"].median()
    print(f"{args.run}, {manifest['strategy']}: {len(trades):,} entries on {len(jobs):,} days, "
          f"{entries.date.min()} to {entries.date.max()}")
    print(f"Median risk {percent * risk:.3f} % of the price. A loser pays {percent * 2 * taker:.3f} % "
          f"in fees, a winner {percent * (taker + maker):.3f} % (its target is a limit order). "
          f"Trades end after {args.days} day{'s' * (args.days > 1)} at the latest.\n")

    print("Reaches this multiple of its risk before the stop, %")
    print(f"{'':10}{'entries':>9}{'random':>9}{'difference':>16}{'coin flip':>11}{'needed for the fees':>21}")
    for k in MULTIPLES:
        run, random = (trades[kind, "multiple"].to_numpy() >= k for kind in ("run", "random"))
        lead, error = mean_and_error(run.astype(float) - random, groups)
        loss, win = risk + 2 * taker, k * risk - taker - maker
        needed = f"{percent * loss / (loss + win):.1f}" if win > 0 else "impossible"
        print(f"{k:4d} times{percent * run.mean():9.2f}{percent * random.mean():9.2f}"
              f"{percent * lead:+9.2f} ± {percent * error:.2f}{percent / (k + 1):11.1f}{needed:>21}")

    print("\nResult per trade, % of the position")
    print(f"{'':66}{'before fees':>17}{'random':>9}{'after fees':>12}{'t':>7}{'won':>6}")
    for name in exits(0.0, entries.acr_5m.to_numpy(), entries.acr_10m.to_numpy()):
        gross = trades["run", name, "result"].to_numpy()
        at_target = trades["run", name, "at target"].to_numpy()
        net = gross - taker - at_target * maker - (1 - at_target) * taker
        before, error = mean_and_error(gross, groups)
        after, after_error = mean_and_error(net, groups)
        random = trades["random", name, "result"].mean()
        print(f"{name:66}{percent * before:+8.4f} ± {percent * error:.4f}{percent * random:+9.4f}"
              f"{percent * after:+12.4f}{after / after_error:7.1f}{percent * (net > 0).mean():5.0f}%")


if __name__ == "__main__":
    main()
