import csv
import json
import math
import sys
import tomllib
from pathlib import Path


CSV_FIELDS = {
    "total_pnl_usd": "usd_pnl_total",
    "avg_winner_usd": "usd_avg_winner",
    "avg_loser_usd": "usd_avg_loser",
    "max_winner_usd": "usd_max_winner",
    "max_loser_usd": "usd_max_loser",
    "expectancy_usd": "usd_expectancy",
    "max_dd_usd": "usd_max_drawdown",
    "max_dd_pct": "max_drawdown_pct",
    "cagr": "cagr",
    "calmar": "calmar",
    "cumulative_funding_btc": "cumulative_funding_btc",
    "cumulative_funding_usd": "cumulative_funding_usd",
}


def main(record_path, config_path):
    config = tomllib.loads(config_path.read_text())
    strategy = config["strategy"]
    label = strategy.get("label", strategy["strategy_id"])
    dates = config["data"]
    output = Path(config["output"]["csv_path"])
    csv_path = output / f"{label}_{dates['start_date']}_{dates['end_date']}.csv"
    with csv_path.open(newline="") as file:
        row, = csv.DictReader(file)

    record = json.loads(record_path.read_text())
    assert record["state"] == "done"
    for key, column in CSV_FIELDS.items():
        value = float(row[column])
        record["stats"][key] = value if math.isfinite(value) else None
    for key, column in {
        "round_trips": "usd_round_trips",
        "mark_sl_exits": "mark_triggered_exits",
        "liquidations": "liquidations",
    }.items():
        record["stats"][key] = int(row[column])
    record["stats_source"] = str(csv_path)
    temporary = record_path.with_suffix(".json.tmp")
    temporary.write_text(json.dumps(record, indent=2) + "\n")
    temporary.replace(record_path)


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]))
