"""catalog.py — read indicators from the Nautilus parquet catalog.

The catalog at $NAUTILUS_CATALOG_PATH (default /data/catalog) is mounted
read-only into finplot_service. Custom data types live under
  <catalog>/data/custom/<TypeName>/<start>_<end>.parquet

File names encode the [start, end] event-time range with hyphens
replacing the ":" in ISO-8601 timestamps and trailing 9-digit nanoseconds.

This module loads relevant partitions with pyarrow, filters rows by
instrument_id and event-time window, and returns pandas DataFrames whose
shape matches what the old MySQL loaders in common/data.py returned.
"""
from __future__ import annotations

import os
import re
from datetime import datetime, timezone
from functools import lru_cache
from pathlib import Path
from typing import List, Optional, Tuple

import pandas as pd
import pyarrow.parquet as pq

from .redis_streams import instrument_id

_CATALOG_ROOT = os.getenv("NAUTILUS_CATALOG_PATH", "/data/catalog")
_CUSTOM_SUBDIR = "data/custom"

_FNAME_RE = re.compile(
    r"^(\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}-\d{9}Z)"
    r"_(\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}-\d{9}Z)\.parquet$"
)


def catalog_root() -> Path:
    return Path(_CATALOG_ROOT)


def _custom_dir(type_name: str) -> Path:
    return catalog_root() / _CUSTOM_SUBDIR / type_name


def _fname_to_ns(stamp: str) -> int:
    # "2020-01-01T00-00-30-000000000Z" → ns since epoch
    s = stamp.rstrip("Z")
    date_part, _, time_part = s.partition("T")
    hh, mm, ss, ns_str = time_part.split("-")
    y, mo, d = date_part.split("-")
    dt = datetime(int(y), int(mo), int(d), int(hh), int(mm), int(ss), tzinfo=timezone.utc)
    return int(dt.timestamp()) * 1_000_000_000 + int(ns_str)


def _dt_to_ns(dt: Optional[datetime | pd.Timestamp]) -> Optional[int]:
    if dt is None:
        return None
    ts = pd.Timestamp(dt)
    if ts.tz is None:
        ts = ts.tz_localize("UTC")
    return int(ts.value)


@lru_cache(maxsize=64)
def _list_partitions(type_name: str) -> Tuple[Tuple[int, int, str], ...]:
    """Return ((start_ns, end_ns, abspath), ...) sorted by start_ns."""
    d = _custom_dir(type_name)
    if not d.is_dir():
        return ()
    parts: List[Tuple[int, int, str]] = []
    for entry in d.iterdir():
        if not entry.is_file() or entry.suffix != ".parquet":
            continue
        m = _FNAME_RE.match(entry.name)
        if not m:
            continue
        try:
            start_ns = _fname_to_ns(m.group(1))
            end_ns = _fname_to_ns(m.group(2))
        except (ValueError, KeyError):
            continue
        parts.append((start_ns, end_ns, str(entry)))
    parts.sort(key=lambda x: x[0])
    return tuple(parts)


def _pick_partitions(
    type_name: str, t_from_ns: Optional[int], t_to_ns: Optional[int]
) -> List[str]:
    out: List[str] = []
    for s_ns, e_ns, path in _list_partitions(type_name):
        if t_from_ns is not None and e_ns < t_from_ns:
            continue
        if t_to_ns is not None and s_ns > t_to_ns:
            continue
        out.append(path)
    return out


def read_custom_data(
    type_name: str,
    symbol: str,
    t_from_dt: Optional[datetime | pd.Timestamp],
    t_to_dt: Optional[datetime | pd.Timestamp],
    columns: Optional[List[str]] = None,
) -> pd.DataFrame:
    """Load rows for an instrument and event-time window from a custom-data type.

    Returns a DataFrame with a ``ts`` column (UTC tz-aware) derived from
    ``ts_event`` (nanoseconds). ``ts_event`` and ``data_type`` are dropped.
    Empty DataFrame if no partitions match or no rows survive filtering.
    """
    iid = instrument_id(symbol)
    t_from_ns = _dt_to_ns(t_from_dt)
    t_to_ns = _dt_to_ns(t_to_dt)

    paths = _pick_partitions(type_name, t_from_ns, t_to_ns)
    if not paths:
        return pd.DataFrame()

    # Always include the keys we need for filtering/conversion.
    project = None
    if columns is not None:
        project = list({*columns, "instrument_id", "ts_event"})

    frames: List[pd.DataFrame] = []
    for p in paths:
        try:
            table = pq.read_table(
                p,
                columns=project,
                filters=[("instrument_id", "=", iid)],
            )
        except Exception as e:
            print(f"[catalog] read failed for {p}: {e}")
            continue
        if table.num_rows == 0:
            continue
        df = table.to_pandas()
        if t_from_ns is not None:
            df = df[df["ts_event"] >= t_from_ns]
        if t_to_ns is not None:
            df = df[df["ts_event"] < t_to_ns]
        if not df.empty:
            frames.append(df)

    if not frames:
        return pd.DataFrame()

    out = pd.concat(frames, ignore_index=True)
    out["ts"] = pd.to_datetime(out["ts_event"], unit="ns", utc=True)
    out = out.drop(columns=[c for c in ("ts_event", "ts_init", "data_type") if c in out.columns])
    out = out.sort_values("ts").reset_index(drop=True)
    return out


def clear_partition_cache() -> None:
    _list_partitions.cache_clear()
