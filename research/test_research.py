"""python3 -m pytest research -q      (about a minute, needs neither the SSD nor the price cache)

Everything runs on made-up prices. The fast calculations are compared with slow and simple ones, and
the verdict has to be right where the answer is known: random entries and an edge that was planted.
"""

import base64
import gzip
import json
import re
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace

import numpy as np
import pandas as pd
import pytest

import chart
import check
import trade_list
from market import DAY, HOUR, LAST_DAY, MINUTE, Market, end_of_data, rows_at
from trades import Exit, Paths, fees, follow_own, funding

START = pd.Timestamp("2021-01-01").value // 1_000_000


def made_up(days, rows_a_day=4_000, seed=0, push=None):
    """A random walk that moves about 3 % a day. `push` adds (moments, sides, length, total) on top."""
    rng = np.random.default_rng(seed)
    time = START + np.sort(rng.integers(0, days * DAY, days * rows_a_day))
    steps = rng.normal(0, 0.03 / np.sqrt(rows_a_day), len(time))
    if push is not None:
        moments, sides, length, total = push
        change = np.zeros(len(time) + 1)
        first, last = np.searchsorted(time, moments), np.searchsorted(time, moments + length)
        np.add.at(change, first, sides * total / np.maximum(last - first, 1))
        np.add.at(change, last, -sides * total / np.maximum(last - first, 1))
        steps += np.cumsum(change)[:-1]
    price = np.rint(300_000 * np.exp(np.cumsum(steps))).astype(np.int32)
    buy, sell = (rng.exponential(1_000, len(time)).astype(np.float32) for _ in range(2))
    payments = np.arange(START, START + days * DAY, 8 * HOUR)
    funding = pd.DataFrame({"time": payments, "rate": rng.normal(1e-4, 1e-4, len(payments))})
    return Market.from_trades(time, price, buy, sell, funding=funding)


@pytest.fixture(scope="module")
def market():
    return made_up(days=120)


@pytest.fixture(scope="module")
def trades(market):
    rng = np.random.default_rng(5)
    rows = np.sort(rng.integers(0, len(market.time) - 20_000, 300))
    return rows, rng.choice([-1, 1], len(rows)), rng


def slow_follow(market, row, side, stop, half, target, trail, until):
    entry = float(market.price[row])
    stop, half, target, trail = (size * entry / 1e4 for size in (stop, half, target, trail))
    floor = -stop if stop else -np.inf
    left, gained, at_target, best, ended = 1.0, 0.0, 0.0, 0.0, row
    for i in range(row + 1, len(market.time)):
        if market.time[i] >= until:
            break
        ended = i
        gain = side * (market.price[i] - entry)
        if gain <= floor:
            return (gained + left * gain) / entry * 1e4, at_target, best / entry * 1e4, i
        if half and left == 1 and gain > half:
            gained, at_target, left, floor = half / 2, 0.5, 0.5, max(floor, 0)
        if target and gain > target:
            return (gained + left * target) / entry * 1e4, at_target + left, max(best, gain) / entry * 1e4, i
        best = max(best, gain)
        if trail:
            floor = max(floor, best - trail)
    gained += left * side * (market.price[ended] - entry)
    return gained / entry * 1e4, at_target, best / entry * 1e4, ended


def test_trades_are_followed_correctly(market, trades):
    rows, side, rng = trades
    sizes = [rng.choice([0, 5, 20, 80, 300], len(rows)).astype(float) for _ in range(4)]
    until = market.time[rows] + rng.choice([10 * MINUTE, 5 * HOUR, 3 * DAY], len(rows))
    fast = np.array(follow_own(market, rows, side, *sizes, until))
    slow = np.array([slow_follow(market, *job) for job in zip(rows, side, *sizes, until)]).T
    np.testing.assert_allclose(fast, slow, atol=1e-9)


def test_every_exit_gives_the_same_result_as_following_the_trade(market, trades):
    rows, side, rng = trades
    risk = rng.uniform(5, 150, len(rows))
    paths = Paths(market, rows, side, risk, DAY)
    for rule in list(paths.exits())[::7]:
        stop = risk if rule.stop == "own" else rule.stop or 0.0
        target = rule.target * risk if rule.of_risk else rule.target or 0.0
        until = market.time[rows] + rule.close_after
        expected = follow_own(market, rows, side, stop, 0.0, target, 0.0, until)
        result = paths.result(rule)
        np.testing.assert_allclose(result[0], expected[0], atol=1e-9, err_msg=str(rule))
        np.testing.assert_array_equal(result[1], expected[1], err_msg=str(rule))
        np.testing.assert_array_equal(result[2], expected[3], err_msg=str(rule))


@pytest.mark.parametrize("size, rule", [("5min", "5min"), ("4h", "4h"), ("1D", "1D"), ("1W", "W-MON"), ("1M", "MS")])
def test_candles(market, size, rule):
    ticks = pd.DataFrame({"price": market.price / 10, "buy": market.buy.astype(float)})
    ticks.index = pd.to_datetime(market.time, unit="ms")
    options = {"label": "left", "closed": "left"}
    expected = ticks.price.resample(rule, **options).ohlc().assign(buy=ticks.buy.resample(rule, **options).sum())
    candles = market.candles(size).set_index(pd.to_datetime(market.candles(size).start, unit="ms"))
    assert len(candles) >= len(expected) - 2  # without the first and the last one if they are not whole
    both = candles.join(expected.dropna(), rsuffix="_expected", how="inner")
    assert len(both) > 2
    for name in ("open", "high", "low", "close", "buy"):
        np.testing.assert_allclose(both[name], both[f"{name}_expected"], rtol=1e-6)


def test_the_past_does_not_change_when_time_goes_on(market):
    moment = START + 50 * DAY + 13 * HOUR + 7 * MINUTE + 33_123
    then = market.until(moment)
    for size in ("1min", "15min", "4h", "1D", "1W", "1M"):
        now = market.candles(size)
        pd.testing.assert_frame_equal(then.candles(size), now[now.time <= moment])
    now = market.reversal_candles()
    pd.testing.assert_frame_equal(then.reversal_candles(), now[now.time <= moment])
    pd.testing.assert_frame_equal(then.profiles, market.profiles[market.profiles.time <= moment])
    for shift in (0, 3 * DAY):
        weeks = market.volume_profiles("1W", shift)
        pd.testing.assert_frame_equal(then.volume_profiles("1W", shift), weeks[weeks.time <= moment])


@pytest.mark.parametrize(("size", "shift"), [("4h", 0), ("1D", 0), ("1D", 8 * HOUR), ("1W", 0), ("1W", 2 * DAY), ("1M", 0)])
def test_the_value_area_holds_70_percent_of_the_volume(market, size, shift):
    profiles = market.volume_profiles(size, shift)
    assert len(profiles) >= 3
    assert (profiles.start == market.candles(size).start[: len(profiles)] + shift).all() and (profiles.time <= market.end).all()
    for period in profiles[:: max(len(profiles) // 20, 1)].itertuples():
        rows = (market.time >= period.start) & (market.time < period.time)
        traded = {}
        for price, buy, sell in zip(market.price[rows], market.buy[rows], market.sell[rows]):
            row = int(price) // 100 * 10  # rows of $10
            traded[row] = traded.get(row, 0.0) + float(buy) + float(sell)
        poc = max(sorted(traded), key=traded.get)
        low, high = poc, poc  # grows by two rows at a time, to the side with more volume
        while sum(volume for row, volume in traded.items() if low <= row <= high) < 0.7 * sum(traded.values()):
            above = sum(traded.get(high + step, 0.0) for step in (10, 20)) if high < max(traded) else -1
            below = sum(traded.get(low - step, 0.0) for step in (10, 20)) if low > min(traded) else -1
            high, low = (min(high + 20, max(traded)), low) if above >= below else (high, max(low - 20, min(traded)))
        assert (period.poc, period.value_high, period.value_low) == (poc + 5, high + 10, low), size
    if size == "1D" and not shift:
        pd.testing.assert_frame_equal(profiles.iloc[:50], market.profiles.iloc[:50])


def test_reversal_candles(market):
    start, side, expected = market.price[0] // 220 * 220, 1, []
    for moment, price in zip(market.time[:60_000], market.price[:60_000]):
        while True:
            if side * (price - start) >= 220:
                start, turned = start + side * 220, False
            elif side * (price - start) <= -130:
                start, side, turned = start - side * 130, -side, True
            else:
                break
            expected.append((moment, start / 10, side, turned))
    candles = market.until(market.time[60_000 - 1]).reversal_candles()
    assert len(expected) > 1_000
    assert list(candles[["time", "close", "side", "turned"]].itertuples(index=False, name=None)) == expected


def test_costs(market):
    start, end = np.array([1_000, 1_000]), np.array([9_000, 9_000])
    during = market.funding.time.between(market.time[1_000], market.time[9_000], inclusive="right")
    rates = market.funding.rate[during].sum() * 1e4
    assert during.sum() >= 5
    np.testing.assert_allclose(funding(market, start, end, np.array([1, -1])), [rates, -rates])
    np.testing.assert_allclose(fees(np.array([0.0, 0.5, 1.0])), [11, 9.25, 7.5])


def test_no_price_after_2024_is_ever_loaded():
    assert LAST_DAY == "2024-12-31"
    assert end_of_data() == pd.Timestamp("2025-01-01").value // 1_000_000


# ----------------------------------------------------------------------- is the verdict right?


def entries_at(market, count, seed, hold, stop=0.005):
    rng = np.random.default_rng(seed)
    time = np.sort(rng.integers(START + 2 * DAY, market.end - hold - DAY, count))
    side = rng.choice([-1, 1], count)
    return pd.DataFrame({"time": time, "side": side, "stop": market.price_at(time) * (1 - side * stop)})


def test_random_entries_are_dead():
    market = made_up(days=400, seed=3)
    split = START + 200 * DAY
    result = check.Test(market, entries_at(market, 12_000, 4, 4 * HOUR), 4 * HOUR, split).judge()
    assert result.verdict == "DEAD", result.reason


def test_luck_is_not_a_candidate():
    market = made_up(days=400, seed=6)
    split = START + 200 * DAY
    verdicts = [
        check.Test(market, entries_at(market, 200, seed, DAY), DAY, split).judge(learn=False).verdict for seed in range(12)
    ]
    assert "CANDIDATE" not in verdicts
    assert "NOT PROVEN" in verdicts  # 200 entries are too few to rule everything out


def test_small_wins_are_not_safe_because_no_loss_has_come_yet():
    """With a target of 0.1 % and a stop far away nearly every trade wins, but one loss costs more than a hundred wins."""
    market = made_up(days=400, seed=6)
    entries = entries_at(market, 400, 1, DAY)[["time", "side"]]
    rows, side = rows_at(market.time, entries.time.to_numpy() + 100), entries.side.to_numpy()
    best = follow_own(market, rows, side, 0, 0, 0, 0, market.time[rows] + DAY)[2]
    always_won = entries[best > 20]
    assert len(always_won) > 350
    result = check.Test(market, always_won, DAY, START + 200 * DAY).judge(learn=False)
    assert result.verdict != "CANDIDATE", result.reason


def test_an_edge_is_found():
    hold, rng = 4 * HOUR, np.random.default_rng(8)
    time = np.sort(rng.integers(START + 2 * DAY, START + 395 * DAY, 800))
    side = rng.choice([-1, 1], len(time))
    market = made_up(days=400, seed=7, push=(time, side, hold, 0.006))
    entries = pd.DataFrame({"time": time, "side": side, "stop": market.price_at(time) * (1 - side * 0.03)})
    result = check.Test(market, entries, hold, START + 200 * DAY).judge()
    assert result.verdict == "CANDIDATE", result.reason
    assert 25 < result.exits.all_net[0] < 75  # 60 were planted, 11 are fees, and some pushes work against each other


def test_the_filter_finds_the_good_part():
    hold, rng = 4 * HOUR, np.random.default_rng(9)
    time = np.sort(rng.integers(START + 2 * DAY, START + 900 * DAY, 9_000))
    side, good = rng.choice([-1, 1], len(time)), rng.random(len(time)) < 0.08
    market = made_up(days=905, rows_a_day=2_000, seed=10, push=(time[good], side[good], hold, 0.01))
    entries = pd.DataFrame({"time": time, "side": side, "special": good})
    result = check.Test(market, entries, hold, START + 450 * DAY).judge()
    assert result.exits.all_net[0] < 0 < result.picked[0]
    assert result.verdict == "CANDIDATE", result.reason


def test_an_idea_that_looks_into_the_future_is_refused(market):
    def honest(market):
        candle = market.candles("1h")
        return pd.DataFrame({"time": candle.time, "side": np.where(candle.close > candle.open, 1, -1)})

    def knows_the_close_too_early(market):
        candle = market.candles("1h")
        return pd.DataFrame({"time": candle.start, "side": np.where(candle.close > candle.open, 1, -1)})

    def knows_the_highest_price(market):
        candle = market.candles("1h")
        return pd.DataFrame({"time": candle.time, "side": np.where(candle.close < candle.high.max() * 0.9, 1, -1)})

    for find, refused in ((honest, False), (knows_the_close_too_early, True), (knows_the_highest_price, True)):
        idea = check.Idea("test", "H0", "?", "", HOUR, START, None, find)
        assert (check.looks_ahead(idea, market, {"": find(market)}) is not None) == refused, find.__name__


def test_entries_that_count_twice_are_reported(market):
    entries = entries_at(market, 50, 2, DAY)
    for copies in (0, 3):
        test = check.Test(market, pd.concat([entries, entries[:copies]]), DAY, START + 60 * DAY)
        assert [note[:18] for note in test.notes] == ["Careful: 3 entries"] * (copies > 0)


def test_a_finished_backtest_keeps_its_own_stop_and_targets(market, tmp_path, monkeypatch):
    folder, time = tmp_path / "experiments" / "exports" / "run900", market.time[[10_000, 20_000]]
    folder.mkdir(parents=True)
    (folder / "manifest.json").write_text(json.dumps({"strategy": "test", "bars": "22x13"}))
    entries = pd.DataFrame({"trade_id": [1, 2], "entry_ts_ms": time, "direction": ["long", "short"], "sl_distance_pct": 0.01})
    entries.assign(acr_5m=50.0, tp1_distance_acr=1.0, tp2_distance_acr=1.5).to_csv(folder / "trade_entries.csv", index=False)
    pd.DataFrame({"trade_id": [1, 2], "exit_ts_ms": time + HOUR, "pnl_pct": 0.0}).to_csv(folder / "trade_exits.csv", index=False)
    monkeypatch.setattr(check, "ROOT", tmp_path)
    found, price = check.read_run("run900").find(market), market.price_at(time)
    for name, expected in {"stop": price * [0.99, 1.01], "half": price + [50, -50], "target": price + [75, -75]}.items():
        np.testing.assert_allclose(found[name], expected)


def test_every_idea_says_what_it_expects():
    for path in check.IDEAS.glob("*.py"):
        idea = check.read_idea(path.stem)
        assert idea.question.endswith("?") and idea.predicted and idea.id.startswith("H"), path.name


def test_results_are_saved_once(market, tmp_path, monkeypatch):
    monkeypatch.setattr(check, "RESULTS", tmp_path / "results.csv")
    idea = check.Idea("test", "H0", "Why, or why not?", "", DAY, START, check.ROOT / "README.md", None)
    result = check.Test(market, entries_at(market, 200, 1, DAY), DAY, START + 60 * DAY).judge(learn=False)
    for variant in ("", "other", ""):
        check.save(idea, variant, result)
    saved = pd.read_csv(tmp_path / "results.csv")
    assert list(saved.idea) == ["test", "test: other"]
    assert saved.question[0] == "Why, or why not?" and saved.entries[0] == result.entries
    assert "Random" in check.page(idea, "", result)


def test_results_of_several_chats_are_all_kept(tmp_path, monkeypatch):
    monkeypatch.setattr(check, "RESULTS", tmp_path / "results.csv")
    result = check.Judgement(entries=5, per_day=1, longs=1, risk=None, period=(0, 0), notes=[])
    ideas = [check.Idea(f"idea {k}", "H0", "?", "", DAY, START, check.ROOT / "README.md", None) for k in range(40)]
    with ThreadPoolExecutor(8) as pool:
        list(pool.map(lambda idea: check.save(idea, "", result), ideas))
    assert len(pd.read_csv(tmp_path / "results.csv")) == len(ideas)


# ----------------------------------------------------------------------- does the chart page show the same?


@pytest.fixture(scope="module")
def idea():
    def find(market):
        table = entries_at(market, 150, 11, DAY, stop=0.01)
        price, kind = market.price_at(table.time), np.arange(len(table)) % 3
        table["half"] = np.where(kind > 0, price * (1 + table.side * 0.008), np.nan)
        table["target"] = np.where(kind > 1, price * (1 + table.side * 0.012), np.nan)
        return table.assign(**{"line last close": price - 5, "own some_fact": table.time % 7})

    return check.Idea("test", "H0", "Is <this> right?", "", DAY, START + 60 * DAY, check.ROOT / "README.md", find, candles="15min")


def test_a_page_shows_the_trades_as_the_check_counts_them(market, idea):
    page, _ = chart.build(idea, market)
    result = check.Test(market, idea.find(market), DAY, idea.split).judge(learn=False)
    net = np.array([trade["net"] for trade in page["trades"]])
    assert page["variants"][0]["count"] == page["variants"][0]["shown"] == len(net) == result.entries
    assert abs(net.mean() - result.exits.all_net[0]) < 0.01 and abs(page["variants"][0]["net"] - net.mean()) < 0.01
    seen = set()
    for trade in page["trades"]:
        row, price = np.searchsorted(market.time, page["zero"] + 100 * trade["t"]), trade["p"]
        row += np.flatnonzero(market.price[row : row + 50] == round(10 * price))[0]
        sizes = [abs(trade[name] / price - 1) * 1e4 if trade[name] else 0 for name in ("stop", "half", "target")]
        gross, at_target, _, end = slow_follow(market, row, trade["s"], *sizes, 0, market.time[row] + DAY)
        paid = funding(market, np.array([row]), np.array([end]), np.array([trade["s"]]))[0]
        assert abs(gross - fees(at_target) - paid - trade["net"]) < 0.1  # the prices on the page are rounded
        assert trade["x"] == (market.time[end] - page["zero"]) // 100 and trade["xp"] == market.price[end] / 10
        assert (trade["h"] is not None) == (at_target >= 0.5 and bool(trade["half"]))
        seen.add(trade["how"])
    assert seen == {chart.STOPPED, chart.HALF, chart.TARGET, chart.TIME}


def test_a_page_shows_the_candles_and_levels_around_each_entry(market, idea):
    page, packed = chart.build(idea, market)
    steps = np.frombuffer(gzip.decompress(base64.b64decode(packed)), np.uint8).reshape(4, -1).T.copy().view("<i4")
    time, start, *prices, net, vwap, _ = np.cumsum(steps.reshape(page["columns"], -1), axis=1)
    candles = market.candles("15min")
    ticks = pd.Series(market.price / 10, pd.to_datetime(market.time, unit="ms"))
    for trade in page["trades"][::10]:
        here, entry = slice(trade["a"], trade["a"] + trade["n"]), page["zero"] + 100 * trade["t"]
        first = np.searchsorted(candles.start, page["zero"] + 100 * start[here][0])
        expected = candles.iloc[first : first + trade["n"]]
        assert start[here][0] * 100 < entry - page["zero"] < time[here][-1] * 100
        np.testing.assert_array_equal(time[here], (expected.time - page["zero"]) // 100)
        for name, values in zip(("open", "high", "low", "close"), prices):
            np.testing.assert_allclose(values[here] / 10, expected[name])
        np.testing.assert_allclose(net[here], (expected.buy - expected.sell) / 1e3, atol=0.51)
        assert (vwap[here] > 0).all()
        now = pd.Timestamp(entry, unit="ms")
        for letter, unit in (("d", "D"), ("w", "W"), ("m", "M")):
            this = now.to_period(unit)
            old = ticks[(this - 1).start_time : (this - 1).end_time]
            known = dict(zip(page["levels"], trade["levels"]))
            assert known[f"{letter}Open"] in (None, ticks[this.start_time :].iloc[0])
            assert known[f"p{letter}High"] in (None, old.max()) and known[f"p{letter}Low"] in (None, old.min())


def test_a_page_takes_exits_in_the_words_of_the_check(market, idea):
    test = check.Test(market, idea.find(market), DAY, idea.split)
    result = test.judge(learn=False).exits.set_index("name").all_net
    paths = Paths(market, test.rows, test.side, test.risk, DAY)
    for rule in paths.exits():
        assert chart.read_exit(str(rule)) == rule
    for rule in (Exit("own", 2, DAY, of_risk=True), Exit(200, None, HOUR), Exit(None, 100, 4 * HOUR)):
        assert abs(chart.build(idea, market, rule=rule)[0]["variants"][0]["net"] - result[str(rule)]) < 0.01


def test_a_page_is_written_whole(market, idea, tmp_path):
    page, candles = chart.build(idea, market, most=40)
    chart.write(page, candles, tmp_path / "page.html")
    text = (tmp_path / "page.html").read_text("utf-8")
    data = re.search(r'<script type="application/json" id="data">(.*?)</script>', text, re.DOTALL)[1]
    assert json.loads(data) == page and candles in text and "@@" not in text
    assert page["variants"][0]["shown"] == len(page["trades"]) == 40 < page["variants"][0]["count"]
    assert [name for name, _ in page["facts"][0]] == ["some fact"]  # neither the rules nor the lines
    assert [name for name, _ in page["trades"][0]["lines"]] == ["last close"]
    single = replace(idea, find=lambda market: idea.find(market)[:1])
    chart.write(*chart.build(single, market), tmp_path / "single.html")  # one trade is enough for a page


# ----------------------------------------------------------------------- does the trade list add up?


def test_a_trade_list_counts_every_trade_as_the_check_does(market, idea):
    result = check.Test(market, idea.find(market), DAY, idea.split).judge(learn=False)
    net = result.exits.set_index("name").all_net
    for rule in (Exit(200, None, HOUR), Exit(None, 100, 4 * HOUR)):
        frame, _, _ = trade_list.table(market, idea, "", rule)
        assert len(frame) == result.entries and abs(frame.net.mean() - net[str(rule)]) < 0.01
        np.testing.assert_allclose(frame.gross - frame.fees - frame.funding, frame.net)
        side = np.where(frame.side == "long", 1, -1)
        np.testing.assert_allclose(side * (frame.exit_price / frame.entry_price - 1) * 1e4, frame.gross, atol=0.01)
        at_target = frame.ended_by == "target"
        np.testing.assert_allclose(frame.exit_price[at_target], frame.target_price[at_target])
        assert set(frame.ended_by) <= ({"stop", "closing time"} if rule.target is None else {"target", "closing time"})
        assert rule.target is None or at_target.any()
    with pytest.raises(SystemExit, match="no variant"):
        trade_list.table(market, idea, "late", None)
    with pytest.raises(SystemExit, match="half"):
        trade_list.table(market, idea, "", None)  # the idea's own exit closes half at a first target
