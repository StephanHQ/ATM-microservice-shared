"""Follows trades through every price change.

Prices are whole tenths of a dollar. Results are in hundredths of a percent of the entry price, which
is $1 per $10,000. A trade starts at the price of its row. A stop fills at the next traded price, often
a little worse than planned. A target is a limit order: it fills at its own price, but only once price
trades beyond it.
"""

from dataclasses import dataclass

import numpy as np
from numba import njit, prange

from market import DAY, HOUR, LARGE, MINUTE, SMALL

MARKET_FEE, LIMIT_FEE = 5.5, 2.0  # Bybit's base fees, in $ per $10,000


@njit(parallel=True, cache=True)
def follow(time, price, high, low, high_large, low_large, rows, side, stop, half, target, trail, until):
    """One set of rules: a stop, half off at a first target, the rest at a second one, a trailing stop.

    All four are distances from the entry price, 0 switches one off. After the first target the stop
    moves to the entry. At `until` the trade is closed. Returns for each trade the result, the share
    that was closed at a target, the best price it saw, and the row in which it ended.
    """
    result = np.full((4, len(rows)), np.nan)
    for j in prange(len(rows)):
        i, s = rows[j], side[j]
        if i >= len(price) - 1:
            continue
        entry = price[i]
        end = np.searchsorted(time, until[j])  # the first row that is too late
        floor = -stop[j] if stop[j] > 0 else -np.inf  # the stop, as a gain
        left, gained, at_target, best, ended = 1.0, 0.0, 0.0, 0.0, -1
        i += 1
        while i < end:
            jump = 0
            for width in (LARGE, SMALL):
                if i % width or i + width > end:
                    continue
                if width == LARGE:
                    top, bottom = high_large[i // width], low_large[i // width]
                else:
                    top, bottom = high[i // width], low[i // width]
                up, down = (top - entry, bottom - entry) if s > 0 else (entry - bottom, entry - top)
                peak = max(best, up)
                if (
                    down <= floor
                    or (half[j] > 0 and left == 1.0 and up > half[j])
                    or (target[j] > 0 and up > target[j])
                    or (trail[j] > 0 and down <= peak - trail[j])
                ):
                    continue
                best = peak
                if trail[j] > 0:
                    floor = max(floor, best - trail[j])
                jump = width
                break
            if jump:
                i += jump
                continue
            gain = s * (price[i] - entry)
            if gain <= floor:
                gained += left * gain
                left, ended = 0.0, i
                break
            if half[j] > 0 and left == 1.0 and gain > half[j]:
                gained, at_target, left = 0.5 * half[j], 0.5, 0.5
                floor = max(floor, 0.0)
            if target[j] > 0 and gain > target[j]:
                gained += left * target[j]
                at_target += left
                left, ended, best = 0.0, i, max(best, gain)
                break
            best = max(best, gain)
            if trail[j] > 0:
                floor = max(floor, best - trail[j])
            i += 1
        if left > 0:
            ended = max(end - 1, rows[j])
            gained += left * s * (price[ended] - entry)
        result[0, j], result[1, j] = gained / entry * 1e4, at_target
        result[2, j], result[3, j] = best / entry * 1e4, ended
    return result


@njit(cache=True)
def next_row(price, extreme, extreme_large, i, end, level, above):
    """First row from i on where price is at `level` or beyond it, or -1."""
    sign = 1 if above else -1
    while i < end:
        if i % LARGE == 0 and i + LARGE <= end and sign * (extreme_large[i // LARGE] - level) < 0:
            i += LARGE
        elif i % SMALL == 0 and i + SMALL <= end and sign * (extreme[i // SMALL] - level) < 0:
            i += SMALL
        elif sign * (price[i] - level) >= 0:
            return i
        else:
            i += 1
    return -1


@njit(parallel=True, cache=True)
def first_touch(time, price, high, low, high_large, low_large, rows, side, targets, stops, until):
    """First row in which each target would fill and in which each stop is hit, -1 if it does not happen.

    Targets and stops are distances from the entry price, one row per trade, sorted from near to far.
    """
    hit = np.full(targets.shape, -1, np.int64), np.full(stops.shape, -1, np.int64)
    for j in prange(len(rows)):
        entry, end = price[rows[j]], np.searchsorted(time, until[j])
        for kind in range(2):
            above = (side[j] > 0) == (kind == 0)
            distances = targets if kind == 0 else stops
            extreme, extreme_large = (high, high_large) if above else (low, low_large)
            i = rows[j] + 1
            for k in range(distances.shape[1]):
                # A limit order needs a price beyond it, a stop is hit by the price itself.
                if above:
                    level = entry + distances[j, k]
                    whole = int(np.floor(level)) + 1 if kind == 0 else int(np.ceil(level))
                else:
                    level = entry - distances[j, k]
                    whole = int(np.ceil(level)) - 1 if kind == 0 else int(np.floor(level))
                i = next_row(price, extreme, extreme_large, i, end, whole, above)
                if i < 0:
                    break
                hit[kind][j, k] = i
    return hit


def name_of(distance):
    return f"{distance / 100:g} %"


def duration(ms):
    for unit, length in (("day", DAY), ("hour", HOUR), ("minute", MINUTE)):
        if ms % length == 0:
            return f"{ms // length} {unit}{'s' * (ms > length)}"


@dataclass(frozen=True)
class Exit:
    """One way to close a trade. Distances in hundredths of a percent, None = not used."""

    stop: float | str | None  # "own" is the stop of the idea
    target: float | None
    close_after: int
    of_risk: bool = False  # the target is a multiple of the distance to the idea's own stop

    def __str__(self):
        stop = {"own": "own stop", None: "no stop"}.get(self.stop) or f"stop {name_of(self.stop)}"
        target = "no target" if self.target is None else f"target {name_of(self.target)}"
        if self.of_risk:
            target = f"target {self.target:g} x risk"
        return f"{stop}, {target}, closed after {duration(self.close_after)}"


class Paths:
    """Knows for every entry when price first touched each stop and target. Hundreds of exits then cost little."""

    STOPS = [10, 20, 50, 100, 200, 500, 1000]
    TARGETS = [10, 20, 50, 100, 200, 500, 1000]
    MULTIPLES = [1, 2, 5, 10, 20]
    CLOSE_AFTER = [5 * MINUTE, 15 * MINUTE, HOUR, 4 * HOUR, DAY, 3 * DAY, 7 * DAY, 28 * DAY]

    def __init__(self, market, rows, side, risk, hold):
        """`risk`: distance to the idea's own stop in hundredths of a percent, or None."""
        self.market, self.rows, self.side = market, rows, side
        self.price = market.price[rows].astype(float)
        self.start = market.time[rows]
        self.hold = hold
        self.unit = self.price / 1e4
        self.risk = risk
        distances = [np.outer(self.unit, self.TARGETS), np.outer(self.unit, self.STOPS)]
        until = self.start + hold
        hits = first_touch(*market.tape, rows, side, *distances, until)
        self.target_rows = {(size, False): hits[0][:, k] for k, size in enumerate(self.TARGETS)}
        self.stop_rows = {size: hits[1][:, k] for k, size in enumerate(self.STOPS)}
        if risk is not None:
            own = (self.unit * risk)[:, None]
            hits = first_touch(*market.tape, rows, side, own * np.array(self.MULTIPLES, float), own, until)
            self.target_rows |= {(size, True): hits[0][:, k] for k, size in enumerate(self.MULTIPLES)}
            self.stop_rows["own"] = hits[1][:, 0]
        self.last_rows = {
            length: np.maximum(np.searchsorted(market.time, self.start + length) - 1, rows)
            for length in self.closing_times()
        }

    def closing_times(self):
        """The three longest that fit into the holding time of the idea."""
        return [length for length in self.CLOSE_AFTER if length <= self.hold][-3:]

    def exits(self):
        for close_after in self.closing_times():
            for stop in [None, *self.STOPS]:
                for target in [None, *self.TARGETS]:
                    yield Exit(stop, target, close_after)
            if self.risk is not None:
                for target in [None, *self.TARGETS]:
                    yield Exit("own", target, close_after)
                for multiple in self.MULTIPLES:
                    yield Exit("own", multiple, close_after, of_risk=True)

    def result(self, rule):
        """Result before costs, share closed at a target (0 or 1) and the row in which the trade ended."""
        never = np.iinfo(np.int64).max
        last = self.last_rows[rule.close_after]
        stopped = np.full(len(last), never)
        if rule.stop is not None:
            hit = self.stop_rows[rule.stop]
            stopped = np.where(hit >= 0, hit, never)
        reached, distance = np.full(len(last), never), 0.0
        if rule.target is not None:
            hit = self.target_rows[rule.target, rule.of_risk]
            reached = np.where(hit >= 0, hit, never)
            distance = rule.target * self.risk if rule.of_risk else rule.target
        ended = np.minimum(np.minimum(stopped, reached), last)
        at_target = ended == reached
        moved = self.side * (self.market.price[ended] - self.price) / self.price * 1e4
        return np.where(at_target, distance, moved), at_target.astype(float), ended


def fees(at_target):
    """A market order in, and out with a limit order at a target or else with a market order."""
    return MARKET_FEE + at_target * LIMIT_FEE + (1 - at_target) * MARKET_FEE


def funding(market, start_rows, end_rows, side):
    """Funding paid while the trade was open. Longs pay a positive rate, shorts receive it."""
    payment_rows, paid = market.payments
    first, last = (np.searchsorted(payment_rows, rows, side="right") for rows in (start_rows, end_rows))
    return side * (paid[last] - paid[first]) * 1e4


def follow_own(market, rows, side, stop, half, target, trail, until):
    """`follow` for distances in hundredths of a percent of the entry price (0 = not used)."""
    unit = market.price[rows] / 1e4
    distances = (np.nan_to_num(np.broadcast_to(size, len(rows)) * unit).astype(float) for size in (stop, half, target, trail))
    gross, at_target, best, ended = follow(*market.tape, rows, side, *distances, until)
    return gross, at_target, best, np.where(np.isnan(ended), 0, ended).astype(np.int64)
