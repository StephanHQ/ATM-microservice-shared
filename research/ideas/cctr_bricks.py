"""H039: Which CCTR entries get chopped, and which is the last one before the move? Do the tries before it tell?

Predicted: no. After many chopped tries the next one runs 1 % as often as any other, in 9 to 10 of 100 cases. The tenth
that a model likes best gets to 12 or 13, and it takes about 17 to pay the fees.
"""

import numpy as np
import pandas as pd

from check import read_run
from market import DAY, HOUR, MINUTE, TICKS_PER_DOLLAR, rows_at
from trades import first_touch

HOLD = "7 days"
SPLIT = "2021-12-09"  # the day after the trader's video
CANDLES = "22x13"  # on its chart page
MOVE = 100  # hundredths of a percent


def signal_candles(market, entries):
    """The candle behind each entry. Others can close before the order arrives, so it is known by its side and its tail."""
    candle = market.reversal_candles(trend=22, reversal=13)
    tail = np.where(candle.side > 0, candle.open - candle.low, candle.high - candle.open)
    share = np.where(candle.turned, candle.side * tail / (tail + 13), np.nan)  # of the candle, negative if it fell
    wanted = (entries.side * entries["own wick_ratio"]).to_numpy()
    last = np.searchsorted(candle.time.to_numpy(), entries.time.to_numpy(), side="right") - 1
    row, missing = last.copy(), np.arange(len(entries))
    for back in range(1_000):
        missing = missing[~(np.abs(share[np.maximum(last[missing] - back, 0)] - wanted[missing]) < 1e-6)]
        row[missing] = last[missing] - back - 1
    row[missing] = last[missing]
    return candle.iloc[np.maximum(row, 0)].set_index(entries.index)


def fate(market, entries):
    """For every entry: did price run 1 % before it touched the stop, when was that decided, and the price at the entry."""
    rows = np.minimum(rows_at(market.time, entries.time.to_numpy(np.int64)), len(market.time) - 1)
    price, side = market.price[rows].astype(float), entries.side.to_numpy(np.int64)
    risk = side * (price - entries.stop.to_numpy() * TICKS_PER_DOLLAR)
    hits = first_touch(
        *market.tape, rows, side, (price * MOVE / 1e4)[:, None], np.maximum(risk, 1.0)[:, None], market.time[rows] + 7 * DAY
    )
    ran, stopped = (np.where(hit[:, 0] >= 0, hit[:, 0], len(market.time)) for hit in hits)
    stopped = np.where(risk > 0, stopped, rows)  # price had passed the stop before the order arrived
    decided = np.append(market.time, np.iinfo(np.int64).max)[np.minimum(ran, stopped)]
    return ran < stopped, decided, price


def chain(market, entries, candle):
    """What was known at each entry about the tries before it."""
    ran, decided, price = fate(market, entries)
    moment, side = entries.time.to_numpy(np.int64), entries.side.to_numpy()
    facts = {name: np.full(len(entries), np.nan) for name in (
        "chopped before", "chopped in the last hour", "chopped on the other side in the last hour",
        "minutes since the last chop", "better than the last chop", "minutes the last chop lived",
    )}
    for way in (1, -1):
        order = np.flatnonzero(side == way)
        order = order[np.argsort(decided[order], kind="stable")]
        ends, number = decided[order], np.arange(1, len(order) + 1)
        chopped = np.append(0, np.cumsum(~ran[order]))
        last_run, last_chop = (np.append(0, np.maximum.accumulate(np.where(kind, number, 0))) for kind in (ran[order], ~ran[order]))
        known, hour, day = (np.searchsorted(ends, moment - back, side="right") for back in (0, HOUR, DAY))
        mine = side == way
        facts["chopped before"][mine] = (chopped[known] - chopped[np.maximum(last_run[known], day)])[mine]
        facts["chopped in the last hour"][mine] = (chopped[known] - chopped[hour])[mine]
        facts["chopped on the other side in the last hour"][~mine] = (chopped[known] - chopped[hour])[~mine]
        mine &= last_chop[known] > day  # there was one in the last day
        last = order[last_chop[known][mine] - 1]
        facts["minutes since the last chop"][mine] = (moment[mine] - decided[last]) / MINUTE
        facts["better than the last chop"][mine] = way * (price[mine] / price[last] - 1) * 1e4  # longs: a higher price
        facts["minutes the last chop lived"][mine] = (decided[last] - moment[last]) / MINUTE
    facts["seconds of the candle"] = (candle.time - candle.start).to_numpy() / 1_000
    facts["volume of the candle"] = (candle.buy + candle.sell).to_numpy()
    facts["orders in the candle"] = side * (candle.buy - candle.sell).to_numpy() / np.maximum(facts["volume of the candle"], 1)
    return pd.DataFrame(facts, index=entries.index)


def find(market):
    entries = read_run("run034").find(market).drop(columns=["half", "target"])
    candle = signal_candles(market, entries)
    entries["stop"] = np.where(entries.side > 0, candle.low * 0.9999, candle.high * 1.0001)
    entries = entries.join(chain(market, entries, candle))
    entries["target"] = market.price_at(entries.time) * (1 + entries.side * MOVE / 1e4)
    before, better = entries["chopped before"], entries["better than the last chop"]
    return {
        "all": entries,
        "none chopped before": entries[before == 0],
        "10 or more chopped before": entries[before >= 10],
        "holds better than the last chop": entries[better > 0],
        "worse than the last chop": entries[better < 0],
    }
