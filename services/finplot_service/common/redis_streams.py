"""
common/redis_streams.py — Read nautilus_service Redis streams.

Stream key formats (from nautilus_service/src/redis_publisher.rs):
  bar:{iid}:{step}-{AGG}               → {ts_ms, open, high, low, close, volume}
  indicator:{iid}:{step}-{AGG}:{label} → {ts_ms, value}
  pivot:{iid}:{step}-{AGG}:{label}     → {ts_ms, price, is_high, pivot_kind, cum_volume, label}
  signal:{iid}:{step}-{AGG}:{label}    → {ts_ms, side, entry, stop_loss, take_profit, ...}
  cvd_obv:{iid}:{interval_ms}ms        → {ts_ns, cvd, obv, delta, buy_vol, sell_vol}
  mprofile:{iid}:{interval_ms}ms:{t}   → {ts_ns, poc, vah, val, eq, prices, vols}
  trendreversal:{iid}:{tt:.0f}x{tr:.0f}→ {ts_open_ns, open, high, low, close, volume, ...}
  portfolio:stats:{iid}                → {ts_ms, n_trades, win_rate, total_pnl, profit_factor,
                                          max_dd, avg_win, avg_loss, net_qty, avg_entry, pos_side}

Env vars:
  REDIS_HOST                — default "redis"
  REDIS_PORT                — default 6379
  NAUTILUS_INSTRUMENT_ID    — override full iid (e.g. BTCUSD-INVERSE.BYBIT)
  NAUTILUS_PRODUCT_TYPE     — "INVERSE", "LINEAR", or "SPOT" (default INVERSE)
  NAUTILUS_EXCHANGE         — default "BYBIT"
"""
from __future__ import annotations

import os
import threading
from typing import Any, Callable, Dict, List, Optional, Tuple

import pandas as pd

try:
    import redis as _redis_mod
    _HAS_REDIS = True
except ImportError:
    _HAS_REDIS = False
    _redis_mod = None  # type: ignore[assignment]

_HOST = os.getenv("REDIS_HOST", "redis")
_PORT = int(os.getenv("REDIS_PORT", "6379"))

_OHLCV_MAXLEN  = 250_000   # generous cap: full 6.5y backtest emits ~100 k TR bars
_IND_MAXLEN    = 250_000
_PIVOT_MAXLEN  = 50_000
_SIGNAL_MAXLEN = 200_000


# ── Helpers ───────────────────────────────────────────────────────────────────

def available() -> bool:
    """Return True if redis-py is installed."""
    return _HAS_REDIS


def _client() -> "redis.Redis":
    if not _HAS_REDIS:
        raise RuntimeError("redis-py not installed — add redis>=5.0 to requirements.txt")
    return _redis_mod.Redis(host=_HOST, port=_PORT, decode_responses=True, socket_timeout=2.0)  # type: ignore[union-attr]


def instrument_id(symbol: str) -> str:
    """Map a finplot symbol (e.g. 'BTCUSD') to a nautilus instrument_id."""
    explicit = os.getenv("NAUTILUS_INSTRUMENT_ID")
    if explicit:
        return explicit
    product  = os.getenv("NAUTILUS_PRODUCT_TYPE", "INVERSE").upper()
    exchange = os.getenv("NAUTILUS_EXCHANGE", "BYBIT").upper()
    return f"{symbol}-{product}.{exchange}"


def _xrange(client, key: str, count: int, min_ts_ms: Optional[int] = None) -> list:
    start = f"{min_ts_ms}-0" if min_ts_ms is not None else "-"
    try:
        return client.xrange(key, min=start, max="+", count=count)
    except Exception as e:
        print(f"[redis_streams] XRANGE {key}: {e}")
        return []


def _xrange_after(client, key: str, count: int, after_xid: Optional[str]) -> list:
    """XRANGE strictly after the given Redis stream ID (exclusive).
    Redis exclusive-min syntax: `(<xid>`."""
    start = f"({after_xid}" if after_xid else "-"
    try:
        return client.xrange(key, min=start, max="+", count=count)
    except Exception as e:
        print(f"[redis_streams] XRANGE after {key}: {e}")
        return []


# ── Delta-fetch stream cache (keyed by Redis XID) ─────────────────────────
# py-spy profile showed ~60 % of CPU spent reading + parsing full XRANGE
# responses every poll cycle (mostly redis._parsers.resp2._read_response).
# This cache keeps the parsed DataFrame + the last-seen Redis stream-ID
# per logical key; subsequent fetches do XRANGE strictly after that XID,
# so on a static backtest the second poll onward returns 0 rows.
#
# Using the Redis XID (not ts_close_ns) is critical because the publisher
# uses XADD * (auto-ID) — the stream ID is wall-time at publish-time,
# which doesn't match the bar's market-time `ts_close_ns`. An earlier
# attempt that filtered by ts_close_ns produced duplicate bars; using the
# native stream ID side-steps that entirely.
_stream_cache: Dict[str, Tuple[Optional[str], pd.DataFrame]] = {}
_stream_cache_lock = threading.Lock()


def _cached_stream_fetch(
    cache_key: str,
    redis_key: str,
    count: int,
    parse_entries: Callable[[List[Tuple[str, dict]]], pd.DataFrame],
    empty_df_factory: Callable[[], pd.DataFrame],
    dedup_cols: Optional[List[str]] = None,
    sort_by: Optional[List[str]] = None,
) -> pd.DataFrame:
    """Delta-fetch wrapper for an XRANGE stream.

    parse_entries: converts a list of (xid, fields_dict) into a DataFrame.
    empty_df_factory: returns a properly-typed empty DataFrame on cache miss
    with no entries.
    dedup_cols: columns used as the dedup key (default: ["ts"]).
    sort_by: columns to sort by after dedup (default: ["ts"]).

    Post-concat the result is deduped + sorted. This handles backtest re-runs:
    when the strategy publishes the same bars again with NEW XIDs, the delta
    fetch picks them up and would otherwise duplicate the series.

    TR bars use dedup_cols=[] (no dedup) + sort_by=["ts_open"] because the
    flash-crash cascade data produces chains where the FSM legitimately revisits
    the same (ts_open, open) or even (ts_open, open, close) multiple times as
    price ping-pongs between two levels in a same-nanosecond tick batch.  Any
    dedup key short of the full Redis XID would drop legitimate chain members
    and introduce visible price gaps.  With --no-resume the stream is DELeted
    before each run so the raw stream is always a clean single chain.
    """
    _dedup = dedup_cols if dedup_cols is not None else ["ts"]
    _skip_dedup = (dedup_cols is not None and len(dedup_cols) == 0)
    _sort  = sort_by    if sort_by    is not None else ["ts"]

    with _stream_cache_lock:
        cached = _stream_cache.get(cache_key)
    last_xid, cached_df = (cached if cached is not None else (None, None))
    try:
        c = _client()
    except Exception as e:
        print(f"[redis_streams] cache fetch: {e}")
        return cached_df if cached_df is not None else empty_df_factory()
    entries = _xrange_after(c, redis_key, count, last_xid)
    if not entries:
        if cached_df is not None:
            return cached_df
        out = empty_df_factory()
        with _stream_cache_lock:
            _stream_cache[cache_key] = (last_xid, out)
        return out
    delta_df = parse_entries(entries)
    new_last_xid = entries[-1][0]
    if cached_df is None or cached_df.empty:
        out = delta_df
    elif delta_df is None or delta_df.empty:
        out = cached_df
    else:
        out = pd.concat([cached_df, delta_df], ignore_index=True)

    if out is not None and not out.empty:
        if not _skip_dedup and all(c in out.columns for c in _dedup):
            out = out.drop_duplicates(subset=_dedup, keep="last")
        out = out.sort_values(_sort, kind="stable").reset_index(drop=True)
    with _stream_cache_lock:
        _stream_cache[cache_key] = (new_last_xid, out)
    return out


def invalidate_stream_cache() -> None:
    """Drop all cached frames. Call on symbol / interval / dataset change."""
    with _stream_cache_lock:
        _stream_cache.clear()


def _ms_ts(raw: object) -> pd.Timestamp:
    return pd.Timestamp(int(raw), unit="ms", tz="UTC")


def _ns_ts(raw: object) -> pd.Timestamp:
    return pd.Timestamp(int(raw), unit="ns", tz="UTC")


# ── Bar streams ───────────────────────────────────────────────────────────────

_BAR_COLS = ["ts", "open", "high", "low", "close", "volume"]


def _bar_parse(entries: List[Tuple[str, dict]]) -> pd.DataFrame:
    rows = []
    for _, fields in entries:
        try:
            rows.append({
                "ts":     _ms_ts(fields["ts_ms"]),
                "open":   float(fields["open"]),
                "high":   float(fields["high"]),
                "low":    float(fields["low"]),
                "close":  float(fields["close"]),
                "volume": float(fields["volume"]),
            })
        except (KeyError, ValueError):
            pass
    return pd.DataFrame(rows) if rows else pd.DataFrame(columns=_BAR_COLS)


def bar_df(
    symbol: str,
    step: int,
    agg: str,
    count: int = _OHLCV_MAXLEN,
    min_ts_ms: Optional[int] = None,
) -> pd.DataFrame:
    """Read OHLCV bar stream → DataFrame[ts, open, high, low, close, volume].
    Delta-cached on Redis XID; see `tr_bar_df` docstring."""
    key = f"bar:{instrument_id(symbol)}:{step}-{agg.upper()}"
    return _cached_stream_fetch(
        cache_key=f"bar:{key}",
        redis_key=key,
        count=count,
        parse_entries=_bar_parse,
        empty_df_factory=lambda: pd.DataFrame(columns=_BAR_COLS),
    )


_TR_BAR_COLS = [
    "ts_open", "ts", "open", "high", "low", "close", "volume",
    "cum_delta", "obv", "delta", "buy_vol", "sell_vol",
]


def _tr_bar_parse(entries: List[Tuple[str, dict]]) -> pd.DataFrame:
    rows = []
    for _, fields in entries:
        try:
            rows.append({
                "ts_open":   _ns_ts(fields["ts_open_ns"]),
                "ts":        _ns_ts(fields["ts_close_ns"]),
                "open":      float(fields["open"]),
                "high":      float(fields["high"]),
                "low":       float(fields["low"]),
                "close":     float(fields["close"]),
                "volume":    float(fields["volume"]),
                "cum_delta": float(fields.get("cum_delta", 0.0)),
                "obv":       float(fields.get("obv",       0.0)),
                "delta":     float(fields.get("delta",     0.0)),
                "buy_vol":   float(fields.get("buy_vol",   0.0)),
                "sell_vol":  float(fields.get("sell_vol",  0.0)),
            })
        except (KeyError, ValueError):
            pass
    return pd.DataFrame(rows) if rows else pd.DataFrame(columns=_TR_BAR_COLS)


def tr_bar_df(
    symbol: str,
    tick_trend: int,
    tick_reversal: int,
    count: int = _OHLCV_MAXLEN,
    min_ts_ms: Optional[int] = None,
) -> pd.DataFrame:
    """Read Trend-Reversal bar stream → DataFrame[ts, open, high, low, close,
    volume, cum_delta, obv, delta, buy_vol, sell_vol].

    Stream key: `trendreversal:{instrument_id}:{trend}x{reversal}`. Returns all
    orderflow fields too so the indicator panel can render CVD / OBV / delta /
    volume directly from the bar stream. Cached via `_cached_stream_fetch`:
    after the first call returns the full series, subsequent calls only
    fetch entries with stream-IDs strictly newer than the last seen, so
    on a static backtest poll cost drops from 50 000 entries -> 0 entries
    over the wire. `min_ts_ms` is accepted for back-compat but ignored
    (cache works on the native Redis XID, not on field timestamps).
    """
    key = f"trendreversal:{instrument_id(symbol)}:{tick_trend}x{tick_reversal}"
    return _cached_stream_fetch(
        cache_key=f"tr_bar:{key}",
        redis_key=key,
        count=count,
        parse_entries=_tr_bar_parse,
        empty_df_factory=lambda: pd.DataFrame(columns=_TR_BAR_COLS),
        dedup_cols=[],
        sort_by=["ts_open"],
    )


def tr_orderflow_df(
    symbol: str,
    tick_trend: int,
    tick_reversal: int,
    field: str,
    count: int = _OHLCV_MAXLEN,
    min_ts_ms: Optional[int] = None,
) -> pd.DataFrame:
    """Project a single orderflow field from the TR-bar stream → DataFrame[ts, value].

    `field` ∈ {"cvd", "obv", "delta", "volume", "buy_vol", "sell_vol"}.
    `"cvd"` maps to `cum_delta`. Returned schema mirrors what the indicator
    panel expects from analytics/SQL so it slots straight into `update_indicators`.
    """
    col_map = {
        "cvd": "cum_delta", "obv": "obv", "delta": "delta",
        "volume": "volume", "buy_vol": "buy_vol", "sell_vol": "sell_vol",
    }
    col = col_map.get(field, field)
    df = tr_bar_df(symbol, tick_trend, tick_reversal, count=count, min_ts_ms=min_ts_ms)
    if df.empty or col not in df.columns:
        return pd.DataFrame(columns=["ts", "value"])
    return df[["ts", col]].rename(columns={col: "value"})


def list_tr_bar_streams(symbol: str) -> List[str]:
    try:
        c = _client()
        return sorted(c.keys(f"trendreversal:{instrument_id(symbol)}:*"))
    except Exception:
        return []


def parse_tr_interval(interval_str: str) -> Optional[tuple[int, int]]:
    """Parse '44x26' or 'TR 44/26' → (44, 26). Returns None if not TR-shaped."""
    if not interval_str:
        return None
    s = interval_str.strip().upper().replace("TR", "").strip()
    for sep in ("X", "/", " "):
        if sep in s:
            parts = s.split(sep)
            if len(parts) == 2:
                try:
                    return int(parts[0].strip()), int(parts[1].strip())
                except ValueError:
                    return None
    return None


def list_bar_streams(symbol: str) -> List[str]:
    """Return all available bar stream keys for this symbol (sorted)."""
    try:
        c = _client()
        return sorted(c.keys(f"bar:{instrument_id(symbol)}:*"))
    except Exception:
        return []


def parse_bar_stream_key(key: str) -> Optional[tuple[int, str]]:
    """Parse 'bar:{iid}:{step}-{AGG}' → (step, agg) or None."""
    try:
        suffix = key.rsplit(":", 1)[-1]   # e.g. "1-MINUTE"
        step_s, agg = suffix.split("-", 1)
        return int(step_s), agg.upper()
    except Exception:
        return None


def bar_stream_to_interval(key: str) -> Optional[str]:
    """Convert a bar stream key suffix to a human interval string ('1m', '1h', etc.)."""
    parsed = parse_bar_stream_key(key)
    if parsed is None:
        return None
    step, agg = parsed
    _suffix_map = {
        "MILLISECOND": "ms", "SECOND": "s", "MINUTE": "m",
        "HOUR": "h", "DAY": "d", "WEEK": "w", "MONTH": "mo",
    }
    suffix = _suffix_map.get(agg, agg.lower())
    return f"{step}{suffix}"


# ── Indicator streams ──────────────────────────────────────────────────────────

def indicator_df(
    symbol: str,
    step: int,
    agg: str,
    label: str,
    count: int = _IND_MAXLEN,
    min_ts_ms: Optional[int] = None,
) -> pd.DataFrame:
    """Read indicator stream → DataFrame[ts, value]."""
    key = f"indicator:{instrument_id(symbol)}:{step}-{agg.upper()}:{label}"
    c = _client()
    entries = _xrange(c, key, count, min_ts_ms)
    if not entries:
        return pd.DataFrame(columns=["ts", "value"])
    rows = []
    for _, fields in entries:
        try:
            rows.append({"ts": _ms_ts(fields["ts_ms"]), "value": float(fields["value"])})
        except (KeyError, ValueError):
            pass
    return pd.DataFrame(rows)


def list_indicator_streams(symbol: str) -> List[str]:
    try:
        c = _client()
        return sorted(c.keys(f"indicator:{instrument_id(symbol)}:*"))
    except Exception:
        return []


# ── Pivot streams ──────────────────────────────────────────────────────────────

def pivot_df(
    symbol: str,
    step: int,
    agg: str,
    label: str,
    count: int = _PIVOT_MAXLEN,
) -> pd.DataFrame:
    """Read pivot stream → DataFrame[ts, value, is_high, pivot_kind, cum_volume, label]."""
    key = f"pivot:{instrument_id(symbol)}:{step}-{agg.upper()}:{label}"
    c = _client()
    entries = _xrange(c, key, count)
    if not entries:
        return pd.DataFrame()
    rows = []
    for _, fields in entries:
        try:
            rows.append({
                "ts":         _ms_ts(fields["ts_ms"]),
                "value":      float(fields["price"]),
                "is_high":    bool(int(fields.get("is_high", 0))),
                "pivot_kind": fields.get("pivot_kind", ""),
                "cum_volume": float(fields.get("cum_volume", 0.0)),
                "label":      fields.get("label", ""),
                "first_touch_ts": 0,
                "value_tag": "high" if bool(int(fields.get("is_high", 0))) else "low",
            })
        except (KeyError, ValueError):
            pass
    return pd.DataFrame(rows)


def list_pivot_streams(symbol: str) -> List[str]:
    try:
        c = _client()
        return sorted(c.keys(f"pivot:{instrument_id(symbol)}:*"))
    except Exception:
        return []


# ── Zone-machine event streams (cctr_zone_fib + range_trading) ──────────────────
#
# Stream key:   zone:{instrument_id}:{step}-{AGG}:{strategy_label}
#
# The authoritative field list is RedisMsg::ZoneEvent in
# services/nautilus_service/src/redis_publisher.rs — NOT this comment. Fields:
#   ts_ms, zone_id, event, side, zone_price, level_desc, ts_armed,
#   reaction_extreme, fib_lo, fib_hi, fib_level, zp_flags, outcome, arm
#
# Producers write different subsets:
#   cctr_zone_fib  — event ("advanced"|"fib"|"terminated"), ~3 rows per zone joined
#                    by zone_id; outcome "" until terminated, then
#                    "consumed"|"timeout"|"opposite_break"|"retest_limit"; arm "".
#   range_trading  — one row per SWEEP (not per zone). event always "advanced";
#                    outcome "entered"|"no_entry" (did it become a trade);
#                    arm "reclaimed"|"limbo"|"broke" (where the bar closed
#                    relative to the swept level). Since the Phase-2 census hoist
#                    this includes sweeps the strategy could not trade — see
#                    zp_flags "in_position"/"exit_bar".

def zone_events_df(
    symbol: str,
    step_or_suffix,
    agg: str = "",
    label: str = "",
    count: int = _PIVOT_MAXLEN,
) -> pd.DataFrame:
    """Read zone-event stream → long-format DataFrame, one row per state transition.

    Accepts EITHER the legacy `(step, agg, label)` triple — joined as `{step}-{AGG}` —
    or, when `agg` is empty, a single `suffix` string like ``"44x26"`` and `label`
    as the strategy label. TR-bar zones use the suffix-string form because their
    stream keys are `zone:{iid}:{trend}x{rev}:{label}`, not `…:{step}-{AGG}:…`.
    Caller is responsible for grouping by `zone_id` to reconstruct each zone's
    lifetime (advanced → fib → terminated).
    """
    if agg:
        suffix = f"{step_or_suffix}-{agg.upper()}"
    else:
        suffix = str(step_or_suffix)
    key = f"zone:{instrument_id(symbol)}:{suffix}:{label}"
    c = _client()
    entries = _xrange(c, key, count)
    if not entries:
        return pd.DataFrame()
    rows = []
    for _, fields in entries:
        try:
            rows.append({
                "ts":               _ms_ts(fields["ts_ms"]),
                "zone_id":          int(fields.get("zone_id", 0)),
                "event":            fields.get("event", ""),
                "side":             fields.get("side", ""),
                "zone_price":       float(fields.get("zone_price", 0.0)),
                "level_desc":       fields.get("level_desc", ""),
                "ts_armed":         _ms_ts(fields.get("ts_armed", 0)),
                "reaction_extreme": float(fields.get("reaction_extreme", 0.0)),
                "fib_lo":           float(fields.get("fib_lo", 0.0)),
                "fib_hi":           float(fields.get("fib_hi", 0.0)),
                "fib_level":        fields.get("fib_level", ""),
                "zp_flags":         fields.get("zp_flags", ""),
                "outcome":          fields.get("outcome", ""),
                "arm":              fields.get("arm", ""),
                "episode_seq":      int(fields.get("episode_seq", 0)),
                "range_widen_seq":  int(fields.get("range_widen_seq", 0)),
                "top_set_ts":       _ms_ts(fields.get("top_set_ts", 0)),
                "bot_set_ts":       _ms_ts(fields.get("bot_set_ts", 0)),
            })
        except (KeyError, ValueError):
            pass
    return pd.DataFrame(rows)


def list_zone_streams(symbol: str) -> List[str]:
    try:
        c = _client()
        return sorted(c.keys(f"zone:{instrument_id(symbol)}:*"))
    except Exception:
        return []


# ── Signal streams ─────────────────────────────────────────────────────────────

def signal_df(
    symbol: str,
    step: int,
    agg: str,
    label: str,
    count: int = _SIGNAL_MAXLEN,
) -> pd.DataFrame:
    """Read signal stream → DataFrame[ts, side, entry, stop_loss, take_profit, ...]."""
    key = f"signal:{instrument_id(symbol)}:{step}-{agg.upper()}:{label}"
    c = _client()
    entries = _xrange(c, key, count)
    if not entries:
        return pd.DataFrame()
    rows = []
    for _, fields in entries:
        try:
            rows.append({
                "ts":            _ms_ts(fields["ts_ms"]),
                "side":          fields.get("side", ""),
                "price":         float(fields.get("entry", 0.0)),
                "sl":            float(fields.get("stop_loss", 0.0)) or None,
                "tp":            float(fields.get("take_profit", 0.0)) or None,
                "exit_size_pct": float(fields.get("exit_size_pct", 0.0)),
                "signal_label":  fields.get("label", ""),
                "extra":         fields.get("extra", ""),
                "strategy_id":   label,
                "symbol":        symbol,
                "interval_str":  f"{step}{_agg_suffix(agg)}",
                "params":        "{}",
            })
        except (KeyError, ValueError):
            pass
    return pd.DataFrame(rows)


def list_signal_streams(symbol: str) -> List[str]:
    """Return all signal stream keys for this symbol, newest-published first."""
    try:
        c = _client()
        keys = list(c.keys(f"signal:{instrument_id(symbol)}:*"))

        def _last_ts(k):
            entries = c.xrevrange(k, count=1)
            return entries[0][0] if entries else b"0"

        return sorted(keys, key=_last_ts, reverse=True)
    except Exception:
        return []


def signal_df_by_key(key: str, symbol: str, count: int = _SIGNAL_MAXLEN) -> pd.DataFrame:
    """Read signals from any raw Redis key. Delta-cached on Redis XID."""
    parts = key.split(":")
    suffix = parts[2] if len(parts) >= 3 else ""
    label = parts[3] if len(parts) >= 4 else ""

    def _parse(entries):
        rows = []
        for _, fields in entries:
            try:
                rows.append({
                    "ts":            _ms_ts(fields["ts_ms"]),
                    "side":          fields.get("side", ""),
                    "price":         float(fields.get("entry", 0.0)),
                    "sl":            float(fields.get("stop_loss", 0.0)) or None,
                    "tp":            float(fields.get("take_profit", 0.0)) or None,
                    "exit_size_pct": float(fields.get("exit_size_pct", 0.0)),
                    "signal_label":  fields.get("label", ""),
                    "extra":         fields.get("extra", ""),
                    "strategy_id":   label,
                    "symbol":        symbol,
                    "interval_str":  suffix,
                    "params":        "{}",
                })
            except (KeyError, ValueError):
                pass
        return pd.DataFrame(rows)

    return _cached_stream_fetch(
        cache_key=f"signal:{key}:{symbol}",
        redis_key=key,
        count=count,
        parse_entries=_parse,
        empty_df_factory=pd.DataFrame,
    )


def all_signals_df(symbol: str, count: int = _SIGNAL_MAXLEN) -> pd.DataFrame:
    """Read all signal streams for this symbol and merge them."""
    keys = list_signal_streams(symbol)
    if not keys:
        return pd.DataFrame()
    frames = []
    for key in keys:
        try:
            df = signal_df_by_key(key, symbol, count)
            if not df.empty:
                frames.append(df)
        except Exception:
            pass
    if not frames:
        return pd.DataFrame()
    out = pd.concat(frames, ignore_index=True)
    if "ts" in out.columns:
        out = out.sort_values("ts").reset_index(drop=True)
    return out


# ── CVD/OBV streams ───────────────────────────────────────────────────────────

def cvd_obv_df(symbol: str, interval_ms: int, count: int = 10_000) -> pd.DataFrame:
    """Read CVD/OBV stream → DataFrame[ts, cvd, obv, delta, buy_vol, sell_vol]."""
    key = f"cvd_obv:{instrument_id(symbol)}:{interval_ms}ms"
    c = _client()
    entries = _xrange(c, key, count)
    if not entries:
        return pd.DataFrame(columns=["ts", "cvd", "obv", "delta", "buy_vol", "sell_vol"])
    rows = []
    for _, fields in entries:
        try:
            rows.append({
                "ts":       _ns_ts(fields["ts_ns"]),
                "cvd":      float(fields["cvd"]),
                "obv":      float(fields["obv"]),
                "delta":    float(fields["delta"]),
                "buy_vol":  float(fields["buy_vol"]),
                "sell_vol": float(fields["sell_vol"]),
            })
        except (KeyError, ValueError):
            pass
    return pd.DataFrame(rows)


# ── Available intervals from bar streams ──────────────────────────────────────

def available_nautilus_intervals(symbol: str) -> List[str]:
    """Return available intervals for the 'nautilus' candle source.

    Includes both time-based bar streams (`bar:{iid}:{step}-{AGG}`) and
    Trend-Reversal bar streams (`trendreversal:{iid}:{trend}x{rev}`).
    The TR-bar intervals are reported as "{trend}x{rev}" (e.g. "44x26") so
    the chart's `parse_tr_interval` can pick them up.
    """
    intervals = []
    for k in list_bar_streams(symbol):
        iv = bar_stream_to_interval(k)
        if iv:
            intervals.append(iv)
    for k in list_tr_bar_streams(symbol):
        # key format: "trendreversal:{iid}:{trend}x{rev}"
        parts = k.split(":")
        if len(parts) >= 3:
            intervals.append(parts[-1])
    return intervals or ["1m"]


def parse_interval(interval_str: str) -> Optional[tuple[int, str]]:
    """
    Parse a human interval string to (step, agg).
    '1m' → (1, 'MINUTE'), '5m' → (5, 'MINUTE'), '1h' → (1, 'HOUR'), '1d' → (1, 'DAY')
    """
    _agg_map = {
        "ms": "MILLISECOND", "s": "SECOND",
        "m":  "MINUTE",      "h": "HOUR",
        "d":  "DAY",         "w": "WEEK",
        "mo": "MONTH",
    }
    s = interval_str.strip().lower()
    for suffix in ("mo", "ms", "m", "h", "d", "w", "s"):
        if s.endswith(suffix):
            try:
                step = int(s[: -len(suffix)])
                return step, _agg_map[suffix]
            except ValueError:
                pass
    return None


def _agg_suffix(agg: str) -> str:
    _map = {
        "MILLISECOND": "ms", "SECOND": "s", "MINUTE": "m",
        "HOUR": "h", "DAY": "d", "WEEK": "w", "MONTH": "mo",
    }
    return _map.get(agg.upper(), agg.lower())


# ── Portfolio statistics stream ────────────────────────────────────────────────

def portfolio_stats_df(symbol: str, count: int = 500) -> pd.DataFrame:
    """
    Read portfolio stats snapshots from PortfolioStatsActor.
    Returns DataFrame sorted newest-first with columns:
      ts, n_trades, win_rate, total_pnl, profit_factor, max_dd,
      avg_win, avg_loss, net_qty, avg_entry, pos_side
    PnL values are in BTC (inverse perpetual contract accounting).
    """
    try:
        c   = _client()
        key = f"portfolio:stats:{instrument_id(symbol)}"
        # Newest first via XREVRANGE
        entries = c.xrevrange(key, count=count)
        if not entries:
            return pd.DataFrame()
        rows = []
        for _, fields in entries:
            try:
                rows.append({
                    "ts":             _ms_ts(fields["ts_ms"]),
                    "n_trades":       int(fields.get("n_trades", 0)),
                    "win_rate":       float(fields.get("win_rate", 0.0)),
                    "total_pnl":      float(fields.get("total_pnl", 0.0)),
                    "profit_factor":  float(fields.get("profit_factor", 0.0)),
                    "max_dd":         float(fields.get("max_dd", 0.0)),
                    "avg_win":        float(fields.get("avg_win", 0.0)),
                    "avg_loss":       float(fields.get("avg_loss", 0.0)),
                    "net_qty":        float(fields.get("net_qty", 0.0)),
                    "avg_entry":      float(fields.get("avg_entry", 0.0)),
                    "pos_side":       fields.get("pos_side", "flat"),
                    "sortino":        float(fields.get("sortino", 0.0)),
                    "r_squared":      float(fields.get("r_squared", 0.0)),
                })
            except (KeyError, ValueError):
                pass
        return pd.DataFrame(rows)
    except Exception as e:
        print(f"[redis_streams] portfolio_stats_df error: {e}")
        return pd.DataFrame()


def latest_portfolio_stats(symbol: str) -> dict:
    """Return the most recent portfolio stats snapshot as a dict, or {}."""
    df = portfolio_stats_df(symbol, count=1)
    if df.empty:
        return {}
    return df.iloc[0].to_dict()
