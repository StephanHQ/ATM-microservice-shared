"""H040: Does range trading pay with all its rules, so also with open interest and with targets inside the range?

Predicted: it loses about what it costs, like the same entries with CVD alone (run022).
"""

# The entries of range_trading.rs, minute by minute, explained in docs/RANGE_TRADING.md. Checked on 2026-12-20: an exact
# copy of the Rust rules finds all 21 trades of run035 and 98.5 % of run022, and 3,810 of its 3,812 entries are here too.
# range_sizes.py uses the same code for smaller and larger ranges, and renews them more often.

import numpy as np
import pandas as pd
from numba import njit

HOLD = "7 days"  # the strategy has no time limit, but 99 % of its trades end sooner
SWING = 1.0  # percent between two swings
WIDTH = 5  # a swing high is higher than this many candles on each side
BUFFER = 0.001  # between the tail and the stop
MEMORY = 256  # minutes after which a swing's CVD and open interest are forgotten
BREAK = 0.002  # a close this far beyond an end breaks the range. In the strategy's settings, but never applied there

# When a range gets new ends. The strategy only does it if a new swing starts beyond one of them, so mostly it widens.
RARELY, AFTER_A_BREAK, WITH_EVERY_SWING = range(3)


@njit
def disagrees(way, tail, swing, now, then):
    """Price goes beyond the last swing, but CVD or open interest doesn't."""
    return way * (tail - swing) < 0 and way * (now - then) > 0


@njit
def follow_ranges(high, low, close, peak, valley, flows, swing, memory, renewed):
    """One row per trade, one trade at a time: minute, side, stop, first target, last target, top and bottom of the range."""
    found, inside = [], [0.0]  # trades, and swings inside the range
    inside.clear()
    top = bottom = last = np.nan  # the range, and the swing that is still growing
    is_high, since, next_top, next_bottom, broken = False, 0, False, False, 0
    price_at, flows_at = np.full((2, 2), np.nan), np.full((2, 2), np.nan)  # for lows and highs, one row per flow
    side, entry, stop, goals = 0, 0.0, 0.0, [0.0]
    for i in range(2 * WIDTH, len(high)):
        k = i - WIDTH  # a swing is only known this much later
        for up in (True, False):
            if not (peak[k] if up else valley[k]):
                continue
            price, way = (high[k], 1) if up else (low[k], -1)
            fresh = up != is_high or np.isnan(last)
            if way * (price - last) < (swing / 100 * last if fresh else 1e-9):
                continue
            if fresh:  # the swing before is finished
                if not np.isnan(last):
                    if since >= broken:
                        inside.append(last)
                    for flow in range(2):
                        if i - since < memory and not np.isnan(flows[flow, since]):
                            price_at[flow, int(is_high)], flows_at[flow, int(is_high)] = last, flows[flow, since]
            last, is_high, since = price, up, k
            if k < broken and np.isnan(top if up else bottom):
                break  # it turned before the range broke, so it can't be the other end of the next one
            # A swing beyond the range moves that end. If it starts there, the next swing sets the other end.
            if up:
                beyond = np.isnan(top) or price > top
                if beyond or (fresh and next_top):
                    top, next_top = price, next_top and not fresh
                next_bottom = next_bottom or (beyond and fresh)
            else:
                beyond = np.isnan(bottom) or price < bottom
                if beyond or (fresh and next_bottom):
                    bottom, next_bottom = price, next_bottom and not fresh
                next_top = next_top or (beyond and fresh)
            if renewed != RARELY:
                next_top = next_bottom = renewed == WITH_EVERY_SWING
            inside = [level for level in inside if not (level >= top or level <= bottom)]
            break
        if renewed == AFTER_A_BREAK and top > bottom:  # the swing that broke out and the next one are the new range
            above, below = close[i] > top * (1 + BREAK), close[i] < bottom * (1 - BREAK)
            if above or below:
                top, bottom, broken = top if above else np.nan, bottom if below else np.nan, i
                inside.clear()

        busy = side != 0
        if side:
            if low[i] <= stop if side > 0 else high[i] >= stop:
                side = 0
            elif high[i] >= goals[0] if side > 0 else low[i] <= goals[0]:
                goals.pop(0)
                stop, side = entry, side if goals else 0
        if busy or not top > bottom:
            continue
        for way in (-1, 1):  # at the top first
            end, other, tail = (top, bottom, high[i]) if way < 0 else (bottom, top, low[i])
            if way * (tail - end) > 0 or way * (close[i] - end) <= 0:
                continue  # no breakout, or not back inside
            h = int(way < 0)
            by_cvd = disagrees(way, tail, price_at[0, h], flows[0, i], flows_at[0, h])
            by_interest = disagrees(way, tail, price_at[1, h], flows[1, i], flows_at[1, h])
            if not (by_cvd or by_interest):
                continue
            side, entry, stop = way, close[i], tail * (1 - way * BUFFER)
            goals = sorted([way * level for level in inside if way * (level - entry) > 0])
            goals = [way * level for level in goals] or [(top + bottom) / 2]
            if way * (goals[0] - entry) <= 0:
                goals.pop()
            goals.append(other)
            found.append((i, side, stop, goals[0], other, top, bottom, by_cvd, by_interest))
            break
    return found


def trades(market, swing, memory, renewed):
    candle = market.candles("1min")
    before, after = (lambda values: values.rolling(WIDTH).max().shift(1)), (lambda values: values.rolling(WIDTH).max().shift(-WIDTH))
    peak, valley = ((values >= before(values)) & (values > after(values)) for values in (candle.high, -candle.low))
    interest = market.at(candle.time, market.open_interest)
    recent = candle.time.to_numpy() - interest.time.to_numpy() <= 15 * 60_000
    flows = np.array([(candle.buy - candle.sell).cumsum(), np.where(recent, interest.open_interest, np.nan)])
    columns = (candle[name].to_numpy() for name in ("high", "low", "close"))
    found = follow_ranges(*columns, peak.to_numpy(), valley.to_numpy(), flows, swing, memory, renewed)
    names = ["minute", "side", "stop", "half", "target", "line range top", "line range bottom", "cvd disagrees", "open interest disagrees"]
    table = pd.DataFrame(found, columns=names)
    table["half"] = table.half.where(table.half != table.target)
    table["range width in percent"] = 100 * (table["line range top"] / table["line range bottom"] - 1)
    return table.assign(time=candle.time.to_numpy()[table.minute]).drop(columns="minute")


def find(market):
    return trades(market, SWING, MEMORY, RARELY)
