import json
import re
import sys
import tempfile
from collections import Counter
from pathlib import Path

import pyarrow.parquet as pq


def main(run_directory, log_path):
    log = log_path.read_text()
    counters = {}
    for side in ("bull", "bear"):
        for stage in ("detected", "emitted"):
            match = re.search(rf"^Sweeps {stage}\s+{side}:\s*(\d+)", log, re.MULTILINE)
            assert match, (stage, side)
            counters[stage, side] = int(match[1])

    paths = sorted((run_directory / "census").rglob("*.parquet"))
    assert paths
    columns = [
        "side", "arm", "swept_boundary", "sweep_extreme", "bar_high", "bar_low",
        "bar_close", "range_lo", "range_hi", "episode_seq", "range_widen_seq",
        "top_set_ts", "bot_set_ts", "ts_event",
    ]
    sides = Counter()
    arms = Counter()
    episodes = set()
    prior_held_episodes = set()
    widen_sequence = {}
    previous_event = 0
    for path in paths:
        for batch in pq.ParquetFile(path).iter_batches(columns=columns):
            for row in batch.to_pylist():
                timestamp = row["ts_event"]
                episode = row["episode_seq"]
                widen = row["range_widen_seq"]
                side = row["side"]
                assert timestamp >= previous_event
                previous_event = timestamp
                assert row["range_lo"] < row["range_hi"]
                assert 0 < row["bot_set_ts"] <= timestamp // 1_000_000
                assert 0 < row["top_set_ts"] <= timestamp // 1_000_000
                assert widen >= widen_sequence.get(episode, 0)
                widen_sequence[episode] = widen
                boundary = row["swept_boundary"]
                if side == "short":
                    assert row["bar_high"] == row["sweep_extreme"] >= boundary == row["range_hi"]
                    reclaimed = row["bar_close"] < boundary
                    broke = row["bar_close"] > boundary * 1.002
                elif side == "long":
                    assert row["bar_low"] == row["sweep_extreme"] <= boundary == row["range_lo"]
                    reclaimed = row["bar_close"] > boundary
                    broke = row["bar_close"] < boundary * 0.998
                else:
                    raise ValueError(f"Unexpected sweep side {side}")
                arm = "reclaimed" if reclaimed else "broke" if broke else "limbo"
                assert row["arm"] == arm, (timestamp, row["arm"], arm)
                arms[arm] += 1
                sides[side] += 1
                episodes.add(episode)
                if max(row["bot_set_ts"], row["top_set_ts"]) <= timestamp // 1_000_000 - 60_000:
                    prior_held_episodes.add(episode)

    for engine_side, parquet_side in [("bull", "long"), ("bear", "short")]:
        assert counters["detected", engine_side] == counters["emitted", engine_side] == sides[parquet_side]

    result = {
        "sweeps": sum(sides.values()),
        "sides": dict(sides),
        "arms": dict(arms),
        "episodes_with_sweeps": len(episodes),
        "episodes_with_sweeps_of_levels_held_at_bar_open": len(prior_held_episodes),
        "has_150_prior_held_sweep_episodes": len(prior_held_episodes) >= 150,
        "can_reach_500_sweep_episodes_per_cell": len(prior_held_episodes) >= 500,
    }
    with tempfile.NamedTemporaryFile(mode="w", dir=run_directory, delete=False) as output:
        json.dump(result, output, indent=2)
        output.write("\n")
    Path(output.name).replace(run_directory / "census-gate.json")
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]))
