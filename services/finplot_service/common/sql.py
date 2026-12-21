"""sql.py — GreptimeDB removed. All queries return empty DataFrames."""
from __future__ import annotations

import logging
from typing import Optional, Dict, Any

import pandas as pd

_log = logging.getLogger(__name__)
_warned = False


def query_df(sql: str, params: Optional[Dict[str, Any]] = None) -> pd.DataFrame:
    global _warned
    if not _warned:
        _log.warning("[sql] no SQL backend — GreptimeDB removed; returning empty DataFrame")
        _warned = True
    return pd.DataFrame()


run_query = query_df


def fq(table: str) -> str:
    parts = table.split(".")
    if len(parts) == 1:
        return f"`{parts[0]}`"
    return ".".join(f"`{p}`" for p in parts[:2])


def engine():
    raise RuntimeError("No SQL backend — GreptimeDB removed")
