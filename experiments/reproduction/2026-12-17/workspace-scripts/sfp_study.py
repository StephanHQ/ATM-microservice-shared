import bisect
import itertools
import json
import sys
from pathlib import Path

import numpy as np
import pandas as pd
import polars as pl
import pyarrow as pa
import pyarrow.parquet as pq


MINUTE_MS = 60_000
DAY_MS = 24 * 60 * MINUTE_MS
HORIZONS = (5, 15, 30, 60, 120, 240)
BARRIERS = (0.5, 1.0, 1.5)
GRID = tuple(itertools.product(HORIZONS, BARRIERS, BARRIERS))
MIN_EPISODES = 500
DRAWS = 3999
SEED = 20261216
KEYS = ["episode", "side", "utc_bucket", "vol_bucket", "age_bucket"]


def prior(values):
    return np.concatenate((values[:1], values[:-1]))


def collect_candidates(bars):
    times = bars["ts_ms"].to_numpy()
    close = bars["close"].to_numpy()
    log_close = np.log(close)
    steps = np.diff(times, prepend=times[0])
    returns = np.diff(log_close, prepend=log_close[0])
    returns[steps != MINUTE_MS] = np.nan
    sigma = pd.Series(returns).rolling(1440, min_periods=1000).std().shift(1).to_numpy()

    horizon = HORIZONS[-1]
    eligible = np.zeros(len(times), dtype=bool)
    eligible[:-horizon] = (times[horizon:] - times[:-horizon]) == horizon * MINUTE_MS
    eligible &= (steps == MINUTE_MS) & np.isfinite(sigma) & (sigma > 0)

    top = prior(bars["top"].to_numpy())
    bottom = prior(bars["bot"].to_numpy())
    episode = prior(bars["episode_seq"].to_numpy())
    eligible &= (episode >= 2) & (top > bottom)
    assert eligible.any(), "No bars have both causal boundaries and a complete forward window"
    utc_bucket = (times // (4 * 60 * MINUTE_MS)) % 6
    vol_bucket = np.digitize(sigma, np.quantile(sigma[eligible], [0.25, 0.50, 0.75]))
    _, first_rows, group = np.unique(episode, return_index=True, return_inverse=True)
    rng = np.random.default_rng(SEED)
    offset = (top[first_rows] - bottom[first_rows]) * rng.uniform(0.2, 0.5, len(first_rows))
    offset *= rng.choice([-1, 1], len(first_rows))
    offset = offset[group]

    candidates = []
    for side, name, level, column, stamp in [
        (-1, "top", top, "high", "top_set_ts"),
        (1, "bottom", bottom, "low", "bot_set_ts"),
    ]:
        extreme = bars[column].to_numpy()
        established = prior(bars[stamp].to_numpy())
        pre_close = prior(close)
        age_bucket = np.digitize(times - established, [60 * MINUTE_MS, 4 * 60 * MINUTE_MS, DAY_MS])
        valid = eligible & (established > 0) & (established <= times - MINUTE_MS)
        inside = (side * (pre_close - level)) > 0
        distance = side * (extreme - level)
        epsilon = np.maximum(1.0, pre_close * sigma * np.sqrt(5) * 0.10)
        prev_distance = side * (prior(extreme) - level)
        arrived = (prev_distance > epsilon) | (established == times - MINUTE_MS)
        placebo = level + offset
        reaches_placebo = ((side * (pre_close - placebo)) > 0) & ((side * (extreme - placebo)) < 0)

        for kind, mask in [
            ("real", inside & (distance < 0)),
            ("touch", inside & (distance == 0)),
            ("near", inside & (distance > 0) & (distance <= epsilon) & arrived),
            ("placebo", reaches_placebo),
        ]:
            rows = np.flatnonzero(valid & mask)
            selected_level = placebo[rows] if kind == "placebo" else level[rows]
            candidates.append(pd.DataFrame({
                "row": rows,
                "ts_ms": times[rows],
                "side": side,
                "boundary": name,
                "kind": kind,
                "episode": episode[rows],
                "held_level": selected_level,
                "close": close[rows],
                "vol_1m": sigma[rows],
                "utc_bucket": utc_bucket[rows],
                "vol_bucket": vol_bucket[rows],
                "age_bucket": age_bucket[rows],
                "reclaim": side * (close[rows] - selected_level) > 0,
            }))
    return pd.concat(candidates, ignore_index=True).sort_values("ts_ms", kind="stable").reset_index(drop=True)


def first_passage(favorable, adverse, opening, terminal, stop, target):
    reaches_stop = adverse <= -stop[:, None]
    reaches_target = favorable >= target[:, None]
    hits = reaches_stop | reaches_target
    first = hits.argmax(axis=1)
    rows = np.arange(len(first))
    stop_first = reaches_stop[rows, first] & (opening[rows, first] < target)
    target_first = reaches_target[rows, first] & (opening[rows, first] > -stop)
    pessimistic = np.where(hits.any(axis=1), np.where(stop_first, -stop, target), terminal)
    optimistic = np.where(hits.any(axis=1), np.where(target_first, target, -stop), terminal)
    return pessimistic, optimistic


def measure_paths(bars, events, path):
    prices = bars.select("open", "high", "low", "close").to_numpy()
    size = len(events)
    pess = np.empty((size, len(GRID)), dtype=np.float32)
    opt = np.empty_like(pess)
    forward = np.empty((size, len(HORIZONS)), dtype=np.float32)
    span = HORIZONS[-1]
    future = np.arange(1, span + 1)
    writer = None
    try:
        for first in range(0, size, 2048):
            last = min(first + 2048, size)
            batch = events.iloc[first:last]
            indexes = batch["row"].to_numpy()[:, None] + future
            actual = prices[indexes]
            data = pa.Table.from_pandas(batch, preserve_index=False)
            for i, name in enumerate(("open", "high", "low", "close")):
                values = pa.array(actual[:, :, i].ravel(), type=pa.float32())
                data = data.append_column(f"forward_{name}", pa.FixedSizeListArray.from_arrays(values, span))
            if writer is None:
                writer = pq.ParquetWriter(path, data.schema, compression="zstd")
            writer.write_table(data)

            side = batch["side"].to_numpy()
            sigma = batch["vol_1m"].to_numpy()
            relative = side[:, None, None] * np.log(actual / batch["close"].to_numpy()[:, None, None])
            favorable = np.maximum(relative[:, :, 1], relative[:, :, 2])
            adverse = np.minimum(relative[:, :, 1], relative[:, :, 2])
            for j, k in enumerate(HORIZONS):
                forward[first:last, j] = relative[:, k - 1, 3] * 10_000
            for j, (k, stop, target) in enumerate(GRID):
                scale = sigma * np.sqrt(k)
                low, high = first_passage(
                    favorable[:, :k], adverse[:, :k], relative[:, :k, 0], relative[:, k - 1, 3],
                    scale * stop, scale * target,
                )
                pess[first:last, j] = low / scale
                opt[first:last, j] = high / scale
    finally:
        if writer is not None:
            writer.close()
    return pess, opt, forward


def match_controls(events, kind):
    real = events[events["kind"] == "real"]
    pool = events[events["kind"] == kind]
    choices = {key: sorted(zip(group["ts_ms"], group.index)) for key, group in pool.groupby(KEYS)}
    pairs = []
    for key, group in real.groupby(KEYS):
        available = choices.get(key, [])
        for index, timestamp in zip(group.index, group["ts_ms"]):
            if not available:
                break
            right = bisect.bisect_left(available, (timestamp, -1))
            neighbors = [choice for choice in (right - 1, right) if 0 <= choice < len(available)]
            chosen = min(neighbors, key=lambda choice: (abs(available[choice][0] - timestamp), available[choice][0]))
            pairs.append((index, available.pop(chosen)[1]))
    return np.asarray(pairs, dtype=int).reshape((-1, 2))


def cluster_errors(values, episodes):
    mean = values.mean(axis=0)
    count = len(values)
    naive = values.std(axis=0, ddof=1) / np.sqrt(count) if count >= 2 else np.full(values.shape[1], np.nan)
    groups, codes = np.unique(episodes, return_inverse=True)
    if len(groups) < 2:
        return mean, naive, np.full(values.shape[1], np.nan), len(groups)
    pooled = np.zeros((len(groups), values.shape[1]))
    np.add.at(pooled, codes, values - mean)
    clustered = np.sqrt((pooled**2).sum(axis=0) * len(groups) / (len(groups) - 1)) / count
    return mean, naive, clustered, len(groups)


def stationary_max(values, days, first_day, stop_day, se):
    day_count = stop_day - first_day
    day_index = days - first_day
    sums = np.zeros((day_count, values.shape[1]))
    np.add.at(sums, day_index, values - values.mean(axis=0))
    counts = np.bincount(day_index, minlength=day_count)
    rng = np.random.default_rng(SEED)
    slots = np.arange(day_count)
    maxima = []
    for first in range(0, DRAWS, 64):
        drawn = np.empty((min(64, DRAWS - first), day_count))
        for row in drawn:
            new = rng.random(day_count) < 1 / 7
            new[0] = True
            starts = rng.integers(day_count, size=new.sum())
            last = np.maximum.accumulate(np.where(new, slots, 0))
            sampled = (starts[new.cumsum() - 1] + slots - last) % day_count
            row[:] = np.bincount(sampled, minlength=day_count)
        sample_count = drawn @ counts
        scores = np.divide(drawn @ sums, sample_count[:, None] * se, where=sample_count[:, None] > 0,
                           out=np.full((len(drawn), values.shape[1]), -np.inf))
        maxima.extend(scores.max(axis=1))
    return np.sort(maxima)


def positive_neighbors(effects, index):
    coordinates = tuple(list(axis).index(value) for axis, value in zip((HORIZONS, BARRIERS, BARRIERS), GRID[index]))
    return sum(
        effect > 0 and sum(abs(a - b) for a, b in zip(coordinates, neighbor)) == 1
        for effect, neighbor in zip(effects, itertools.product(range(6), range(3), range(3)))
    )


def main(source, output):
    columns = ["ts_ms", "open", "high", "low", "close", "top", "bot", "episode_seq", "top_set_ts", "bot_set_ts"]
    numeric = {key: pl.Float64 for key in ("open", "high", "low", "close", "top", "bot")}
    bars = pl.read_csv(source, columns=columns, schema_overrides=numeric)
    start = int(pd.Timestamp("2019-10-02", tz="UTC").timestamp()) * 1000
    stop = int(pd.Timestamp("2025-01-01", tz="UTC").timestamp()) * 1000
    times = bars["ts_ms"].to_numpy()
    assert start <= times[0] < times[-1] <= stop
    assert np.all(np.diff(times) > 0) and np.all(times % MINUTE_MS == 0)
    bars = bars.filter(pl.col("ts_ms") < stop)
    events = collect_candidates(bars)
    pessimistic, optimistic, forward = measure_paths(bars, events, output / "sfp-forward-panel.parquet")
    cases = {kind: match_controls(events, kind) for kind in ("near", "touch", "placebo")}
    primary = cases["near"]
    summary = {
        "bars": len(bars),
        "events": {key: int(value) for key, value in events["kind"].value_counts().items()},
        "non_reclaim_sweep_outcomes": int(((events["kind"] == "real") & ~events["reclaim"]).sum()),
        "matched_pairs": {key: len(value) for key, value in cases.items()},
        "matched_episodes": {key: int(events.iloc[value[:, 0]]["episode"].nunique()) for key, value in cases.items()},
    }
    if not len(primary):
        summary.update(gate="insufficient_matched_episodes", cells_passing=0)
        (output / "sfp-study-summary.json").write_text(json.dumps(summary, indent=2) + "\n")
        print(json.dumps(summary, indent=2))
        return

    real, near = primary.T
    episodes = events.iloc[real]["episode"].to_numpy()
    effect, naive, se, cluster_count = cluster_errors(pessimistic[real] - pessimistic[near], episodes)
    upper_effect = (optimistic[real] - pessimistic[near]).mean(axis=0)
    lower_effect = (pessimistic[real] - optimistic[near]).mean(axis=0)
    eligible = (cluster_count >= MIN_EPISODES) & (se > 0) & np.isfinite(se)
    p_values = np.full(len(GRID), np.nan)
    if np.any(eligible):
        null = stationary_max(pessimistic[real][:, eligible] - pessimistic[near][:, eligible],
                              events.iloc[real]["ts_ms"].to_numpy() // DAY_MS, start // DAY_MS, stop // DAY_MS, se[eligible])
        greater = len(null) - np.searchsorted(null, effect[eligible] / se[eligible], side="left")
        p_values[eligible] = (greater + 1) / (len(null) + 1)

    touching, touch_controls = cases["touch"].T
    touch_effect = np.full(len(GRID), np.nan)
    if len(touching):
        touch_effect = (pessimistic[touching] - pessimistic[touch_controls]).mean(axis=0)
    placebo, controls = cases["placebo"].T
    placebo_effect = placebo_se = np.full(len(GRID), np.nan)
    placebo_mean = placebo_mean_se = np.full(len(GRID), np.nan)
    if len(placebo):
        placebo_episodes = events.iloc[placebo]["episode"].to_numpy()
        placebo_effect, _, placebo_se, _ = cluster_errors(
            pessimistic[placebo] - pessimistic[controls], placebo_episodes,
        )
        placebo_mean, _, placebo_mean_se, _ = cluster_errors(pessimistic[controls], placebo_episodes)
    neighbors = [positive_neighbors(effect, index) for index in range(len(GRID))]
    columns = pd.DataFrame(GRID, columns=["horizon_minutes", "stop_sigma", "target_sigma"])
    columns["matched_episodes"] = cluster_count
    columns["effect_sweep_minus_near_miss"] = effect
    columns["intrabar_lower_bound"] = lower_effect
    columns["intrabar_upper_bound"] = upper_effect
    columns["naive_se"] = naive
    columns["episode_clustered_se"] = se
    columns["max_grid_bootstrap_p"] = p_values
    columns["positive_neighbors"] = neighbors
    columns["sweep_minus_touch"] = touch_effect
    columns["sweep_minus_placebo"] = placebo_effect
    columns["placebo_payoff"] = placebo_mean
    columns["placebo_payoff_clustered_se"] = placebo_mean_se
    columns["placebo_contrast_95pct_low"] = placebo_effect - 1.96 * placebo_se
    columns["placebo_contrast_95pct_high"] = placebo_effect + 1.96 * placebo_se
    passing = eligible & (p_values <= 0.01) & (np.array(neighbors) >= 3)
    columns["discovery_pass"] = passing
    columns.to_csv(output / "sfp-discovery-results.csv", index=False)
    summary["mean_signed_forward_returns_bps"] = {
        kind: {k: float(value) for k, value in zip(HORIZONS, forward[events["kind"] == kind].mean(axis=0))}
        for kind in events["kind"].unique()
    }
    no_reclaim = (events["kind"] == "real") & ~events["reclaim"]
    if no_reclaim.any():
        summary["mean_signed_forward_returns_bps"]["sweep_without_reclaim"] = {
            k: float(value) for k, value in zip(HORIZONS, forward[no_reclaim].mean(axis=0))
        }
    if cluster_count < MIN_EPISODES:
        summary["gate"] = "insufficient_matched_episodes"
    elif passing.any():
        summary["gate"] = "passed"
    else:
        summary["gate"] = "failed_max_statistic_or_plateau"
    summary["cells_passing"] = int(passing.sum())
    summary["cells_passing_with_positive_placebo_contrast"] = int((passing & (placebo_effect > 1.96 * placebo_se)).sum())
    (output / "sfp-study-summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]))
