"""Shows the trades of an idea or a backtest on one page: candles, levels, CVD, stop, target and result of each trade.

    python3 research/chart.py trap_scenarios                          every variant, up to 600 trades
    python3 research/chart.py trap_scenarios --variant "two timeframes" --candles 15min
    python3 research/chart.py sweeps --exit "stop 2 %, no target, closed after 7 days"
    python3 research/chart.py run034 --picture                        also takes a picture of the page

The page is a single file in reports/charts/. It opens in any browser, and as an artifact on claude.ai. Every trade
is counted as in check.py, with the idea's own exit or with one in the words that check.py prints. Columns of an idea
that start with "line " are prices that the page draws with their name, for example "line last low".
"""

import argparse
import base64
import gzip
import html
import json
import re
import shutil
import subprocess
import sys
import time as clock
from pathlib import Path

import numpy as np

from check import ROOT, Test, facts, mean_and_error, milliseconds, number, read_idea, read_run, saved_results, variants, version_of
from market import DAY, HOUR, MINUTE, MONDAY, TICKS_PER_DOLLAR, WEEK, Market, rows_at
from trades import Exit, duration, fees, first_touch, follow_own, funding

TEMPLATE = Path(__file__).with_name("chart.html")
PAGES = ROOT / "reports" / "charts"  # not in git
SIZES = {"1min": MINUTE, "5min": 5 * MINUTE, "15min": 15 * MINUTE, "1h": HOUR, "4h": 4 * HOUR, "1D": DAY}
BEFORE, AFTER, LONGEST = 70, 30, 400  # candles before the entry, after the exit, and from the entry on at most
STOPPED, HALF, TARGET, TIME = range(4)  # how a trade ended
EXIT = re.compile(r"(?:(own|no) stop|stop ([\d.]+) %), (?:no target|target ([\d.]+) (%|x risk)), closed after (\d+ \w+)")


def read_exit(words):
    """An exit in the words of the check, for example "stop 2 %, no target, closed after 1 day"."""
    parts = EXIT.fullmatch(words.strip())
    if not parts:
        raise SystemExit(f"This is not an exit as check.py prints it: {words}")
    own, stop, target, unit, length = parts.groups()
    of_risk = unit == "x risk"
    stop = "own" if own == "own" else None if own else 100 * float(stop)
    target = None if target is None else float(target) * (1 if of_risk else 100)
    return Exit(stop, target, milliseconds(length), of_risk)


def levels(market, moments, large):
    """The usual levels, as they were known at each moment, in dollars. `large` candles only get those of week and month."""
    day, week = moments // DAY * DAY, (moments - MONDAY) // WEEK * WEEK + MONDAY
    month = moments.astype("datetime64[ms]").astype("datetime64[M]").astype("datetime64[ms]").astype(np.int64)
    found = {}
    for letter, start, size in (("d", day, "1D"), ("w", week, "1W"), ("m", month, "1M")):
        if letter == "d" and large:
            continue
        first = market.price[rows_at(market.time, start)] / TICKS_PER_DOLLAR
        found[f"{letter}Open"] = np.where(start >= market.time[0], first, np.nan)
        last = market.at(moments, market.candles(size))
        found |= {f"p{letter}High": last.high.to_numpy(), f"p{letter}Low": last.low.to_numpy()}
    if not large:
        profile = market.at(moments, market.profiles)
        found |= {"pdVAH": profile.value_high, "pdPOC": profile.poc, "pdVAL": profile.value_low}
    return {name: np.asarray(values, float) for name, values in found.items()}


def vwap(market, moments):
    """Average price of the day so far, weighted by volume, from minute candles."""
    minute = market.candles("1min")
    volume, day = minute.buy + minute.sell, minute.start // DAY
    value = (minute.high + minute.low + minute.close) / 3 * volume
    average = (value.groupby(day).cumsum() / volume.groupby(day).cumsum()).ffill().to_numpy()
    last = np.searchsorted(minute.time.to_numpy(), moments, side="right") - 1
    return np.where(last >= 0, average[np.maximum(last, 0)], np.nan)


def pack(columns):
    """Whole numbers as differences, their bytes sorted by weight and zipped: a tenth of the size."""
    steps = np.concatenate([np.diff(column, prepend=0) for column in columns]).astype("<i4")
    return base64.b64encode(gzip.compress(steps.view(np.uint8).reshape(-1, 4).T.tobytes(), 9)).decode()


class Followed:
    """All trades of one variant, counted as in the check, with the idea's own exit or with another one."""

    def __init__(self, market, idea, table, rule=None):
        self.length = rule.close_after if rule else idea.hold
        self.test = test = Test(market, table, max(idea.hold, self.length), idea.split, idea.delay)
        sizes, length = test.distances()
        if rule:
            if test.risk is None and (rule.stop == "own" or rule.of_risk):
                raise SystemExit(f"{idea.name} has no stop of its own.")
            target = (rule.target or 0.0) * (test.risk if rule.of_risk else 1)
            sizes = {"stop": test.risk if rule.stop == "own" else rule.stop or 0.0, "half": 0.0, "target": target, "trail": 0.0}
            length = self.length
        self.sizes = {name: np.broadcast_to(np.asarray(size, float), len(test.rows)) for name, size in sizes.items()}
        self.until = test.start + length
        gross, at_target, _, self.ended = follow_own(market, test.rows, test.side, *self.sizes.values(), self.until)
        self.net = gross - fees(at_target) - funding(market, test.rows, self.ended, test.side)
        in_time = self.ended < np.searchsorted(market.time, self.until) - 1
        self.how = np.where(at_target == 1, TARGET, np.where(~in_time, TIME, np.where(at_target > 0, HALF, STOPPED)))
        self.end = market.time[self.ended]

    def half(self, pick):
        """The row in which half of the trade was closed at its first target, -1 if that never happened."""
        test, size, ended = self.test, self.sizes["half"][pick], self.ended[pick]
        if not size.any():
            return np.full(len(pick), -1)
        unit = test.price[pick] * TICKS_PER_DOLLAR / 1e4
        distances = ((sizes * unit)[:, None] for sizes in (size, self.sizes["stop"][pick]))
        row = first_touch(*test.market.tape, test.rows[pick], test.side[pick], *distances, self.until[pick])[0][:, 0]
        return np.where((size == 0) | (row > ended), -1, row)

    def describe(self, idea, name):
        """Numbers about all of them, also about those that are not on the page, and what the check said."""
        test, order = self.test, np.argsort(self.ended, kind="stable")
        added_up = np.append(0.0, np.cumsum(self.net[order]))
        fall = (np.maximum.accumulate(added_up) - added_up).max()
        years = (self.end.max() - test.start.min()) / (365.25 * DAY)
        shown = np.unique(np.linspace(0, len(order), min(len(order) + 1, 1_500)).astype(int))
        times = np.append(test.start.min(), self.end[order])
        error = mean_and_error(self.net, test.start // max(DAY, 4 * self.length))[1]
        this = (idea.id, f"{idea.name}: {name}" if name else idea.name, version_of(idea.source))
        saved = next((row for row in saved_results() if (row["id"], row["idea"], row["version"]) == this), {})
        return {
            "name": name, "count": len(order), "net": round(float(self.net.mean()), 2), "error": round(float(np.nan_to_num(error)), 2),
            "total": round(added_up[-1]), "fall": round(fall), "calmar": round(added_up[-1] / years / fall, 2) if fall else None,
            "curve": [[int(times[k]), round(added_up[k], 1)] for k in shown],
            "verdict": saved.get("verdict", ""), "reason": saved.get("note", ""), "notes": test.notes,
        }


def pick_candles(market, size, start, end):
    """The candles of the page. Without a size the largest with which a usual trade is still 25 candles long."""
    if reversal := re.fullmatch(r"([\d.]+)x([\d.]+)", size):
        return size, market.reversal_candles(*map(float, reversal.groups())), False
    usual = max(np.median(end - start) / 25, MINUTE)
    size = size or [name for name in SIZES if SIZES[name] <= usual][-1]
    return size, market.candles(size), SIZES[size] >= 4 * HOUR


def build(idea, market, wanted="", candles="", most=600, rule=None, seed=1):
    """Everything the page shows, as a dictionary, and its candles."""
    found = {name: table for name, table in variants(idea.find(market)).items() if len(table) and wanted.lower() in name.lower()}
    followed = {name: Followed(market, idea, table.reset_index(drop=True), rule) for name, table in found.items()}
    followed = {name: trades for name, trades in followed.items() if len(trades.net)}
    if not followed:
        raise SystemExit(f"{idea.name} has no entries" + (f" in a variant with “{wanted}” in its name." if wanted else "."))
    rng = np.random.default_rng(seed)
    picks = [np.sort(rng.permutation(len(trades.net))[: max(most // len(followed), 20)]) for trades in followed.values()]
    start = np.concatenate([trades.test.start[pick] for trades, pick in zip(followed.values(), picks)])
    end = np.concatenate([trades.end[pick] for trades, pick in zip(followed.values(), picks)])

    size, candle, large = pick_candles(market, candles or idea.candles, start, end)
    closes = candle.time.to_numpy()
    first, last = np.searchsorted(closes, start), np.searchsorted(closes, end)
    begin = np.maximum(first - BEFORE, 0)
    stop = np.minimum(np.minimum(last + AFTER, first + LONGEST), len(closes) - 1) + 1
    offset = np.append(0, np.cumsum(stop - begin))
    seen = candle.iloc[np.concatenate([np.arange(a, z) for a, z in zip(begin, stop)])]
    interest = market.at(seen.time, market.open_interest)
    fresh = (seen.time.to_numpy() - interest.time.to_numpy()) <= max(HOUR, SIZES.get(size, 0))
    zero = int(market.time[0] // DAY * DAY)
    tenths = lambda moments: (np.asarray(moments, np.int64) - zero) // 100  # of a second
    ticks = lambda prices: np.rint(np.nan_to_num(prices) * TICKS_PER_DOLLAR).astype(np.int64)
    columns = [
        tenths(seen.time), tenths(seen.start), *(ticks(seen[name]) for name in ("open", "high", "low", "close")),
        np.rint((seen.buy - seen.sell).to_numpy() / 1e3).astype(np.int64), ticks(vwap(market, seen.time.to_numpy())),
        np.where(fresh, np.nan_to_num(interest.open_interest.to_numpy()) / 1e4, 0).astype(np.int64),
    ]
    known = levels(market, start, large)
    page = {
        "id": idea.id, "name": idea.name, "question": idea.question, "zero": zero, "candles": size, "columns": len(columns),
        "exit": f"This page shows another exit than the idea’s own: {rule}. If it was chosen because it did best, expect less from it in the future." if rule else f"The exit is the idea’s own, after {duration(idea.hold)} at the latest.",
        "levels": list(known), "facts": [], "variants": [], "trades": [],
    }
    k = 0
    for number_of_variant, ((name, trades), pick) in enumerate(zip(followed.items(), picks)):
        test, half = trades.test, trades.half(pick)
        about = {name: values for name, values in facts(test.entries).items() if values.notna().any()}
        lines = [column for column in test.entries if column.startswith("line ")]
        page["variants"].append({**trades.describe(idea, name), "shown": len(pick)})
        page["facts"].append([[name.removeprefix("own ").replace("_", " "), round(float(values.median()), 6)] for name, values in about.items()])
        for row, at_half in zip(pick, half):
            price, side, entry = float(test.price[row]), int(test.side[row]), test.entries.iloc[row]
            at = lambda name, way: round(price * (1 + way * side * trades.sizes[name][row] / 1e4), 1) if trades.sizes[name][row] else None
            page["trades"].append({
                "v": number_of_variant, "s": side, "t": int(tenths(start[k])), "p": price,
                "stop": at("stop", -1), "half": at("half", 1), "target": at("target", 1),
                "h": None if at_half < 0 else int(tenths(market.time[at_half])), "x": int(tenths(end[k])),
                "xp": float(market.price[trades.ended[row]]) / TICKS_PER_DOLLAR, "how": int(trades.how[row]), "net": round(float(trades.net[row]), 2),
                "a": int(offset[k]), "n": int(stop[k] - begin[k]),  # its candles: the first one, and how many
                "levels": [None if np.isnan(values[k]) else round(float(values[k]), 1) for values in known.values()],
                "lines": [[column[5:], round(float(entry[column]), 1)] for column in lines if np.isfinite(entry[column])],
                "facts": [round(float(values[row]), 6) if np.isfinite(values[row]) else None for values in about.values()],
            })
            k += 1
    return page, pack(columns)


def write(page, candles, path):
    name = page["name"].replace("_", " ").capitalize()
    about = f"Interactive chart with {len(page['trades'])} trades on Bybit BTCUSD for the question: {page['question']} " \
        f"Candles, price levels, VWAP, CVD and open interest, with entry, stop, target and result of each trade ({page['id']})."
    data = json.dumps(page, ensure_ascii=False, separators=(",", ":"), allow_nan=False).replace("<", "\\u003c")
    text = TEMPLATE.read_text("utf-8")
    for key, value in {"TITLE": html.escape(f"{name} chart"), "SEARCH": html.escape(about[:590]), "DATA": data, "CANDLES": candles}.items():
        text = text.replace(f"@@{key}@@", value)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, "utf-8")


def picture(path):
    """Opens the page in a Chrome without a window, to look at it before it is shown to anyone."""
    chrome = shutil.which("google-chrome") or "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
    target = path.with_suffix(".png")
    options = ["--headless=new", "--hide-scrollbars", "--window-size=1440,1250", "--virtual-time-budget=6000", f"--screenshot={target}"]
    subprocess.run([chrome, *options, path.as_uri()], capture_output=True, check=True, timeout=60)
    return target


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("idea", help="name of a file in research/ideas, or a run id")
    parser.add_argument("--variant", default="", help="only variants with these words in their name")
    parser.add_argument("--candles", default="", help="1min, 5min, 15min, 1h, 4h, 1D, or 22x13 for reversal candles")
    parser.add_argument("--exit", default="", help='another exit than the idea\'s own, in the words of check.py: "own stop, target 2 %%, closed after 1 day"')
    parser.add_argument("--most", type=int, default=600, help="trades on the page, picked at random if there are more (600)")
    parser.add_argument("--picture", action="store_true", help="also save a picture of the page")
    options = parser.parse_args()
    started = clock.time()
    is_run = (ROOT / "experiments" / "exports" / options.idea / "manifest.json").exists()
    idea = read_run(options.idea) if is_run else read_idea(options.idea)
    rule = read_exit(options.exit) if options.exit else None
    page, candles = build(idea, Market.load(), options.variant, options.candles, options.most, rule)
    path = PAGES / (re.sub(r"\W+", "_", f"{idea.name} {options.variant}".strip()) + ".html")
    write(page, candles, path)
    for variant in page["variants"]:
        result = f"{number(variant['net'], variant['error'])} after costs, {variant['count']:,} trades, {variant['shown']:,} on the page"
        print(f"{variant['name'] or page['name']}: {result}")
    print(f"{path} ({path.stat().st_size / 1e6:.1f} MB, candles {page['candles']})")
    if options.picture:
        print(picture(path))
    print(f"[{clock.time() - started:.0f} s]")


if __name__ == "__main__":
    sys.exit(main())
