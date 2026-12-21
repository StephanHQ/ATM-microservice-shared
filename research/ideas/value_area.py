"""H042: Does range trading pay if the range is the value area of a volume profile?

Predicted: no, it loses about $5 to $10 per trade after costs. The other side is far enough to pay the fees, but after
failed breakouts price turned by only $2 to $30 so far (H040, H041), and these edges won't change that much.
"""

# Stephan's idea of 2026-12-20. The range is the value area of the last finished day, week or month: the prices around
# the POC that hold 70 % of the volume. On smaller candles price leaves it and closes back inside, while CVD or open
# interest don't go along with the breakout. Then the trade goes to the other side of the value area.
# The profiles in the catalog don't fit here. Their value area is the middle 40 % of the volume, not the 70 % at the POC.
# Checked on 2026-12-20: a second version of these rules, written separately, finds the same trades in every variant.

import numpy as np
import pandas as pd
from numba import njit

HOLD = "7 days"
PROFILES = {"day": "1D", "week": "1W", "month": "1M"}
SIZES = "1min", "5min", "15min", "1h"  # of the candles that show the false breakout
WIDTH = 5  # a swing high is higher than this many candles on each side, as in range_trading.py
BUFFER = 0.001  # between the furthest price outside and the stop, as in range_trading.py


@njit
def follow_returns(high, low, close, top, bottom, peak, valley, flows, divergence, longest):
    """One row per trade, one at a time: candle, side, stop, target, closes outside, and whether each flow disagrees."""
    found = []
    side, stop, target, last = 0, 0.0, 0.0, 0
    for i in range(1, len(close)):
        if side:
            stopped = low[i] <= stop if side > 0 else high[i] >= stop
            arrived = high[i] >= target if side > 0 else low[i] <= target
            if stopped or arrived or i >= last:
                side = 0
            continue
        if not bottom[i] < close[i] < top[i]:
            continue
        for out in (1, -1):  # above the value area, or below it
            edge, other, tail, swing = (top[i], bottom[i], high, peak) if out > 0 else (bottom[i], top[i], low, valley)
            furthest, j = i, i - 1
            while j >= 0 and out * (close[j] - edge) > 0:
                if out * (tail[j] - tail[furthest]) > 0:
                    furthest = j
                j -= 1
            if out * (tail[furthest] - edge) <= 0:
                continue  # it wasn't outside
            k = min(furthest - 1, i - WIDTH)  # the last swing before that, as far as it's known by now
            while k >= 0 and not swing[k]:
                k -= 1
            beyond = k >= 0 and out * (tail[furthest] - tail[k]) > 0
            by_cvd = beyond and out * (flows[0, furthest] - flows[0, k]) < 0
            by_interest = beyond and out * (flows[1, furthest] - flows[1, k]) < 0
            if divergence and not (by_cvd or by_interest):
                continue
            side, stop, target, last = -out, tail[furthest] * (1 + out * BUFFER), other, i + longest
            found.append((i, side, stop, target, i - 1 - j, by_cvd, by_interest))
            break
    return found


def trades(market, profiles, size, divergence=True):
    candle = market.candles(size)
    area = market.at(candle.start, profiles)  # only a profile that was finished before the candle began
    before, after = (lambda values: values.rolling(WIDTH).max().shift(1)), (lambda values: values.rolling(WIDTH).max().shift(-WIDTH))
    peak, valley = ((values >= before(values)) & (values > after(values)) for values in (candle.high, -candle.low))
    interest = market.at(candle.time, market.open_interest)
    recent = candle.time.to_numpy() - interest.time.to_numpy() <= 15 * 60_000
    flows = np.array([(candle.buy - candle.sell).cumsum(), np.where(recent, interest.open_interest, np.nan)])
    columns = (values.to_numpy() for values in (candle.high, candle.low, candle.close, area.value_high, area.value_low, peak, valley))
    longest = int(pd.Timedelta(HOLD) / pd.Timedelta(size))
    names = ["candle", "side", "stop", "target", "closes outside", "cvd disagrees", "open interest disagrees"]
    table = pd.DataFrame(follow_returns(*columns, flows, divergence, longest), columns=names)
    row = table.pop("candle").to_numpy()
    top, bottom, poc = (area[name].to_numpy()[row] for name in ("value_high", "value_low", "poc"))
    table["width in percent"] = 100 * (top / bottom - 1)
    table["poc in percent"] = 100 * table.side * (poc / candle.close.to_numpy()[row] - 1)
    levels = {"line value area high": top, "line value area low": bottom, "line POC": poc}
    return table.assign(time=candle.time.to_numpy()[row], **levels)


def find(market):
    found = {}
    for name, length in PROFILES.items():
        profiles = market.volume_profiles(length)
        found |= {f"{name}, {size} candles": trades(market, profiles, size) for size in SIZES}
    return found
