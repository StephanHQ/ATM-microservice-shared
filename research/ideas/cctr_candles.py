"""H019: Do CCTR's reversal candles ($22/$13) with a tail earn more than they cost, without any other rule?

Predicted: a little better than random entries, but by far less than the costs of $7.50 to $11.
"""

import numpy as np

SPLIT = "2021-12-09"  # the day after the trader's video


def find(market):
    candle = market.reversal_candles(trend=22, reversal=13)
    tail = np.where(candle.side > 0, candle.open - candle.low, candle.high - candle.open)
    body = (candle.close - candle.open).abs()
    candle = candle[candle.turned & (tail >= 0.3 * (tail + body)) & (candle.time - candle.start >= 1_000)]

    entry, side = candle.close, candle.side
    ranges = []
    for size in ("5min", "10min"):
        bar = market.candles(size)
        bar["range"] = (bar.high - bar.low).rolling(14, min_periods=7).mean()
        ranges.append(market.at(candle.time, bar)["range"].to_numpy())
    return candle[["time", "side"]].assign(
        stop=np.where(side > 0, candle.low * 0.9999, candle.high * 1.0001),
        half=entry + side * ranges[0],
        target=entry + side * np.maximum(*ranges),
    ).dropna()
