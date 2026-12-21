"""H043: Which returns into a value area reach the POC or the other side, and do the signs that set them apart pay?

Predicted: no. The ones that get there have a far stop and a near target, and that is worth nothing. Other signs, chosen on
the years before July 2022, add less than $5 per trade after it, and it takes about $10.
"""

# Stephan's question of 2026-12-20 about the trades of H042 (value_area.py), here without the divergence, which changes
# nothing. Of about 100 facts these five set the good returns apart, on daily and on weekly areas, before and after July 2022.
# They were chosen with all years known, so the results with 4 or 5 signs are too good. The fair test took the signs from
# daily areas of one period and measured them on weekly areas of the other: +$17 ± 13 with most signs, −$12 ± 5 with the fewest.
# The weeks begin on each of the seven weekdays. That gives more trades, but many of them overlap.

import numpy as np
import pandas as pd
from numba import njit

from market import DAY, MONDAY, WEEK

HOLD = "7 days"
SIZE, PER_WEEK = "15min", 7 * 96  # candles, 5 minutes and 1 hour show the same
BUFFER = 0.001  # between the furthest price outside and the stop, as in value_area.py
# Five questions at the entry, 1 is a yes. The outer wick is the one on the side where price was: below for a long.
SIGNS = ["closed outside, not just a wick", "quiet volume outside", "return candle without outer wick", "right side of the week's VWAP", "other side untouched"]
KINDS = {"all, to the POC": (0, True), "4 or 5 signs, to the POC": (4, True), "4 or 5 signs, to the other side": (4, False)}


@njit
def follow_returns(opened, high, low, close, volume, usual, vwap, top, bottom, poc, finished, wanted, to_poc, longest):
    """One row per trade, one at a time: candle, side, stop, target, and whether each of the five signs is there."""
    found = []
    side, stop, target, last = 0, 0.0, 0.0, 0
    was_up = was_down = False  # price has been at that end of the area since the profile was finished
    for i in range(1, len(close)):
        if finished[i] != finished[i - 1]:
            was_up = was_down = False
        was_up, was_down = was_up or high[i] >= top[i], was_down or low[i] <= bottom[i]
        if side:
            stopped = low[i] <= stop if side > 0 else high[i] >= stop
            arrived = high[i] >= target if side > 0 else low[i] <= target
            if stopped or arrived or i >= last:
                side = 0
            continue
        if not bottom[i] < close[i] < top[i]:
            continue
        for out in (1, -1):  # above the value area, or below it
            edge, other, tail = (top[i], bottom[i], high) if out > 0 else (bottom[i], top[i], low)
            furthest, j, traded = i, i - 1, volume[i]
            while j >= 0 and out * (close[j] - edge) > 0:
                if out * (tail[j] - tail[furthest]) > 0:
                    furthest = j
                traded += volume[j]
                j -= 1
            goal = poc[i] if to_poc else other
            if out * (tail[furthest] - edge) <= 0 or out * (close[i] - goal) <= 0:
                continue  # it wasn't outside, or it's already at the target
            body = max(opened[i], close[i]) if out > 0 else min(opened[i], close[i])
            signs = (
                int(i - 1 - j > 0),
                int(traded / (i - j) < usual[i]),
                int(out * (tail[i] - body) < 0.1 * (high[i] - low[i])),
                int(out * (close[i] - vwap[i]) < 0),
                int(not (was_down if out > 0 else was_up)),
            )
            if sum(signs) < wanted:
                continue
            side, stop, target, last = -out, tail[furthest] * (1 + out * BUFFER), goal, i + longest
            found.append((i, side, stop, target) + signs)
            break
    return found


def vwap_of_the_week(market):
    minute = market.candles("1min")
    volume, week = minute.buy + minute.sell, (minute.start - MONDAY) // WEEK
    value = volume * (minute.high + minute.low + minute.close) / 3
    return minute[["time"]].assign(vwap=value.groupby(week).cumsum() / volume.groupby(week).cumsum())


def trades(market, candle, profiles, wanted, to_poc):
    area = market.at(candle.start, profiles)  # only a profile that was finished before the candle began
    columns = [candle[name].to_numpy() for name in ("open", "high", "low", "close", "volume", "usual", "vwap")]
    columns += [area[name].to_numpy() for name in ("value_high", "value_low", "poc", "time")]
    longest = int(pd.Timedelta(HOLD) / pd.Timedelta(SIZE))
    table = pd.DataFrame(follow_returns(*columns, wanted, to_poc, longest), columns=["candle", "side", "stop", "target", *SIGNS])
    row = table.pop("candle").to_numpy()
    top, bottom, poc = (area[name].to_numpy()[row] for name in ("value_high", "value_low", "poc"))
    table["signs, out of 5"], table["width in percent"] = table[SIGNS].sum(axis=1), 100 * (top / bottom - 1)
    levels = {"line value area high": top, "line value area low": bottom, "line POC": poc, "line VWAP of the week": candle.vwap.to_numpy()[row]}
    return table.assign(time=candle.time.to_numpy()[row], **levels)


def find(market):
    candle = market.candles(SIZE)
    volume = candle.buy + candle.sell
    vwap = market.at(candle.time, vwap_of_the_week(market)).vwap
    candle = candle.assign(volume=volume, usual=volume.rolling(PER_WEEK).mean(), vwap=vwap)
    found = {}
    for name, length, starts in (("day", "1D", 1), ("week", "1W", 7)):
        profiles = [market.volume_profiles(length, start * DAY) for start in range(starts)]
        for words, (wanted, to_poc) in KINDS.items():
            table = pd.concat([trades(market, candle, areas, wanted, to_poc) for areas in profiles])
            found[f"{name}, {words}"] = table.sort_values("time", kind="stable").reset_index(drop=True)
    return found
