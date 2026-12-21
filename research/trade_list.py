"""Writes every trade of one variant of an idea to a CSV file, counted exactly as on its chart page.

    python3 research/trade_list.py trap_scenarios "1h late, trap fails on two timeframes or more" \\
        --exit "stop 2 %, no target, closed after 1 day" --out experiments/trades/trapped_traders.csv
    python3 research/trade_list.py value_area_signs "week, 4 or 5 signs, to the POC" --out experiments/trades/value_area.csv

One row per trade. Times are UTC, prices are dollars of Bybit's BTCUSD contract:
  signal_utc       when the rule's conditions were met
  opened_utc       the first trade on the tape 0.1 seconds later, which is the entry (a market order)
  side             long or short
  entry_price      the price of that trade
  stop_price       empty if there is no stop
  target_price     empty if there is no target
  closed_utc       when the trade ended
  exit_price       the stop fills at the next traded price, the target at its own price, the closing time at market
  ended_by         stop, target or closing time
  gross            the result per $10,000 before costs: side x (exit_price / entry_price - 1) x 10,000
  fees             Bybit's base fees per $10,000: $5.50 for a market order, $2.00 for a limit order at the target
  funding          funding paid while the trade was open, per $10,000; negative when it was received
  net              gross - fees - funding

The prices can be checked against Bybit's public trade data. The script also prints the results by period, year and
side, as the README shows them.
"""

import argparse
import sys
from pathlib import Path

import numpy as np
import pandas as pd

from chart import HALF, STOPPED, TARGET, TIME, Followed, read_exit
from check import ROOT, mean_and_error, number, read_idea, variants
from market import DAY, TICKS_PER_DOLLAR, Market
from trades import fees, follow_own, funding

ENDED = {STOPPED: "stop", TARGET: "target", TIME: "closing time"}


def utc(ms):
    return pd.to_datetime(ms, unit="ms", utc=True).strftime("%Y-%m-%d %H:%M:%S.%f").str[:-3]


def table(market, idea, name, rule):
    """All trades of the variant, one row each."""
    found = variants(idea.find(market))
    if name not in found:
        raise SystemExit(f"{idea.name} has no variant “{name}”. It has: " + "; ".join(found))
    trades = Followed(market, idea, found[name].reset_index(drop=True), rule)
    test = trades.test
    if (trades.how == HALF).any():
        raise SystemExit("Some trades closed half at a first target. One exit price per row can't show that.")

    # The result again in its three parts, to show the costs. It has to add up to what the chart page counts.
    gross, at_target, _, ended = follow_own(market, test.rows, test.side, *trades.sizes.values(), trades.until)
    fee, paid = fees(at_target), funding(market, test.rows, ended, test.side)
    assert np.array_equal(ended, trades.ended) and np.allclose(gross - fee - paid, trades.net, equal_nan=True)

    side, price = test.side, test.price.astype(float)
    level = lambda size, way: np.where(size > 0, price * (1 + way * side * size / 1e4), np.nan)
    target = level(trades.sizes["target"], 1)
    exit_price = np.where(trades.how == TARGET, target, market.price[ended] / TICKS_PER_DOLLAR)
    frame = pd.DataFrame({
        "signal_utc": utc(test.moments),
        "opened_utc": utc(test.start),
        "side": np.where(side > 0, "long", "short"),
        "entry_price": price,
        "stop_price": level(trades.sizes["stop"], -1),
        "target_price": target,
        "closed_utc": utc(trades.end),
        "exit_price": exit_price,
        "ended_by": [ENDED[how] for how in trades.how],
        "gross": gross,
        "fees": fee,
        "funding": paid,
        "net": trades.net,
    })
    # The gross result follows from the two prices.
    from_prices = side * (exit_price / price - 1) * 1e4
    assert np.abs(from_prices - gross).max() < 0.01, np.abs(from_prices - gross).max()
    blocks = test.start // max(DAY, 4 * trades.length)
    return frame, blocks, test.second


def summary(frame, blocks, second, split):
    """The numbers the README shows, from the rows of the file."""
    net = frame.net.to_numpy()
    rows = [("all", np.ones(len(net), bool)), (f"before {split}", ~second), (f"from {split} on", second)]
    years = pd.to_datetime(frame.opened_utc).dt.year.to_numpy()
    rows += [(str(year), years == year) for year in sorted(set(years))]
    rows += [(side, (frame.side == side).to_numpy()) for side in ("long", "short")]
    for label, part in rows:
        mean, error = mean_and_error(net[part], blocks[part])
        print(f"  {label:>18}: {part.sum():>5,} trades, {np.mean(net[part] > 0):4.0%} won, {number(mean, error)}")
    won, lost = net[net > 0], net[net <= 0]
    print(f"  winners on average ${won.mean():,.0f}, losers ${-lost.mean():,.0f}; in all ${net.sum():,.0f}")
    print("  ended by: " + ", ".join(f"{how} {count}" for how, count in frame.ended_by.value_counts().items()))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("idea", help="name of a file in research/ideas")
    parser.add_argument("variant", help="the variant's full name, as check.py prints it")
    parser.add_argument("--exit", default="", help='another exit than the idea\'s own, in the words of check.py: "stop 2 %%, no target, closed after 1 day"')
    parser.add_argument("--out", required=True, help="the CSV file to write, for example experiments/trades/x.csv")
    options = parser.parse_args()
    idea = read_idea(options.idea)
    frame, blocks, second = table(Market.load(), idea, options.variant, read_exit(options.exit) if options.exit else None)
    path = Path(options.out)
    path = path if path.is_absolute() else ROOT / path
    path.parent.mkdir(parents=True, exist_ok=True)
    frame.to_csv(path, index=False, float_format="%.2f")
    print(f"{idea.name}: {options.variant}" + (f", exit {options.exit}" if options.exit else ", its own exit"))
    summary(frame, blocks, second, pd.Timestamp(idea.split, unit="ms").date())
    print(f"{path.relative_to(ROOT) if path.is_relative_to(ROOT) else path}: {len(frame):,} trades")


if __name__ == "__main__":
    sys.exit(main())
