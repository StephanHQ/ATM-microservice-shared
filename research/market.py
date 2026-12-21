"""Prices, candles, levels, open interest and funding of Bybit's BTCUSD, ready for quick checks.

The first use builds a cache from the catalog on the SSD. That takes a few minutes, once per
computer. After that nothing here needs the SSD.

Every table has a column `time`: the moment its row is known, in ms since 1970 (UTC). For a candle
that is its close. `Market.at` only returns what was known at the given times, so an idea that gets
its values from there cannot look into the future.
"""

import json
import os
import re
import shutil
import time as clock
from functools import cached_property
from multiprocessing import Pool
from pathlib import Path

import numpy as np
import pandas as pd
import pyarrow.parquet as pq
from numba import njit, prange

CATALOG = Path(os.environ.get("ATM_CATALOG", "/Volumes/ATM_project/nautilus_catalog"))
# Outside the repo, so that all chats and working copies share it.
CACHE = Path(os.environ.get("ATM_CACHE", Path.home() / ".cache" / "atm-microservice"))
INSTRUMENT = "BTCUSD-INVERSE.BYBIT"
# Nothing later is ever loaded: the trades of 2025 are in doubt, and 2026 is kept for the final test.
LAST_DAY = "2024-12-31"
VERSION = 1  # of the cache, raise it when its content changes

MINUTE, HOUR, DAY = 60_000, 3_600_000, 86_400_000
WEEK = 7 * DAY
MONDAY = 4 * DAY  # 1970-01-01 was a Thursday, the first Monday came four days later
SMALL, LARGE = 256, 65_536  # rows per block, see `block_extremes`
TICKS_PER_DOLLAR = 10  # prices are stored as whole tenths of a dollar

TAPE = {"time": np.int64, "price": np.int32, "buy": np.float32, "sell": np.float32}


# --------------------------------------------------------------------------- building the cache


@njit(cache=True)
def squeeze(ms, price, size, side):
    """One row per price change or new minute, with the volume that buyers and sellers started there."""
    n = len(ms)
    time, level = np.empty(n, np.int64), np.empty(n, np.int32)
    buy, sell = np.zeros(n, np.float32), np.zeros(n, np.float32)
    k = -1
    for i in range(n):
        if k < 0 or price[i] != level[k] or ms[i] // MINUTE != time[k] // MINUTE:
            k += 1
            time[k], level[k] = ms[i], price[i]
        if side[i] == 1:
            buy[k] += size[i]
        elif side[i] == 2:
            sell[k] += size[i]
    return time[: k + 1].copy(), level[: k + 1].copy(), buy[: k + 1].copy(), sell[: k + 1].copy()


def decimals(column):
    """The catalog stores prices and sizes as 128-bit integers, multiplied by 1e16."""
    raw = [
        np.frombuffer(chunk.buffers()[1], "<u8").reshape(-1, 2)[chunk.offset : chunk.offset + len(chunk)]
        for chunk in column.chunks
    ]
    low, high = np.concatenate(raw).astype(float).T
    return (high * 2.0**64 + low) / 1e16


def one_day(paths):
    tables = [pq.read_table(path, columns=["price", "size", "aggressor_side", "ts_event"]) for path in paths]
    ms = np.concatenate([table["ts_event"].to_numpy() for table in tables]).astype(np.int64) // 1_000_000
    price = np.concatenate([decimals(table["price"]) for table in tables])
    size = np.concatenate([decimals(table["size"]) for table in tables])
    side = np.concatenate([table["aggressor_side"].to_numpy() for table in tables])
    order = np.argsort(ms, kind="stable")
    price = np.rint(price * TICKS_PER_DOLLAR).astype(np.int32)
    return squeeze(ms[order], price[order], size[order], side[order])


def events(kind, column):
    paths = sorted((CATALOG / "data/custom" / kind / INSTRUMENT).glob("*.parquet"))
    table = pd.concat([pq.read_table(path, columns=["ts_event", column]).to_pandas() for path in paths])
    table = table.rename(columns={"ts_event": "time"}).sort_values("time", kind="stable")
    table["time"] = table["time"].astype(np.int64) // 1_000_000
    return table[table.time < end_of_data()].reset_index(drop=True)


def end_of_data():
    return (pd.Timestamp(LAST_DAY) + pd.Timedelta("1D")).value // 1_000_000


def build_cache(processes=4):
    days = {}
    for path in sorted((CATALOG / "data/trades" / INSTRUMENT).glob("*.parquet")):
        if path.name[:10] <= LAST_DAY:
            days.setdefault(path.name[:10], []).append(path)
    if not days:
        raise SystemExit(f"No trades in {CATALOG}. Connect the SSD, or set ATM_CATALOG to the catalog's folder.")
    missing = pd.date_range(min(days), max(days)).strftime("%Y-%m-%d").difference(list(days))
    if len(missing):
        raise SystemExit(f"The catalog has no trades for {len(missing)} days, the first is {missing[0]}.")

    print(f"Building the price cache from {len(days):,} days of trades, once per computer", flush=True)
    started = clock.time()
    unfinished = CACHE.with_name(f"{CACHE.name}.part")
    if unfinished.exists() and clock.time() - max(path.stat().st_mtime for path in [unfinished, *unfinished.iterdir()]) < 120:
        raise SystemExit("Another chat is building the price cache right now. Try again in a few minutes.")
    shutil.rmtree(unfinished, ignore_errors=True)
    unfinished.mkdir(parents=True)
    files = [open(unfinished / f"{name}.bin", "wb") for name in TAPE]
    with Pool(processes) as pool:
        for number, columns in enumerate(pool.imap(one_day, days.values(), chunksize=4), 1):
            for file, column in zip(files, columns):
                column.tofile(file)
            if number % 250 == 0:
                print(f"  {number:,} days, {clock.time() - started:.0f} s", flush=True)
    for file in files:
        file.close()

    tape = read_tape(unfinished)
    for name, table in derived_tables(*tape).items():
        np.savez(unfinished / f"{name}.npz", **table)
    for name, table in (
        ("funding", events("FundingRateEvent", "rate")),
        ("open_interest", events("OpenInterestEvent", "open_interest")),
    ):
        np.savez(unfinished / f"{name}.npz", **{column: table[column].to_numpy() for column in table})
    about = {"version": VERSION, "first_day": min(days), "last_day": max(days), "rows": len(tape[0])}
    (unfinished / "about.json").write_text(json.dumps(about, indent=2) + "\n")
    shutil.rmtree(CACHE, ignore_errors=True)
    unfinished.rename(CACHE)  # last, so that an interrupted build never looks finished
    print(f"Cache ready after {clock.time() - started:.0f} s: {len(tape[0]):,} price changes", flush=True)


def read_tape(folder):
    return [np.asarray(np.memmap(folder / f"{name}.bin", kind, "r")) for name, kind in TAPE.items()]


# ------------------------------------------------------------------- tables made from the prices


@njit(parallel=True, cache=True)
def rows_at(time, moments):
    """The first row at or after each moment, or the number of rows if there is none."""
    rows = np.empty(len(moments), np.int64)
    for j in prange(len(moments)):
        rows[j] = np.searchsorted(time, moments[j])
    return rows


@njit(parallel=True, cache=True)
def block_extremes(price, width):
    """Highest and lowest price of every `width` rows, to jump over stretches where nothing happens."""
    count = len(price) // width
    high, low = np.empty(count, np.int32), np.empty(count, np.int32)
    for k in prange(count):
        top = bottom = price[k * width]
        for i in range(k * width, (k + 1) * width):
            top, bottom = max(top, price[i]), min(bottom, price[i])
        high[k], low[k] = top, bottom
    return high, low


@njit(parallel=True, cache=True)
def minute_candles(price, buy, sell, edges):
    """Open, high, low, close and the two volumes of each minute. One without trades keeps the last price."""
    count = len(edges) - 1
    ohlc, volume = np.empty((4, count), np.int32), np.zeros((2, count))
    for k in prange(count):
        first, last = edges[k], edges[k + 1]
        if first == last:
            ohlc[:, k] = price[max(first - 1, 0)]
            continue
        top = bottom = price[first]
        for i in range(first, last):
            top, bottom = max(top, price[i]), min(bottom, price[i])
            volume[0, k] += buy[i]
            volume[1, k] += sell[i]
        ohlc[0, k], ohlc[1, k], ohlc[2, k], ohlc[3, k] = price[first], top, bottom, price[last - 1]
    return ohlc, volume


@njit(cache=True)
def merge_minutes(ohlc, volume, edges):
    """Larger candles from minutes. A minute without trades does not count, unless the whole candle has none."""
    count = len(edges) - 1
    prices, traded = np.empty((4, count), np.int32), np.zeros((2, count))
    for k in range(count):
        prices[:, k] = ohlc[3, edges[k]]
        for minute in range(edges[k], edges[k + 1]):
            if volume[0, minute] + volume[1, minute] == 0:
                continue
            if traded[0, k] + traded[1, k] == 0:
                prices[:, k] = ohlc[:, minute]
            prices[1, k] = max(prices[1, k], ohlc[1, minute])
            prices[2, k] = min(prices[2, k], ohlc[2, minute])
            prices[3, k] = ohlc[3, minute]
            traded[:, k] += volume[:, minute]
    return prices, traded


@njit(cache=True)
def volume_profile(price, volume):
    """Price with the most volume (POC), and the range around it that holds 70 % of the volume."""
    width = 100 if price[0] >= 200_000 else 20  # rows of $10, or of $2 while bitcoin costs less than $20,000
    lowest = price.min() // width
    rows = price.max() // width - lowest + 1
    traded = np.zeros(rows)
    for i in range(len(price)):
        traded[price[i] // width - lowest] += volume[i]
    poc = bottom = top = int(np.argmax(traded))
    inside, wanted = traded[poc], 0.7 * traded.sum()
    while inside < wanted and (bottom > 0 or top < rows - 1):
        above = traded[top + 1 : top + 3].sum() if top < rows - 1 else -1.0
        below = traded[max(bottom - 2, 0) : bottom].sum() if bottom > 0 else -1.0
        if above >= below:
            inside += above
            top = min(top + 2, rows - 1)
        else:
            inside += below
            bottom = max(bottom - 2, 0)
    return (poc + lowest) * width + width // 2, (top + lowest + 1) * width, (bottom + lowest) * width


@njit(parallel=True, cache=True)
def profiles_between(edges, price, buy, sell):
    """POC, upper and lower end of the value area, for the rows from each edge to the next one."""
    profiles = np.empty((3, len(edges) - 1), np.int64)
    for k in prange(len(edges) - 1):
        a, b = edges[k], edges[k + 1]
        profiles[0, k], profiles[1, k], profiles[2, k] = volume_profile(price[a:b], buy[a:b] + sell[a:b])
    return profiles


def derived_tables(time, price, buy, sell):
    """Everything that is worked out from all trades once, and then only read."""
    first, last = time[0] // MINUTE * MINUTE, time[-1] // MINUTE * MINUTE
    starts = np.arange(first, last + MINUTE, MINUTE)
    ohlc, volume = minute_candles(price, buy, sell, np.append(rows_at(time, starts), len(time)))
    days = np.arange(first // DAY * DAY, last + 1, DAY)
    poc, value_high, value_low = profiles_between(np.append(rows_at(time, days), len(time)), price, buy, sell)
    small, large = block_extremes(price, SMALL), block_extremes(price, LARGE)
    return {
        "minutes": dict(start=starts, ohlc=ohlc, volume=volume),
        "profiles": dict(start=days, poc=poc, value_high=value_high, value_low=value_low),
        "blocks": dict(high=small[0], low=small[1], high_large=large[0], low_large=large[1]),
    }


# ------------------------------------------------------------------------------- reversal candles


@njit(cache=True)
def walk_reversal_candles(time, price, buy, sell, trend, reversal, out, volume):
    """Fills `out` and `volume`, and returns the number of candles, also if there were more than fit in."""
    start = high = low = price[0] // trend * trend
    side, opened, bought, sold, k = 1, time[0], 0.0, 0.0, 0
    for i in range(len(price)):
        while True:
            move = price[i] - start
            if side * move >= trend:
                close, new_side = start + side * trend, side
            elif -side * move >= reversal:
                close, new_side = start - side * reversal, -side
            else:
                break
            if k < out.shape[1]:
                out[:, k] = opened, time[i], start, max(high, close), min(low, close), close, new_side, side
                volume[:, k] = bought, sold
            k += 1
            start = high = low = close
            side, opened, bought, sold = new_side, time[i], 0.0, 0.0
        high, low = max(high, price[i]), min(low, price[i])
        bought += buy[i]
        sold += sell[i]
    return k


# ------------------------------------------------------------------------------------ the market


class Market:
    """All prices of one instrument. `market.until(moment)` is the same market as it was known then."""

    def __init__(self, time, price, buy, sell, tables, funding=None, open_interest=None, end=None):
        self.time, self.price, self.buy, self.sell = time, price, buy, sell
        self.funding = funding if funding is not None else pd.DataFrame({"time": [], "rate": []}, dtype=float)
        self.open_interest = (
            open_interest
            if open_interest is not None
            else pd.DataFrame({"time": [], "open_interest": []}, dtype=float)
        )
        self._tables = tables
        self.end = int(tables["minutes"]["start"][-1] + MINUTE) if end is None else end

    @classmethod
    def load(cls):
        about = CACHE / "about.json"
        if not about.exists() or json.loads(about.read_text())["version"] != VERSION:
            build_cache()
        tables = {name: dict(np.load(CACHE / f"{name}.npz")) for name in ("minutes", "profiles", "blocks")}
        funding, open_interest = (
            pd.DataFrame(dict(np.load(CACHE / f"{name}.npz"))) for name in ("funding", "open_interest")
        )
        return cls(*read_tape(CACHE), tables, funding, open_interest)

    @classmethod
    def from_trades(cls, time, price, buy, sell, **events):
        """A market from your own rows, sorted by time, with prices in tenths of a dollar."""
        return cls(time, price, buy, sell, derived_tables(time, price, buy, sell), **events)

    def until(self, moment):
        """The market as it was known at this moment, to test that an idea does not use later prices."""
        rows = int(np.searchsorted(self.time, moment, side="right"))
        known = {name: dict(table) for name, table in self._tables.items()}
        minutes, days = known["minutes"], known["profiles"]
        finished = int(np.searchsorted(minutes["start"] + MINUTE, moment, side="right"))
        known["minutes"] = {name: values[..., :finished] for name, values in minutes.items()}
        finished = int(np.searchsorted(days["start"] + DAY, moment, side="right"))
        known["profiles"] = {name: values[:finished] for name, values in days.items()}
        for name in known["blocks"]:
            width = LARGE if name.endswith("large") else SMALL
            known["blocks"][name] = known["blocks"][name][: rows // width]
        tape = (column[:rows] for column in (self.time, self.price, self.buy, self.sell))
        events = (table[table.time <= moment] for table in (self.funding, self.open_interest))
        return Market(*tape, known, *events, end=moment)

    @cached_property
    def payments(self):
        """First row after each funding payment, and the rates added up, with a zero in front."""
        rows = rows_at(self.time, self.funding["time"].to_numpy(np.int64))
        return rows, np.append(0.0, np.cumsum(self.funding["rate"].to_numpy()))

    @property
    def tape(self):
        """What the functions in trades.py need to follow a trade quickly."""
        blocks = self._tables["blocks"]
        return (self.time, self.price, blocks["high"], blocks["low"], blocks["high_large"], blocks["low_large"])

    def candles(self, size):
        """Finished candles of "5min", "4h", "1D", "1W" (from Monday) or "1M". Dollars, and volume in USD."""
        minutes = self._tables["minutes"]
        number, unit = re.fullmatch(r"(\d*)(min|h|D|W|M)", size).groups()
        begin, end = minutes["start"][0], minutes["start"][-1] + MINUTE
        if unit == "M":
            month = np.array([begin, end], "datetime64[ms]").astype("datetime64[M]")
            bounds = np.arange(month[0], month[1] + 1).astype("datetime64[ms]").astype(np.int64)
        else:
            length = int(number or 1) * {"min": MINUTE, "h": HOUR, "D": DAY, "W": WEEK}[unit]
            shift = MONDAY if unit == "W" else 0
            bounds = np.arange((begin - shift) // length * length + shift, end + 1, length)
        bounds = bounds[(bounds >= begin) & (bounds <= end)]  # only whole candles
        if len(bounds) < 2:
            return pd.DataFrame(columns=["start", "time", "open", "high", "low", "close", "buy", "sell"], dtype=float)
        prices, volume = merge_minutes(minutes["ohlc"], minutes["volume"], (bounds - begin) // MINUTE)
        table = {"start": bounds[:-1], "time": bounds[1:]}
        table |= {name: values / TICKS_PER_DOLLAR for name, values in zip(("open", "high", "low", "close"), prices)}
        return pd.DataFrame(table | {"buy": volume[0], "sell": volume[1]})

    def reversal_candles(self, trend=22.0, reversal=13.0):
        """Candles that end after `trend` dollars in their direction or `reversal` dollars against it.

        `side` is the direction of the candle, `turned` is true if the one before went the other way.
        """
        moves = round(trend * TICKS_PER_DOLLAR), round(reversal * TICKS_PER_DOLLAR)
        columns = (self.time, self.price, self.buy, self.sell)
        room = len(self.time) // 20 + 1_000  # enough for candles of a usual size
        while True:
            out, volume = np.empty((8, room), np.int64), np.empty((2, room))
            count = walk_reversal_candles(*columns, *moves, out, volume)
            if count <= room:
                break
            room = count
        out, volume = out[:, :count], volume[:, :count]
        start, time, *prices, side, before = out
        table = {"start": start, "time": time}
        table |= {name: values / TICKS_PER_DOLLAR for name, values in zip(("open", "high", "low", "close"), prices)}
        return pd.DataFrame(table | {"side": side, "turned": side != before, "buy": volume[0], "sell": volume[1]})

    @property
    def profiles(self):
        """Volume profile of every finished day: `poc`, `value_high` and `value_low`, in dollars."""
        days = self._tables["profiles"]
        levels = {name: days[name] / TICKS_PER_DOLLAR for name in ("poc", "value_high", "value_low")}
        return pd.DataFrame({"start": days["start"], "time": days["start"] + DAY} | levels)

    def volume_profiles(self, size, shift=0):
        """The same for every finished "4h", "1W" (from Monday), "1M" and so on, all of them `shift` ms later."""
        table = self.candles(size)[["start", "time"]] + shift
        table = table[table.time <= self.end]
        edges = np.append(table.start.to_numpy(), table.time.to_numpy()[-1:]).astype(np.int64)
        levels = profiles_between(rows_at(self.time, edges), self.price, self.buy, self.sell) / TICKS_PER_DOLLAR
        return table.assign(poc=levels[0], value_high=levels[1], value_low=levels[2])

    def at(self, moments, table):
        """For each moment the latest row of `table` that was known then, empty if there was none."""
        moments = np.asarray(moments)
        latest = np.searchsorted(table["time"].to_numpy(), moments, side="right") - 1
        if not len(table):
            return pd.DataFrame(np.nan, index=range(len(moments)), columns=table.columns)
        known = table.iloc[np.maximum(latest, 0)].reset_index(drop=True).astype(float)
        known[latest < 0] = np.nan
        return known

    def price_at(self, moments):
        """The last traded price at each moment, in dollars."""
        rows = np.searchsorted(self.time, np.asarray(moments), side="right") - 1
        return np.where(rows >= 0, self.price[np.maximum(rows, 0)] / TICKS_PER_DOLLAR, np.nan)
