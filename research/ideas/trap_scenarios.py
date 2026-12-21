"""H037: A fast spike traps the positions that were opened at its end. Does a late entry pay, long or short depending on what price does next?

Predicted: less than $15 per $10,000 before costs within a day, about as much as the trade costs. Which
way price goes after the flash is close to a coin flip.
"""

import numpy as np
import pandas as pd
from numba import njit

TIMEFRAMES = {"15min": 15, "30min": 30, "1h": 60, "4h": 240}  # in minutes
PATIENCE = 4  # timeframes after the flash in which price has to decide


@njit
def spikes(high, low, close, usual, width):
    """Falls of at least 1.5 usual ranges within `width` minutes to a new low, half of which is taken back in time.

    One row each: minute in which it began, in which its middle was crossed, of the low, of the turn, and its size.
    """
    found = []
    tops, lows = np.empty(len(high), np.int64), np.empty(len(high), np.int64)  # minutes with the extremes of the window
    top_first = top_last = low_first = low_last = 0
    bottom, begin, size = -1, 0, 0.0
    for i in range(len(high)):
        while top_last > top_first and high[tops[top_last - 1]] <= high[i]:
            top_last -= 1
        tops[top_last] = i
        top_last += 1
        while tops[top_first] <= i - width:
            top_first += 1
        while low_last > low_first and low[lows[low_last - 1]] >= low[i]:
            low_last -= 1
        lows[low_last] = i
        low_last += 1
        while lows[low_first] <= i - width:
            low_first += 1
        fall = high[tops[top_first]] - low[i]
        if lows[low_first] == i and usual[i] > 0 and fall >= 1.5 * usual[i]:
            bottom, begin, size = i, tops[top_first], fall
        elif bottom >= 0 and (low[i] < low[bottom] or i - bottom > width):
            bottom = -1
        elif bottom >= 0 and close[i] >= low[bottom] + 0.5 * size:
            middle = bottom
            while middle > begin and low[middle - 1] < low[bottom] + 0.5 * size:
                middle -= 1
            found.append((begin, middle, bottom, i, size))
            bottom = -1
    return found


@njit
def what_next(close, turn, side, extreme, size, patience):
    """First minute that closes back above the middle after a retest, and the one that decides: 1 holds, -1 fails."""
    retest, decided = np.full(len(turn), -1), np.full(len(turn), -1)
    way = np.zeros(len(turn))
    for k in range(len(turn)):
        dipped = False
        for i in range(turn[k] + 1, min(turn[k] + 1 + patience, len(close))):
            back = side[k] * (close[i] - extreme[k]) / size[k]  # 0 at the extreme, 1 where the spike began
            if back >= 1 or back < 0:
                decided[k], way[k] = i, 1 if back >= 1 else -1
                break
            dipped = dipped or back <= 0.25
            if dipped and back >= 0.5 and retest[k] < 0:
                retest[k] = i
    return retest, decided, way


def events(market):
    """Every spike that was half taken back, with its facts, whether it flashed, and what price did next."""
    candle = market.candles("1min")
    high, low, close = (candle[name].to_numpy() for name in ("high", "low", "close"))
    begin_of, end_of = candle.start.to_numpy(), candle.time.to_numpy()
    net, volume = (np.append(0.0, np.cumsum(values)) for values in (candle.buy - candle.sell, candle.buy + candle.sell))
    moments, interest = (market.open_interest[name].to_numpy(float) for name in ("time", "open_interest"))
    tables = []
    for name, width in TIMEFRAMES.items():
        ranges = candle.high.rolling(width).max() - candle.low.rolling(width).min()
        usual = ranges.rolling(20 * width).mean().shift(width).fillna(0).to_numpy()
        for side in (1, -1):  # 1: a fall that traps sellers, -1: a rise that traps buyers
            found = spikes(*((high, low) if side > 0 else (-low, -high)), side * close, usual, width)
            begin, middle, bottom, turn = (np.array([row[k] for row in found], np.int64) for k in range(4))
            table = pd.DataFrame({"timeframe": name, "width": width, "side": side, "begin": begin, "middle": middle, "bottom": bottom, "turn": turn})
            table["size"] = [row[4] for row in found]
            table["extreme"] = (low if side > 0 else high)[bottom]
            table["times usual"] = table["size"] / usual[bottom]
            tables.append(table)
    table = pd.concat(tables, ignore_index=True)
    table = table[begin_of[table.begin] >= moments[0]]
    # The change of open interest until the turn is only known with the first value after it.
    after = np.searchsorted(moments, end_of[table.turn])
    table, after = table[after < len(moments)].reset_index(drop=True), after[after < len(moments)]
    table["known"] = np.maximum(end_of[table.turn], moments[after].astype(np.int64))

    at_middle, at_extreme, at_turn = (
        np.interp(time, moments, interest) for time in (begin_of[table.middle], end_of[table.bottom], end_of[table.turn])
    )
    orders = net[table.turn + 1] - net[table.bottom + 1]
    table["late positions"] = at_extreme / at_middle - 1
    table["new positions"] = at_turn / at_extreme - 1
    table["orders in the turn"] = table.side * orders / np.maximum(volume[table.turn + 1] - volume[table.bottom + 1], 1)
    late = net[table.bottom + 1] - net[table.middle]
    table["orders of the late"] = -table.side * late / np.maximum(volume[table.bottom + 1] - volume[table.middle], 1)
    table["length of the spike"] = (table.bottom - table.begin) / table.width
    table["length of the turn"] = (table.turn - table.bottom) / table.width
    table["flash"] = (at_extreme > at_middle) & (at_turn > at_extreme) & (table.side * orders > 0)
    for name in ("retest", "decided", "way"):
        table[name] = 0
    for width in TIMEFRAMES.values():
        here = (table.width == width).to_numpy()
        facts = (table.loc[here, name].to_numpy() for name in ("turn", "side", "extreme", "size"))
        table.loc[here, ["retest", "decided", "way"]] = np.column_stack(what_next(close, *facts, PATIENCE * width))
    for name in ("retest", "decided"):
        row = table[name].to_numpy()
        table[name] = np.where(row >= 0, np.maximum(end_of[row], table.known), -1)  # from here on as a time
    return table


FACTS = ["times usual", "late positions", "new positions", "orders in the turn", "orders of the late", "length of the spike", "length of the turn"]


def entries(flash, kind):
    """`flash`: at once, with the turn. `retest`: after a second dip. `holds` and `fails`: once price has decided."""
    middle = flash.extreme + flash.side * 0.5 * flash["size"]
    if kind == "flash":
        chosen, time, side, stop = flash.known > 0, flash.known, flash.side, flash.extreme
    elif kind == "retest":
        chosen, time, side, stop = flash.retest > 0, flash.retest, flash.side, flash.extreme
    else:  # behind the middle the late ones are out of trouble, so the reason for the trade is gone
        way = 1 if kind == "holds" else -1
        chosen, time, side, stop = flash.way == way, flash.decided, way * flash.side, middle
    table = pd.DataFrame({"time": time, "side": side, "stop": stop}).join(flash[["width", *FACTS]])
    table["line spike start"], table["line spike end"] = flash.extreme + flash.side * flash["size"], flash.extreme
    return table[chosen].drop_duplicates(["time", "side"]).reset_index(drop=True)  # two spikes, but one trade


def stacked(flash):
    """1-hour traps that fail when a trap of another timeframe has failed the same way in the last 4 hours, or just now.

    Added once the results of the others were known, as the best of 53 groups. Only data it hasn't seen can prove it.
    """
    failed = flash[flash.way == -1]
    hour = failed[failed.timeframe == "1h"]
    others = np.zeros(len(hour), int)
    for name in ("15min", "30min", "4h"):
        for side in (1, -1):
            times = np.sort(failed.decided[(failed.timeframe == name) & (failed.side == side)])
            before = np.searchsorted(times, hour.decided - 4 * 3_600_000)  # older ones don't count
            others += (hour.side == side).to_numpy() & (np.searchsorted(times, hour.decided, side="right") > before)
    return hour[others > 0]


def find(market):
    table = events(market)
    flash = table[table.flash]
    found = {}
    for size in ("1h", "4h"):
        for kind, words in (("flash", "at the flash"), ("retest", "after a retest"), ("holds", "late, trap holds"), ("fails", "late, trap fails")):
            found[f"{size} {words}"] = entries(flash[flash.timeframe == size], kind)
    found["1h late, trap fails on two timeframes or more"] = entries(stacked(flash), "fails")
    both = [entries(flash, kind) for kind in ("holds", "fails")]
    both = pd.concat(both).drop_duplicates(["time", "side"])
    found["15min to 4h, both late entries"] = both.reset_index(drop=True)  # enough of them for the filter to learn
    return found
