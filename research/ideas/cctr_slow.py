"""H038: Does CCTR pay when a slower signal gives the direction: a failed trap (H037), or the balance of its own signals over a day?

Predicted: with a wide stop about as much as the trap alone, because the CCTR entry changes less than $10. With the stop
behind the tail less than $20. Short CCTR trades in the trap's direction still lose $7 to $9, and the balance says nothing.
"""

import numpy as np
import pandas as pd

from ideas import cctr_candles, trap_scenarios
from market import DAY, HOUR

PATIENCE = 4 * HOUR  # to find an entry after the trap has failed, as long as price had to decide before
COMEBACK = 0.5, 0.79  # how much of the move a pullback takes back, the trader's "CC"


def signals(market):
    """CCTR's candles as in `cctr_candles`, with the best and the worst price in the direction of the trade."""
    candle = market.reversal_candles(trend=22, reversal=13)
    tail = np.where(candle.side > 0, candle.open - candle.low, candle.high - candle.open)
    body = (candle.close - candle.open).abs()
    candle["signal"] = candle.turned & (tail >= 0.3 * (tail + body)) & (candle.time - candle.start >= 1_000)
    return candle


def after_the_trap(market, trap, candle, pullback):
    """The first CCTR candle in the direction of the trade, at once or only when price has come back by 50 to 79 %."""
    minute = market.candles("1min")
    start, time, side = (candle[name].to_numpy() for name in ("start", "time", "side"))
    high, low, signal = (candle[name].to_numpy() for name in ("high", "low", "signal"))
    rows, owners = [], []
    for k, moment in enumerate(trap.decided):
        way = -trap.side[k]
        here = slice(np.searchsorted(start, moment), np.searchsorted(time, moment + PATIENCE, side="right"))
        good = signal[here] & (side[here] == way)
        if pullback:
            turn = slice(trap.bottom[k], np.searchsorted(minute.time, moment, side="right"))
            begin = minute.low[turn].min() if way > 0 else minute.high[turn].max()  # where the move that broke out began
            best, worst = (high[here], low[here]) if way > 0 else (-low[here], -high[here])
            furthest = np.maximum.accumulate(np.append(way * trap.extreme[k], best))[:-1]  # before this candle
            comeback = (furthest - worst) / (furthest - way * begin)
            good &= (comeback >= COMEBACK[0]) & (comeback <= COMEBACK[1])
        if good.any():
            rows.append(here.start + np.argmax(good))
            owners.append(k)
    entry = candle.iloc[rows]
    stop = np.where(entry.side > 0, entry.low * 0.9999, entry.high * 1.0001)
    entry = entry[["time", "side"]].assign(stop=stop, trap=owners).sort_values("time", kind="stable")
    return entry.drop_duplicates(["time", "side"])  # two traps, but one trade


def balance(market, candle):
    """Every 4 hours: with the side that had far more signals in the last day than usual in the last 90 days."""
    moments = np.arange(candle.time.iloc[0] // (4 * HOUR) + 7, market.end // (4 * HOUR) + 1) * 4 * HOUR
    counts = []
    for way in (1, -1):
        times = candle.time[candle.signal & (candle.side == way)].to_numpy()
        counts.append(np.searchsorted(times, moments, side="right") - np.searchsorted(times, moments - DAY, side="right"))
    share = pd.Series((counts[0] - counts[1]) / np.maximum(counts[0] + counts[1], 1))
    usual = share.shift(1).rolling(540)
    way = np.where(share > usual.quantile(0.9), 1, np.where(share < usual.quantile(0.1), -1, 0))
    return pd.DataFrame({"time": moments, "side": way})[way != 0]


def find(market):
    table = trap_scenarios.events(market)
    trap = trap_scenarios.stacked(table[table.flash]).sort_values("decided", kind="stable").reset_index(drop=True)
    candle = signals(market)
    scalp = cctr_candles.find(market)
    last = market.at(scalp.time, pd.DataFrame({"time": trap.decided, "way": -trap.side}))
    in_its_direction = (scalp.time.to_numpy() - last.time < DAY) & (scalp.side.to_numpy() == last.way)
    return {
        "first CCTR after the trap": after_the_trap(market, trap, candle, pullback=False).drop(columns="trap"),
        "pullback and CCTR after the trap": after_the_trap(market, trap, candle, pullback=True).drop(columns="trap"),
        "all CCTR for a day after the trap": scalp[in_its_direction.to_numpy()],
        "balance of CCTR over a day": balance(market, candle),
    }
