"""H032: Price takes out the high or low of the last week or month and closes back inside. Does it turn?

Predicted: +30 to +70 per $10,000 before costs within a week.
"""

import numpy as np

HOLD = "7 days"
SPLIT = "2021-12-09"  # as in H026 and H027, where the idea comes from


def find(market):
    candle = market.candles("4h")
    day = market.candles("1D")
    day["range"] = (day.high - day.low).rolling(14, min_periods=3).mean()
    up = np.zeros(len(candle), bool)
    down = np.zeros(len(candle), bool)
    for size in ("1W", "1M"):
        last = market.at(candle.start, market.candles(size))
        up |= (candle.low < last.low) & (candle.close > last.low) & (candle.open > last.low)
        down |= (candle.high > last.high) & (candle.close < last.high) & (candle.open < last.high)
    candle["side"] = up.astype(int) - down.astype(int)
    candle["stop"] = candle.close - candle.side * market.at(candle.time, day)["range"]
    return candle.loc[candle.side != 0, ["time", "side", "stop"]]
