"""Could a filter save the idea? A model sees everything that was known at each entry and picks the best tenth.

It is always trained on earlier years only. If its picks lose money after costs too, a hand-made rule
on top of the idea has little chance.
"""

import numpy as np
import pandas as pd

from market import DAY, HOUR, MINUTE

FEWEST_TO_LEARN = 1_500  # entries of earlier years the model needs before it is asked to pick


def describe(market, moments, side, price, extra):
    """What was known at each entry. Directions are seen from the trade: plus means in its favour."""
    minutes = market.candles("1min")
    close, high, low = (minutes[name].to_numpy() for name in ("close", "high", "low"))
    volume = np.append(0.0, np.cumsum((minutes.buy + minutes.sell).to_numpy()))
    pressure = np.append(0.0, np.cumsum((minutes.buy - minutes.sell).to_numpy()))
    now = np.searchsorted(minutes.time.to_numpy(), moments, side="right") - 1  # the last finished minute

    def before(values, length):
        return np.where(now >= length, values[np.maximum(now - length, 0)], np.nan)

    def total(summed, length):
        return np.where(now >= length, summed[now + 1] - summed[np.maximum(now + 1 - length, 0)], np.nan)

    seen = {"side": side, "hour": moments // HOUR % 24, "weekday": (moments // DAY + 3) % 7}
    for length in (1, 5, 15, 60, 240, 1_440, 10_080):
        seen[f"move in {length} min"] = side * (price / before(close, length) - 1)
    usual = total(volume, 10_080) / 10_080
    for length in (5, 60, 1_440):
        top = pd.Series(high).rolling(length).max().to_numpy()[now]
        bottom = pd.Series(low).rolling(length).min().to_numpy()[now]
        seen[f"range of {length} min"] = (top - bottom) / price
        seen[f"place in the range of {length} min"] = side * (2 * price - top - bottom) / np.maximum(top - bottom, 0.1)
        seen[f"volume of {length} min"] = total(volume, length) / length / np.maximum(usual, 1)
        seen[f"pressure in {length} min"] = side * total(pressure, length) / np.maximum(total(volume, length), 1)
    for size in ("1D", "1W", "1M"):
        last = market.at(moments, market.candles(size))
        for level in ("open", "high", "low", "close"):
            seen[f"distance to the last {level}, {size}"] = side * (price / last[level].to_numpy() - 1)
    interest = market.at(moments, market.open_interest)
    fresh = moments - interest.time.to_numpy() <= 30 * MINUTE
    for length in (5, 30, 240, 1_440):
        earlier = market.at(moments - length * MINUTE, market.open_interest)
        ratio = interest.open_interest.to_numpy() / earlier.open_interest.to_numpy() - 1
        seen[f"open interest in {length} min"] = np.where(fresh, ratio, np.nan)
    seen["funding"] = side * market.at(moments, market.funding).rate.to_numpy()
    order = np.argsort(moments, kind="stable")
    for name, length in (("hour", HOUR), ("day", DAY)):
        earlier = np.searchsorted(moments[order], moments[order] - length)
        seen[f"entries in the {name} before"] = np.empty(len(moments))
        seen[f"entries in the {name} before"][order] = np.arange(len(moments)) - earlier
    return pd.DataFrame(seen | {name: extra[name].to_numpy() for name in extra}).astype(np.float32)


def best_tenth(seen, result, moments, hold):
    """The tenth of each year that a model trained on the years before likes best, or None if it can't learn."""
    from sklearn.ensemble import HistGradientBoostingRegressor  # takes a second to load

    year = moments.astype("datetime64[ms]").astype("datetime64[Y]").astype(int) + 1970
    picked = np.zeros(len(moments), bool)
    bounds = np.nanquantile(result, [0.005, 0.995])
    for now in np.unique(year):
        new_year = np.datetime64(f"{now}-01-01", "ms").astype(np.int64)
        known = (moments < new_year - hold) & np.isfinite(result)  # only trades that were over by then
        today = year == now
        if known.sum() < FEWEST_TO_LEARN or today.sum() < 100:
            continue
        model = HistGradientBoostingRegressor(
            max_iter=200, learning_rate=0.05, max_leaf_nodes=31, l2_regularization=1.0,
            min_samples_leaf=int(np.clip(known.sum() // 100, 50, 500)), random_state=0,
        )
        model.fit(seen[known], np.clip(result[known], *bounds))
        guess = model.predict(seen[today])
        picked[np.flatnonzero(today)[np.argsort(-guess, kind="stable")[: today.sum() // 10]]] = True
    return picked if picked.any() else None
