import csv
import json
import sys
from datetime import UTC, datetime
from pathlib import Path

import pyarrow as pa
import pyarrow.parquet as pq


INSTRUMENT = "BTCUSD-INVERSE.BYBIT"
EVENT_TYPE = "FundingRateEvent"
SCHEMA = pa.schema(
    [
        pa.field("instrument_id", pa.string(), nullable=False),
        pa.field("rate", pa.float64(), nullable=False),
        pa.field("mark_price", pa.float64(), nullable=False),
        pa.field("ts_event", pa.uint64(), nullable=False),
        pa.field("ts_init", pa.uint64(), nullable=False),
        pa.field("data_type", pa.string(), nullable=False),
    ],
    metadata={"type_name": EVENT_TYPE},
)


def catalog_timestamp(milliseconds):
    assert milliseconds % 1000 == 0
    utc = datetime.fromtimestamp(milliseconds // 1000, UTC)
    return utc.strftime("%Y-%m-%dT%H-%M-%S-000000000Z")


def main(source, catalog):
    with source.open(newline="") as file:
        records = [
            (int(row["utc_timestamp_ms"]), float(row["funding_rate"]))
            for row in csv.DictReader(file)
        ]

    first_ms = int(datetime(2019, 10, 1, tzinfo=UTC).timestamp()) * 1000
    stop_ms = int(datetime(2025, 1, 1, tzinfo=UTC).timestamp()) * 1000
    assert [timestamp for timestamp, _ in records] == list(
        range(first_ms, stop_ms, 8 * 60 * 60 * 1000)
    )

    # The loader filters by instrument directory, and the actor subscribes to
    # custom data with the event type and no additional metadata.
    directory = catalog / "data" / "custom" / EVENT_TYPE / INSTRUMENT
    directory.mkdir(parents=True, exist_ok=True)
    data_type = json.dumps({"metadata": None, "type_name": EVENT_TYPE})
    timestamps_ns = [timestamp * 1_000_000 for timestamp, _ in records]
    size = len(records)
    table = pa.table(
        [
            [INSTRUMENT] * size,
            [rate for _, rate in records],
            [0.0] * size,
            timestamps_ns,
            timestamps_ns,
            [data_type] * size,
        ],
        schema=SCHEMA,
    )
    name = f"{catalog_timestamp(records[0][0])}_{catalog_timestamp(records[-1][0])}"
    path = directory / f"{name}.parquet"
    if not path.exists():
        temporary = directory / f"{name}.tmp"
        pq.write_table(table, temporary, compression="snappy")
        temporary.rename(path)
    assert pq.ParquetFile(path).read().equals(table, check_metadata=True), path
    print(f"Verified {size} funding rates in {path.name}")


if __name__ == "__main__":
    main(Path(sys.argv[1]), Path(sys.argv[2]))
