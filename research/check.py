"""Is a trading idea worth more work? One command, one page, about a minute.

  python3 research/check.py                            everything that was tested so far, one line each
  python3 research/check.py sweeps                     research/ideas/sweeps.py
  python3 research/check.py sweeps run034              several at once, here the entries of a finished backtest
  python3 research/check.py run034 --split 2021-12-09 --hold "7 days"

An idea is a small file that says what it expects and returns its entries, see experiments/WORKFLOW.md.
Three questions are answered, after Bybit's fees and the real funding:

1. Do the entries know anything? They are compared with random ones on the same side in the same years.
2. Could another exit save the idea? About 200 combinations of stop, target and closing time.
3. Could a filter save it? A model picks the best tenth, and only ever learns from earlier years.

Verdicts:
  DEAD        No exit earns more than random entries plus the costs, not even with hindsight. Or the idea loses
              as it is, and the exit that was best in the first part loses in the second. No filter helps.
  NOT PROVEN  There may be something, but these entries can't show it.
  CANDIDATE   Either the idea's own exit earns in both parts, or the one that was best in the first part also
              earns in the second, with a t of 3 or more. Only now is a full backtest worth its hours.

Every result goes into experiments/results.csv, unless --no-save is given.
"""

import argparse
import csv
import fcntl
import importlib.util
import json
import re
import subprocess
import sys
import time as clock
from dataclasses import dataclass, field
from datetime import date
from pathlib import Path
from statistics import NormalDist

import numpy as np
import pandas as pd

from entry_filter import FEWEST_TO_LEARN, best_tenth, describe
from market import DAY, HOUR, MINUTE, Market, rows_at
from trades import Paths, duration, fees, follow_own, funding

ROOT = Path(__file__).resolve().parents[1]
IDEAS = Path(__file__).parent / "ideas"
RESULTS = ROOT / "experiments" / "results.csv"
HYPOTHESES = ROOT / "experiments" / "hypotheses.md"
COLUMNS = ["id", "idea", "question", "verdict", "after_costs", "error", "since", "entries", "tested", "version", "source", "note"]

RULES = ["stop", "half", "target", "trail", "until"]  # columns of an idea that are not facts about the entry
FEWEST = 30  # entries in each part, with less there is nothing to say
MOST = 100_000  # entries that are followed, a random sample is enough if there are more


# ------------------------------------------------------------------------------------- statistics


def mean_and_error(values, blocks, spread=0.0):
    """Entries of the same block of time are not independent of each other, so the error is per block.

    An exit that wins $2.50 each time and loses $1,000 once in a while looks safe until that happens. `spread`
    is how much random entries vary with the same exit, and the error is never smaller than theirs.
    """
    if len(values) < 2:
        return np.nan, np.nan
    mean = values.mean()
    sums = np.bincount(blocks - blocks.min(), weights=values - mean)
    least = (np.broadcast_to(spread, len(values)) ** 2).sum()
    return mean, np.sqrt(max((sums**2).sum(), least)) / len(values)


def needed_t(variants):
    """3 for a single idea, a little more if the best of several variants is looked for."""
    return NormalDist().inv_cdf(1 - (1 - NormalDist().cdf(3)) / variants)


# -------------------------------------------------------------------------------- testing an idea


@dataclass
class Judgement:
    entries: int
    per_day: float
    longs: float
    risk: float | None
    period: tuple
    notes: list
    verdict: str = "NOT PROVEN"
    reason: str = ""
    moves: list = field(default_factory=list)
    exits: pd.DataFrame | None = None
    chosen: pd.Series | None = None
    best: pd.Series | None = None
    by_year: dict = field(default_factory=dict)
    picked: tuple | None = None  # result of the filter's picks, its error, its t, and their number


def facts(entries):
    """What an idea says about its entries. Its rules, and the prices it only wants to see in a chart, don't count."""
    names = [name for name in entries if name not in ("time", "side", *RULES) and not name.startswith("line ")]
    return entries[names].select_dtypes(["number", "bool"]).astype(float)


class Test:
    def __init__(self, market, entries, hold, split, delay=100, seed=1):
        self.market, self.hold, self.notes = market, hold, []
        entries = entries.sort_values("time", kind="stable").reset_index(drop=True)
        moments = entries.time.to_numpy(np.int64)
        rows = rows_at(market.time, moments + delay)
        rows_known = np.minimum(rows, len(market.time) - 1)
        good = market.time[rows_known] + hold <= market.end
        self.drop(~good, "entries whose trade does not end before the data does")
        side = entries.side.to_numpy(np.int64)
        price = market.price[rows_known] / 10
        if "stop" in entries:
            risk = side * (price - entries.stop.to_numpy(float)) / price * 1e4
            behind = ~(risk > 0)
            self.drop(good & behind, "entries that had already passed their stop")
            good &= ~behind
        if copies := int(entries[good].duplicated(["time", "side"]).sum()):
            self.notes.append(f"Careful: {copies:,} entries have the same time and side as another one, so their trades count more than once.")
        self.found, rng = int(good.sum()), np.random.default_rng(seed)
        if self.found > MOST:
            self.notes.append(f"Followed: a random {MOST:,} of {self.found:,} entries.")
            good[np.flatnonzero(good)] = rng.permutation(self.found) < MOST
        self.entries = entries[good].reset_index(drop=True)
        self.moments, self.rows, self.side, self.price = moments[good], rows[good], side[good], price[good]
        self.risk = risk[good] if "stop" in entries else None
        self.start = market.time[self.rows]
        self.second = self.start >= split
        self.draw_random_entries(rng)

    def drop(self, wrong, what):
        if wrong.any():
            self.notes.append(f"Left out: {wrong.sum():,} {what}.")

    def draw_random_entries(self, rng):
        """At random moments of the same part, each with the side and the stop of one of the entries."""
        copies = int(np.clip(50_000 // max(len(self.rows), 1), 1, 100))
        self.owner = np.repeat(np.arange(len(self.rows)), copies)
        moments = np.empty(len(self.owner), np.int64)
        for part in (False, True):
            here = self.second[self.owner] == part
            if here.any():
                span = self.start[self.second == part]
                moments[here] = rng.integers(span.min(), span.max() + 1, here.sum())
        self.random_rows = rows_at(self.market.time, moments)

    def distances(self):
        """The idea's own exit, as distances in hundredths of a percent."""
        own = {"stop": self.risk if self.risk is not None else 0.0}
        for name in ("half", "target"):
            level = self.entries[name].to_numpy(float) if name in self.entries else self.price
            own[name] = np.nan_to_num(np.maximum(self.side * (level - self.price), 0)) / self.price * 1e4
        trail = self.entries["trail"].to_numpy(float) if "trail" in self.entries else 0.0
        own["trail"] = np.broadcast_to(trail / self.price * 1e4, len(self.rows))
        length = np.full(len(self.rows), self.hold)
        if "until" in self.entries:
            length = np.clip(self.entries["until"].to_numpy(np.int64) - self.start, 1, self.hold)
        return own, length

    def own_exit(self):
        own, length = self.distances()
        gross, at_target, _, ended = follow_own(self.market, self.rows, self.side, *own.values(), self.start + length)
        twin = {name: size if np.isscalar(size) else size[self.owner] for name, size in own.items()}
        until = self.market.time[self.random_rows] + length[self.owner]
        random = follow_own(self.market, self.random_rows, self.side[self.owner], *twin.values(), until)
        return (gross, at_target, ended), (random[0], random[1], random[3])

    def summary(self, name, close_after, result, random):
        """`edge`: result after costs, minus what random entries on that side made in that part without fees.

        `spread`: how much the results of these random entries vary.
        """
        gross, at_target, ended = result
        after_costs = gross - fees(at_target) - funding(self.market, self.rows, ended, self.side)
        side = self.side[self.owner]
        luck = random[0] - funding(self.market, self.random_rows, random[2], side)
        usual, spread = np.zeros((2, len(gross)))
        for part in (False, True):
            for direction in (-1, 1):
                alike = (self.second[self.owner] == part) & (side == direction)
                if alike.any():
                    here = (self.second == part) & (self.side == direction)
                    usual[here], spread[here] = np.nanmean(luck[alike]), np.nanstd(luck[alike])
        edge, blocks = after_costs - usual, self.start // max(DAY, 4 * close_after)
        row = {"name": name, "close_after": close_after, "gross": gross.mean()}
        for part, chosen in (("first", ~self.second), ("second", self.second), ("all", self.second | True)):
            row[f"{part}_net"], row[f"{part}_error"] = mean_and_error(after_costs[chosen], blocks[chosen])
            row[f"{part}_random"] = usual[chosen].mean() if chosen.any() else np.nan
            row[f"{part}_edge"], row[f"{part}_edge_error"] = mean_and_error(edge[chosen], blocks[chosen], spread[chosen])
            row[f"{part}_t"] = row[f"{part}_edge"] / row[f"{part}_edge_error"] if row[f"{part}_edge_error"] else np.nan
        return row, (after_costs, edge, spread)

    def exits(self):
        paths = Paths(self.market, self.rows, self.side, self.risk, self.hold)
        risk = None if self.risk is None else self.risk[self.owner]
        random = Paths(self.market, self.random_rows, self.side[self.owner], risk, self.hold)
        row, values = self.summary("the idea's own exit", self.hold, *self.own_exit())
        rows, self.results = [row], {row["name"]: values}
        for rule in paths.exits():
            row, values = self.summary(str(rule), rule.close_after, paths.result(rule), random.result(rule))
            rows.append(row)
            if row["all_t"] >= max(row["all_t"] for row in rows):  # only those that may be needed again
                self.results[row["name"]] = values
        return pd.DataFrame(rows)

    def moves(self):
        """Average move in the direction of the trade, before costs, against that of random entries."""
        rows = []
        for length in (5 * MINUTE, HOUR, 4 * HOUR, DAY, 3 * DAY, 7 * DAY, 28 * DAY):
            if length > self.hold:
                break
            moved = []
            for start, side in ((self.rows, self.side), (self.random_rows, self.side[self.owner])):
                end = np.searchsorted(self.market.time, self.market.time[start] + length) - 1
                entry = self.market.price[start].astype(float)
                moved.append(side * (self.market.price[end] - entry) / entry * 1e4)
            mean, error = mean_and_error(moved[0], self.start // max(DAY, 4 * length))
            rows.append((duration(length), mean, error, np.nanmean(moved[1])))
        return rows

    def filter(self, after_costs, edge, spread, close_after):
        """What the model's picks earn. It sees everything that was known at each entry."""
        extra = facts(self.entries)
        if self.risk is not None:
            extra["risk"] = self.risk
        seen = describe(self.market, self.start, self.side, self.price, extra)
        answer = best_tenth(seen, after_costs, self.start, self.hold)
        if answer is None:
            return None
        blocks = self.start // max(DAY, 4 * close_after)
        edge, edge_error = mean_and_error(edge[answer], blocks[answer], spread[answer])
        return *mean_and_error(after_costs[answer], blocks[answer]), edge / edge_error, int(answer.sum())

    def judge(self, wanted_t=3.0, learn=True):
        days = max((self.start.max() - self.start.min()) / DAY, 1) if len(self.start) else 1
        result = Judgement(
            entries=self.found, per_day=self.found / days, longs=float((self.side > 0).mean()),
            risk=None if self.risk is None else float(np.median(self.risk)),
            period=(self.start.min(), self.start.max()) if len(self.start) else (0, 0), notes=self.notes,
        )
        if min(self.second.sum(), (~self.second).sum()) < FEWEST:
            result.reason = f"Fewer than {FEWEST} entries in one of the two parts."
            return result
        table = self.exits()
        result.exits, result.moves = table, self.moves()
        own, chosen, best = table.iloc[0], table.loc[table.first_t.idxmax()], table.loc[table.all_t.idxmax()]
        result.chosen, result.best = chosen, best
        after_costs = self.results[own["name"]][0]
        year = self.start.astype("datetime64[ms]").astype("datetime64[Y]").astype(int) + 1970
        result.by_year = {int(now): (after_costs[year == now].mean(), int((year == now).sum())) for now in np.unique(year)}
        if learn:
            # The exit with the clearest result is the easiest to learn from.
            target = own if own.all_t >= best.all_t or own.all_error < best.all_error else best
            result.picked = self.filter(*self.results[target["name"]], target.close_after)
        self.decide(result, wanted_t)
        return result

    def decide(self, result, wanted_t):
        own, chosen, best = result.exits.iloc[0], result.chosen, result.best
        next_step = "Next: have it checked in a new chat, then a backtest in Rust."
        hopeless = best.all_edge <= 0
        only_hindsight = own.all_t <= -2 and chosen.second_edge <= 0
        if own.all_t >= wanted_t and own.first_net > 0 and own.second_net > 0:
            result.verdict = "CANDIDATE"
            result.reason = f"The idea's own exit earns {money(own.all_net)} over all years (t {own.all_t:.1f}). {next_step}"
        elif chosen.second_t >= wanted_t and chosen.second_net > 0 and chosen.first_edge > 0:
            result.verdict = "CANDIDATE"
            result.reason = (
                f"The exit that was best in the first part earns {money(chosen.second_net)} in the second "
                f"(t {chosen.second_t:.1f}). {next_step}"
            )
        elif result.picked and result.picked[2] >= wanted_t and result.picked[0] > 0:
            result.verdict = "CANDIDATE"
            result.reason = f"The filter's picks earn {money(result.picked[0])} (t {result.picked[2]:.1f}). {next_step}"
        elif (hopeless or only_hindsight) and result.picked and result.picked[2] >= 2:
            result.reason = "No exit pays for all entries, but the filter's picks may earn something. Find out what they have in common."
        elif hopeless:
            result.verdict = "DEAD"
            result.reason = "No exit earns more than random entries plus the costs, not even with hindsight" + (
                ", and the filter finds nothing either. " if result.picked else ". "
            ) + "That goes for every variant of it."
        elif only_hindsight:
            result.verdict = "DEAD"
            result.reason = (
                f"It loses as it is (t −{-own.all_t:.1f}), and the exit that was best in the first part loses in the second. "
                "The exits that earn something do so only with hindsight."
            )
        else:
            needed = result.entries * (wanted_t / best.all_t) ** 2
            years = f"{needed / result.per_day / 365:,.0f} years in this market"
            result.reason = f"The best exit, found with hindsight, has a t of {best.all_t:.1f}. " + (
                f"To prove an effect of that size takes at least {needed:,.0f} entries. There are {result.entries:,}, and it would take {years}."
                if needed > result.entries else
                "That would be enough, but it was picked because it did best on these prices. Only prices it hasn't seen can "
                f"prove it, with at least {needed:,.0f} entries. That takes {years}."
            )


# ------------------------------------------------------------------------------- ideas and runs


@dataclass
class Idea:
    name: str
    id: str
    question: str
    predicted: str
    hold: int
    split: int
    source: Path
    find: callable
    delay: int = 100  # ms between the signal and the fill
    candles: str = ""  # that its chart shows, for example "15min" or "22x13"


def milliseconds(text):
    return int(pd.Timedelta(text).total_seconds() * 1000)


def read_idea(name):
    path = IDEAS / f"{name}.py"
    if not path.exists():
        known = ", ".join(sorted(path.stem for path in IDEAS.glob("*.py")))
        raise SystemExit(f"There is no {path.relative_to(ROOT)}. Ideas: {known}")
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    text = " ".join((module.__doc__ or "").split())
    parts = re.fullmatch(r"(H\d{3}): (.+?) Predicted: (.+)", text)
    if not parts:
        raise SystemExit(
            f'{path.relative_to(ROOT)} has to start with """{next_number()}: the question? Predicted: what you expect."""'
        )
    hold, split = getattr(module, "HOLD", "1 day"), getattr(module, "SPLIT", "2022-07-01")
    split = pd.Timestamp(split).value // 1_000_000
    check_number(parts[1], path)
    candles = getattr(module, "CANDLES", "")
    return Idea(name, *parts.groups(), milliseconds(hold), split, path, module.find, candles=candles)


def numbers_of_ideas():
    texts = {path: path.read_text("utf-8") for path in IDEAS.glob("*.py")}
    return {path: found[1] for path, text in texts.items() if (found := re.match(r'"""(H\d+):', text))}


def next_number():
    used = [*numbers_of_ideas().values(), *(row["id"] for row in saved_results())]
    used += re.findall(r"^### (H\d+)", HYPOTHESES.read_text("utf-8"), re.MULTILINE)
    last = max(int(number[1:]) for number in used if re.fullmatch(r"H\d+", number))
    return f"H{last + 1:03d}"


def check_number(number, path):
    """Chats that work at the same time must not give one number to two ideas."""
    for other, taken in numbers_of_ideas().items():
        if taken == number and other != path:
            raise SystemExit(f"{number} already belongs to {other.relative_to(ROOT)}. The next free number is {next_number()}.")


def read_run(name):
    """The entries of a finished backtest, with the strategy's own exits as far as its trade list has them."""
    folder = ROOT / "experiments" / "exports" / name
    manifest = json.loads((folder / "manifest.json").read_text())
    strategy, bars = manifest["strategy"], manifest.get("bars") or ""

    def find(market):
        trades = pd.read_csv(next(folder.glob("trade_entries*.csv")))
        closed = pd.read_csv(next(folder.glob("trade_exits*.csv"))).set_index("trade_id").loc[trades.trade_id]
        closed, known = closed.reset_index(), trades.entry_ts_ms < market.end
        if trades.sl_distance_pct.notna().mean() > 0.95:  # a few trades of older runs have no stop
            known &= trades.sl_distance_pct.notna()
        trades, closed = trades[known].reset_index(drop=True), closed[known].reset_index(drop=True)
        entry, end = market.price_at(trades.entry_ts_ms), market.price_at(closed.exit_ts_ms)
        if trades.direction.isna().all():  # older runs don't say it, but their results do
            move, gained = 100 * (end / entry - 1), closed.pnl_pct.to_numpy()
            side = np.where(np.abs(move - gained) <= np.abs(move + gained), 1, -1)
        else:
            side = np.where(trades.direction.str.lower() == "long", 1, -1)
        table = pd.DataFrame({"time": trades.entry_ts_ms, "side": side})
        if trades.sl_distance_pct.notna().all():
            table["stop"] = entry * (1 - side * trades.sl_distance_pct)
        if (trades.acr_5m > 0).any():
            table["half"] = entry + side * trades.tp1_distance_acr * trades.acr_5m
            table["target"] = entry + side * trades.tp2_distance_acr * trades.acr_5m
        else:
            table["until"] = closed.exit_ts_ms
        facts = trades.select_dtypes("number").drop(columns=["trade_id", "entry_ts_ms"])
        return table.join(facts.loc[:, facts.nunique() > 1].add_prefix("own "))

    split = pd.Timestamp("2022-07-01").value // 1_000_000
    question = f"Do the entries of {strategy} know anything?"
    candles = bars if re.fullmatch(r"[\d.]+x[\d.]+", bars) else ""
    return Idea(name, name, question, "", DAY, split, folder, find, delay=0, candles=candles)


def variants(found):
    return found if isinstance(found, dict) else {"": found}


def looks_ahead(idea, market, found):
    """Runs the idea again on a market that ends earlier. What it found before that moment must not change."""
    moments = np.concatenate([table.time.to_numpy() for table in found.values()])
    for share in (0.35, 0.8):
        end = int(np.quantile(moments, share)) + 7 * MINUTE + 1_234
        then = variants(idea.find(market.until(end)))
        for name, table in found.items():
            columns = [column for column in table if column != "until"]
            now = table.loc[table.time <= end, columns].reset_index(drop=True)
            before = then[name].loc[then[name].time <= end, columns].reset_index(drop=True)
            if len(now) != len(before) or not np.allclose(
                now.astype(float), before.astype(float), rtol=1e-9, atol=1e-9, equal_nan=True
            ):
                return pd.Timestamp(end, unit="ms")
    return None


# ------------------------------------------------------------------------------------- the page


def money(value):
    size = abs(value)
    return f"{'−' if value < 0 else '+'}${size:.0f}" if size >= 100 else f"{'−' if value < 0 else '+'}${size:.2f}"


def number(value, error=None):
    if not np.isfinite(value):
        return "–"
    digits = 0 if abs(value) >= 100 else 1 if abs(value) >= 20 else 2
    text = f"{value:+.{digits}f}".replace("-", "−")
    return text if error is None else f"{text} ± {error:.{digits}f}"


def day(ms):
    return f"{pd.Timestamp(ms, unit='ms'):%Y-%m-%d}"


def page(idea, variant, result):
    lines = [f"{idea.name}{': ' * bool(variant)}{variant}  ({idea.id})  {idea.question}"]
    if idea.predicted:
        lines.append(f"Predicted: {idea.predicted}")
    risk = "" if result.risk is None else f", stop {result.risk / 100:.2f} % away (median)"
    lines.append(
        f"{result.entries:,} entries from {day(result.period[0])} to {day(result.period[1])}, {result.per_day:.1f} a day, "
        f"{100 * result.longs:.0f} % long{risk}, closed after {duration(idea.hold)} at the latest"
    )
    lines += result.notes
    if result.exits is not None:
        lines += ["", "All results in $ per $10,000. Random: entries on the same side at random moments of the same years."]
        lines += ["", "1. What the entries know: average move before costs", f"   {'after':32}{'entries':>18}{'random':>10}"]
        lines += [f"   {name:32}{number(mean, error):>18}{number(luck):>10}" for name, mean, error, luck in result.moves]
        split = day(idea.split)
        lines += ["", "2. Exits: result after costs, and that of random entries without fees"]
        lines.append(f"   {'':34}{f'before {split}':>26}{f'since {split}':>28}")
        for label, row in (
            ("The idea's own exit", result.exits.iloc[0]),
            (f"Best of {len(result.exits)} before {split}", result.chosen),
            ("Best of all years, with hindsight", result.best),
        ):
            cells = []
            for part in ("first", "second"):
                random = f"({number(row[part + '_random'])})"
                cells.append(f"{number(row[part + '_net'], row[part + '_error'])}{random:>9}")
            rule = "" if row["name"] == result.exits["name"][0] else f"   {row['name']}"
            lines.append(f"   {label:34}{cells[0]:>26}{cells[1]:>28}{rule}")
        positive = int((result.exits.all_edge > 0).sum())
        lines.append(f"   {positive} of {len(result.exits)} exits earn more than random entries plus the costs.")
        if result.picked:
            net, error, _, count = result.picked
            lines += ["", f"3. Filter: the tenth that a model likes best makes {number(net, error)} after costs ({count:,} entries)."]
        else:
            lines += ["", f"3. Filter: not tried, the model needs {FEWEST_TO_LEARN:,} entries of earlier years to learn from."]
        years = ", ".join(f"{year}: {number(net)} ({count:,})" for year, (net, count) in result.by_year.items())
        lines += ["", f"By year, own exit after costs (entries): {years}"]
    return "\n".join([*lines, "", f"{result.verdict}. {result.reason}"])


def version_of(path):
    """Git's name for exactly this content, so `git show <version>` brings it back. Runs know their version already."""
    if path.is_dir():
        return json.loads((path / "manifest.json").read_text())["strategy_version"]
    return subprocess.run(["git", "hash-object", path], capture_output=True, text=True, check=True).stdout[:12]


def saved_results():
    if not RESULTS.exists():
        return []
    with RESULTS.open(encoding="utf-8", newline="") as file:
        return list(csv.DictReader(file))


def told_in_hypotheses():
    """Number, title and state of everything in hypotheses.md."""
    for text in re.split(r"^### ", HYPOTHESES.read_text("utf-8"), flags=re.MULTILINE)[1:]:
        if title := re.match(r"(H\d{3}): (.+)", text):
            state = re.search(r"^\*\*State\*\*: \**([\w-]+)", text, re.MULTILINE)
            yield title[1], title[2], state[1].lower() if state else "open"


def overview():
    """Every question that was ever tested, one line each, and the next free number."""
    rows = saved_results()
    found = {row["id"] for row in rows}
    rows += [
        {"id": number, "idea": "hypotheses.md", "question": title, "verdict": state, "after_costs": ""}
        for number, title, state in told_in_hypotheses() if number not in found
    ]
    rows.sort(key=lambda row: (not re.fullmatch(r"H\d+", row["id"]), row["id"]))
    lines = [f"{'':6}{'verdict':14}{'result':>14}  question (result in $ per $10,000 after costs)"]
    for row in rows:
        name, error = row["id"] if row["id"].startswith("H") else "", row.get("error")
        result = number(float(row["after_costs"]), float(error) if error else None) if row["after_costs"] else ""
        source = f" [{row['idea']}]" if row["idea"] else ""
        lines.append(f"{name:6}{row['verdict'][:13]:14}{result:>14}  {row['question']}{source}")
    return "\n".join([*lines, "", f"Next free number: {next_number()}. Details: experiments/results.csv"])


def save(idea, variant, result):
    """One line per idea. A new result replaces the old one, git keeps the history."""
    name = f"{idea.name}: {variant}" if variant else idea.name
    row = dict(
        id=idea.id, idea=name, question=idea.question, verdict=result.verdict.lower(), entries=result.entries,
        tested=date.today().isoformat(), version=version_of(idea.source), source=str(idea.source.relative_to(ROOT)),
        after_costs="", error="", since=day(idea.split), note=result.reason,
    )
    if result.exits is not None:  # the idea as it is, in the second part
        own = result.exits.iloc[0]
        row |= {"after_costs": f"{own.second_net:.2f}", "error": f"{own.second_error:.2f}"}
    with RESULTS.open("a+", encoding="utf-8", newline="") as file:
        fcntl.flock(file, fcntl.LOCK_EX)  # another chat may save its result at the same moment
        file.seek(0)
        rows = list(csv.DictReader(file))
        same = [k for k, old in enumerate(rows) if (old["id"], old["idea"]) == (idea.id, name)]
        if same:
            rows[same[0]] = row
        else:
            rows.append(row)
        file.seek(0)
        file.truncate()
        writer = csv.DictWriter(file, COLUMNS, lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)


def check(idea, market, learn=True):
    found = {name: table.reset_index(drop=True) for name, table in variants(idea.find(market)).items()}
    if not sum(map(len, found.values())):
        raise SystemExit(f"{idea.name} found no entries.")
    if idea.source.suffix == ".py":
        moment = looks_ahead(idea, market, found)
        if moment is not None:
            raise SystemExit(
                f"{idea.name} looks into the future: with prices only until {moment:%Y-%m-%d %H:%M} its earlier entries are "
                "different. Use market.at(), and a candle only from its `time` on."
            )
    wanted = needed_t(len(found))
    return {name: Test(market, table, idea.hold, idea.split, idea.delay).judge(wanted, learn) for name, table in found.items()}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("ideas", nargs="*", help="names of files in research/ideas, or run ids; none shows all results")
    parser.add_argument("--split", help="first day of the second part")
    parser.add_argument("--hold", help='close trades after this time at the latest, for example "7 days"')
    parser.add_argument("--no-save", action="store_true", help="leave experiments/results.csv as it is")
    options = parser.parse_args()
    if not options.ideas:
        print(overview())
        return
    market = Market.load()
    for name in options.ideas:
        started = clock.time()
        is_run = (ROOT / "experiments" / "exports" / name / "manifest.json").exists()
        idea = read_run(name) if is_run else read_idea(name)
        idea.hold = milliseconds(options.hold) if options.hold else idea.hold
        idea.split = pd.Timestamp(options.split).value // 1_000_000 if options.split else idea.split
        for variant, result in check(idea, market).items():
            print("\n" + page(idea, variant, result))
            if not options.no_save:
                save(idea, variant, result)
        print(f"[{clock.time() - started:.0f} s]", flush=True)


if __name__ == "__main__":
    sys.exit(main())
