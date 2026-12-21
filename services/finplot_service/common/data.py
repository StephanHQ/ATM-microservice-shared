# services/finplot_service/common/data.py
#
# MERGED VERSION:
#   - Full candle/signal/trade infrastructure with live-fetch support
#   - Enhanced completed_trades_df with full column set (MFE/MAE, TP decomp, etc.)
#   - Added backtested_legs_df for chart markers (leg-level)
#   - Added equity_curve_df for mark-to-market equity from backtester
#
# FIX (2025-04-15 #1): trades_df now fetches the `signal` column from
#   backtested_trades. This column holds the original signal type
#   ("long_exit_tp", etc.) needed by per_label_stats for TP1 hit detection.
#
# FIX (2025-04-15 #2): trades_df now fetches `round_trip_id` so that
#   stats.py can group exit legs into round trips instead of counting
#   each leg as a separate trade (was causing 2-3× overcounting).
#
# REFACTOR (2025-04-16): Added backtest_summary_df() and strategy_id
#   filter on equity_curve_df() so finplot can read pre-computed stats
#   from the backtester instead of recomputing them from trade legs.

from __future__ import annotations

from typing import Optional, Dict, Any, Tuple, List
import os
import pandas as pd
from datetime import datetime, timezone, timedelta
from functools import lru_cache

from .sql import query_df, fq
from .polling import SmartPoller, PollPlan
from . import catalog as _catalog

# Chart-style interval ↔ NakedPocEvent.session_kind in the parquet catalog.
# Only includes session kinds the historical_aggregator emits today.
_INTERVAL_TO_SESSION_KIND: Dict[str, str] = {
    "1d": "DAILY",
    "4h": "4H",
    "rth": "RTH",
    "globex": "GLOBEX",
}
_SESSION_KIND_TO_INTERVAL: Dict[str, str] = {v: k for k, v in _INTERVAL_TO_SESSION_KIND.items()}

_CANDLES_TABLE      = os.getenv("CANDLES_TABLE", "charting.candles")
_RAW_CANDLES_TABLE  = os.getenv("RAW_CANDLES_TABLE", "market_data.raw_candles")
_RENKO_CANDLES_TBL  = os.getenv("RENKO_CANDLES_TABLE", "charting.renko_candles")
_TR_CANDLES_TBL     = os.getenv("TR_CANDLES_TABLE", "charting.tr_candles")
_SIGNALS_TABLE      = os.getenv("SIGNALS_TABLE", "strategies.signals")
_TRADES_TABLE       = os.getenv("TRADES_TABLE",  "backtests.backtested_trades")
_COMPLETED_TRADES_TABLE = os.getenv("COMPLETED_TRADES_TABLE", "backtests.completed_trades")
_EQUITY_TABLE       = os.getenv("EQUITY_TABLE", "backtests.equity_curve")
_SUMMARY_TABLE      = os.getenv("SUMMARY_TABLE", "backtests.backtest_summaries")

# ──────────────────────────────────────────────────────────────────────────────
# Metadata Helpers
# ──────────────────────────────────────────────────────────────────────────────
def get_available_intervals(table: str, symbol: str) -> List[str]:
    try:
        sql = f"SELECT DISTINCT interval_str FROM {fq(table)} WHERE symbol = :symbol ORDER BY interval_str"
        df = query_df(sql, {"symbol": symbol})
        if df.empty: return []
        def sort_key(i):
            if i.endswith('m'): return int(i[:-1])
            if i.endswith('h'): return int(i[:-1]) * 60
            if i.endswith('d'): return int(i[:-1]) * 1440
            if i.endswith('w'): return int(i[:-1]) * 10080
            return 999999
        return sorted(df['interval_str'].tolist(), key=sort_key)
    except Exception as e:
        print(f"Failed to fetch intervals from {table}: {e}"); return []

# ──────────────────────────────────────────────────────────────────────────────
# Live fetch manager
# ──────────────────────────────────────────────────────────────────────────────
class _LiveFetchManager:
    def __init__(self):
        self.enabled: bool = False
        self.base_ms: int = 2000
        self.poller = SmartPoller(min_sleep_ms=self.base_ms, max_sleep_ms=10_000, safe_overlap=timedelta(minutes=1))
        self._store: Dict[str, pd.DataFrame] = {}
        self._plans: Dict[str, PollPlan] = {}

    def configure(self, enabled: bool, base_ms: int):
        self.enabled = bool(enabled); self.base_ms = int(base_ms); self.poller.min_sleep_ms = self.base_ms

    def reset_key(self, key: str):
        self._store.pop(key, None); self.poller.reset(key)

    def reset_all(self):
        self._store.clear(); self.poller.reset_all()

    def window(self, key: str, t_from: datetime, t_to: datetime) -> Tuple[datetime, datetime]:
        return self.poller.window(key, t_from, t_to)

    def get(self, key: str) -> Optional[pd.DataFrame]:
        return self._store.get(key)

    def put_and_observe(self, key: str, merged_df: pd.DataFrame, batch_df: Optional[pd.DataFrame]):
        self._store[key] = merged_df; self._plans[key] = self.poller.observe(key, batch_df)

    def next_wait(self) -> Tuple[int, str]:
        return self.poller.next_wait_ms(self.base_ms)

_live_mgr_instance: Optional[_LiveFetchManager] = None

def _live_mgr() -> _LiveFetchManager:
    global _live_mgr_instance
    if _live_mgr_instance is None: _live_mgr_instance = _LiveFetchManager()
    return _live_mgr_instance

def live_set(enabled: bool, base_ms: int = 2000): _live_mgr().configure(enabled, base_ms)
def live_reset_all(): _live_mgr().reset_all()
def live_next_wait_ms() -> Tuple[int, str]: return _live_mgr().next_wait()
def _is_live_mode() -> bool: return _live_mgr().enabled

def _naive_utc(dt) -> datetime:
    ts = pd.Timestamp(dt)
    if ts.tz is None: ts = ts.tz_localize("UTC")
    else: ts = ts.tz_convert("UTC")
    return ts.to_pydatetime().replace(tzinfo=None)

def _append_by_ts(old: Optional[pd.DataFrame], new: Optional[pd.DataFrame], subset=("ts",)) -> pd.DataFrame:
    if old is None or len(getattr(old, "columns", [])) == 0 or old.empty:
        return new if new is not None else pd.DataFrame()
    if new is None or len(getattr(new, "columns", [])) == 0 or new.empty: return old
    out = pd.concat([old, new], ignore_index=True)
    return out.drop_duplicates(subset=list(subset), keep="last").sort_values("ts").reset_index(drop=True)

# ──────────────────────────────────────────────────────────────────────────────
class DataFramePreprocessor:
    @staticmethod
    def normalize_timestamps(df: pd.DataFrame, col: str = "ts") -> pd.DataFrame:
        if df is None or df.empty or col not in df.columns: return df
        s = df[col]
        if pd.api.types.is_datetime64_any_dtype(s):
            if getattr(s.dt, "tz", None) is None: df[col] = s.dt.tz_localize("UTC")
            else: df[col] = s.dt.tz_convert("UTC")
            return df
        s_num = pd.to_numeric(s, errors="coerce")
        vmax = s_num.dropna().max() if not s_num.dropna().empty else None
        if vmax is not None:
            unit = "ns" if vmax >= 1e18 else ("us" if vmax >= 1e15 else ("ms" if vmax >= 1e12 else "s"))
            df[col] = pd.to_datetime(s_num, unit=unit, errors="coerce", utc=True)
        else:
            df[col] = pd.to_datetime(s, errors="coerce", utc=True)
        return df.dropna(subset=[col])

class TimeSeriesLoader:
    @staticmethod
    @lru_cache(maxsize=100)
    def load(table, symbol, interval, t_from, t_to, *, value_col="value", **extra_filters):
        where = ["symbol = :symbol", "ts >= :t_from", "ts < :t_to"]
        params: Dict[str, Any] = {"symbol": symbol, "t_from": t_from, "t_to": t_to}
        if interval: where.append("interval_str = :interval"); params["interval"] = interval
        for k, v in extra_filters.items(): where.append(f"{k} = :{k}"); params[k] = v
        sql = f"SELECT ts, {value_col} AS value FROM {fq(table)} WHERE {' AND '.join(where)} ORDER BY ts ASC"
        return DataFramePreprocessor.normalize_timestamps(query_df(sql, params))

def _live_fetch(*, key, t_from_dt, t_to_dt, fetch_fn, merge_subset=("ts",)) -> pd.DataFrame:
    mgr = _live_mgr(); live_on = mgr.enabled or _is_live_mode()
    tf = _naive_utc(t_from_dt) if t_from_dt is not None else None
    tt = _naive_utc(t_to_dt) if t_to_dt is not None else None
    if (not live_on) or tf is None or tt is None:
        return DataFramePreprocessor.normalize_timestamps(fetch_fn(tf, tt))
    start, end = mgr.window(key, tf, tt)
    batch = DataFramePreprocessor.normalize_timestamps(fetch_fn(start, end))
    merged = _append_by_ts(mgr.get(key), batch, subset=merge_subset)
    mgr.put_and_observe(key, merged, batch)
    return merged

# ──────────────────────────────────────────────────────────────────────────────
# Candles loaders
# ──────────────────────────────────────────────────────────────────────────────
def candles_df(symbol, interval_str, t_from_dt, t_to_dt, endpoint=None):
    key = f"candles|{symbol}|{interval_str}|time"
    def _f(tf, tt):
        return query_df(f"SELECT ts,open,high,low,close,volume FROM {fq(_CANDLES_TABLE)} WHERE symbol=:symbol AND interval_str=:interval AND ts>=:t_from AND ts<:t_to ORDER BY ts",
                        {"symbol": symbol, "interval": interval_str, "t_from": tf, "t_to": tt})
    return _live_fetch(key=key, t_from_dt=t_from_dt, t_to_dt=t_to_dt, fetch_fn=_f)

def raw_candles_df(symbol, interval_str, t_from_dt, t_to_dt, endpoint=None):
    key = f"raw_candles|{symbol}|{interval_str}|time"
    def _f(tf, tt):
        return query_df(f"SELECT ts,open,high,low,close,volume FROM {fq(_RAW_CANDLES_TABLE)} WHERE symbol=:symbol AND interval_str=:interval AND ts>=:t_from AND ts<:t_to ORDER BY ts",
                        {"symbol": symbol, "interval": interval_str, "t_from": tf, "t_to": tt})
    return _live_fetch(key=key, t_from_dt=t_from_dt, t_to_dt=t_to_dt, fetch_fn=_f)

def renko_candles_df(symbol, brick_setting, t_from_dt, t_to_dt, endpoint=None):
    key = f"candles|{symbol}|{brick_setting}|renko"
    def _f(tf, tt):
        return query_df(f"SELECT ts,open,high,low,close,volume FROM {fq(_RENKO_CANDLES_TBL)} WHERE symbol=:symbol AND interval_str=:setting AND ts>=:t_from AND ts<:t_to ORDER BY ts",
                        {"symbol": symbol, "setting": brick_setting, "t_from": tf, "t_to": tt})
    return _live_fetch(key=key, t_from_dt=t_from_dt, t_to_dt=t_to_dt, fetch_fn=_f)

def tr_candles_df(symbol, reversal_setting, t_from_dt, t_to_dt, endpoint=None):
    key = f"candles|{symbol}|{reversal_setting}|tr"
    def _f(tf, tt):
        return query_df(f"SELECT ts,open,high,low,close,volume FROM {fq(_TR_CANDLES_TBL)} WHERE symbol=:symbol AND interval_str=:setting AND ts>=:t_from AND ts<:t_to ORDER BY ts",
                        {"symbol": symbol, "setting": reversal_setting, "t_from": tf, "t_to": tt})
    return _live_fetch(key=key, t_from_dt=t_from_dt, t_to_dt=t_to_dt, fetch_fn=_f)

# ──────────────────────────────────────────────────────────────────────────────
# Signals — fetches signal_label + exit_size_pct
# ──────────────────────────────────────────────────────────────────────────────
def signals_df(symbol, interval_str, t_from_dt, t_to_dt, endpoint=None, strategy_id=None, source=None):
    key = f"signals|{symbol}|{strategy_id or '(all)'}|{source or 'time'}"
    def _fetch(tf, tt):
        where = ["symbol = :symbol", "ts >= :t_from", "ts < :t_to"]
        params: Dict[str, Any] = {"symbol": symbol, "t_from": tf, "t_to": tt}
        if source: where.append("candle_source = :source"); params["source"] = source
        else: where.append("candle_source IN ('candles', 'raw_candles', 'time')")
        if strategy_id and strategy_id != "(none)":
            where.append("strategy_id = :strategy_id"); params["strategy_id"] = strategy_id
        sql = f"""
            SELECT ts, strategy_id, symbol, interval_str, side, price,
                   NULLIF(sl, 0.0) AS sl, NULLIF(tp, 0.0) AS tp, params,
                   COALESCE(signal_label, '') AS signal_label,
                   COALESCE(exit_size_pct, 0.0) AS exit_size_pct
            FROM {fq(_SIGNALS_TABLE)} WHERE {" AND ".join(where)} ORDER BY ts ASC
        """
        try: return query_df(sql, params)
        except Exception:
            return pd.DataFrame(columns=["ts","strategy_id","symbol","interval_str","side",
                                         "price","sl","tp","params","signal_label","exit_size_pct"])
    return _live_fetch(key=key, t_from_dt=t_from_dt, t_to_dt=t_to_dt, fetch_fn=_fetch,
                       merge_subset=("ts", "strategy_id", "symbol"))

# ──────────────────────────────────────────────────────────────────────────────
# Trades (leg-level) — FIX: now fetches `signal` and `round_trip_id`
# ──────────────────────────────────────────────────────────────────────────────
def trades_df(t_from_dt, t_to_dt, endpoint=None, strategy_id=None):
    key = f"trades|{strategy_id or '(all)'}"
    def _f(tf, tt):
        where = ["ts >= :t_from", "ts < :t_to"]; params: Dict[str, Any] = {"t_from": tf, "t_to": tt}
        if strategy_id and strategy_id != "(none)":
            where.append("strategy_id = :strategy_id"); params["strategy_id"] = strategy_id
        sql = f"""
            SELECT strategy_id, trade_id,
                   COALESCE(round_trip_id, trade_id) AS round_trip_id,
                   reason, side, qty, price,
                   pos_side_before, pos_side, pos_qty, entry_price,
                   realized_pnl, unrealized_pnl,
                   COALESCE(signal_label, '') AS signal_label,
                   COALESCE(signal, '') AS signal,
                   ts
            FROM {fq(_TRADES_TABLE)}
            WHERE {' AND '.join(where)}
            ORDER BY ts ASC
        """
        try: return query_df(sql, params)
        except Exception:
            return pd.DataFrame(columns=[
                "strategy_id","trade_id","round_trip_id","reason","side","qty","price",
                "pos_side_before","pos_side","pos_qty","entry_price",
                "realized_pnl","unrealized_pnl","signal_label","signal","ts",
            ])
    return _live_fetch(key=key, t_from_dt=t_from_dt, t_to_dt=t_to_dt, fetch_fn=_f,
                       merge_subset=("ts","strategy_id","reason"))

# ──────────────────────────────────────────────────────────────────────────────
# Completed Trades — round-trip trades with full MFE/MAE + TP decomposition
# ──────────────────────────────────────────────────────────────────────────────
def completed_trades_df(t_from_dt, t_to_dt, endpoint=None, strategy_id=None, run_id=None):
    """Fetch round-trip completed trades with MFE/MAE and TP decomposition.

    run_id should be supplied (from backtest_summary_df) so only the latest
    backtest run's trades are returned. Without it, all historical runs for
    the same strategy_id accumulate in the result.
    """
    key = f"completed_trades|{strategy_id or '(all)'}|{run_id or '*'}"
    def _f(tf, tt):
        where = ["ts >= :t_from", "ts < :t_to"]; params: Dict[str, Any] = {"t_from": tf, "t_to": tt}
        if strategy_id and strategy_id != "(none)":
            where.append("strategy_id = :strategy_id"); params["strategy_id"] = strategy_id
        if run_id:
            where.append("run_id = :run_id"); params["run_id"] = run_id
        sql = f"""
            SELECT strategy_id, trade_id, side, qty,
                   entry_price, exit_price, entry_ts, exit_ts,
                   net_pnl AS realized_pnl, return_pct,
                   COALESCE(mfe_pct, 0.0) AS mfe_pct,
                   COALESCE(mae_pct, 0.0) AS mae_pct,
                   COALESCE(signal_label, '') AS signal_label,
                   COALESCE(profile, '') AS profile,
                   COALESCE(mfe, 0.0) AS mfe_abs,
                   COALESCE(mae, 0.0) AS mae_abs,
                   COALESCE(bars_in_trade, 0) AS bars_held,
                   COALESCE(exit_reason, '') AS exit_reason,
                   COALESCE(n_legs, 1) AS n_legs,
                   COALESCE(tp1_hit, FALSE) AS tp1_hit,
                   COALESCE(tp1_pnl, 0.0) AS tp1_pnl,
                   COALESCE(tp2_pnl, 0.0) AS tp2_pnl,
                   COALESCE(sl_pnl, 0.0) AS sl_pnl,
                   COALESCE(total_fees, 0.0) AS total_fees,
                   ts
            FROM {fq(_COMPLETED_TRADES_TABLE)}
            WHERE {' AND '.join(where)}
            ORDER BY ts ASC
        """
        try:
            df = query_df(sql, params)
        except Exception as e:
            print(f"[data] completed_trades full query failed ({e}), trying minimal")
            try:
                sql_min = f"""
                    SELECT strategy_id, trade_id, side, qty,
                           entry_price, exit_price, entry_ts, exit_ts,
                           net_pnl AS realized_pnl, return_pct,
                           COALESCE(mfe_pct, 0.0) AS mfe_pct,
                           COALESCE(mae_pct, 0.0) AS mae_pct,
                           COALESCE(signal_label, '') AS signal_label,
                           ts
                    FROM {fq(_COMPLETED_TRADES_TABLE)}
                    WHERE {' AND '.join(where)}
                    ORDER BY ts ASC
                """
                df = query_df(sql_min, params)
            except Exception:
                df = pd.DataFrame(columns=[
                    "strategy_id","trade_id","side","qty","entry_price","exit_price",
                    "realized_pnl","return_pct","mfe_pct","mae_pct","signal_label",
                    "entry_ts","exit_ts","ts",
                ])
        return df
    return _live_fetch(key=key, t_from_dt=t_from_dt, t_to_dt=t_to_dt, fetch_fn=_f,
                       merge_subset=("ts","strategy_id","trade_id"))

# ──────────────────────────────────────────────────────────────────────────────
# Backtested Legs — leg-level trades for chart markers
# ──────────────────────────────────────────────────────────────────────────────
def backtested_legs_df(
    t_from_dt=None,
    t_to_dt=None,
    strategy_id: str = "",
    symbol: str = "",
    run_id: str = "",
    limit: int = 100_000,
) -> pd.DataFrame:
    """Fetch leg-level backtested trades for chart markers."""
    wheres = []
    params: Dict[str, Any] = {}

    if strategy_id:
        wheres.append("strategy_id = :strategy_id")
        params["strategy_id"] = strategy_id
    if symbol:
        wheres.append("symbol = :symbol")
        params["symbol"] = symbol
    if run_id:
        wheres.append("run_id = :run_id")
        params["run_id"] = run_id
    if t_from_dt is not None:
        wheres.append("ts >= :t_from")
        params["t_from"] = _naive_utc(t_from_dt) if t_from_dt else None
    if t_to_dt is not None:
        wheres.append("ts < :t_to")
        params["t_to"] = _naive_utc(t_to_dt) if t_to_dt else None

    where_str = " AND ".join(wheres) if wheres else "1=1"

    sql = f"""
        SELECT
            trade_id, round_trip_id, strategy_id,
            signal, signal_label, price, qty,
            realized_pnl, fee, ts
        FROM {fq(_TRADES_TABLE)}
        WHERE {where_str}
        ORDER BY ts ASC
        LIMIT {limit}
    """

    try:
        df = query_df(sql, params)
    except Exception as e:
        print(f"[data] backtested_legs query error: {e}")
        df = pd.DataFrame()

    if not df.empty:
        df = DataFramePreprocessor.normalize_timestamps(df)

    return df

# ──────────────────────────────────────────────────────────────────────────────
# Equity Curve — mark-to-market equity from backtester
#
# REFACTOR: Added strategy_id filter so finplot can read the backtester's
# pre-computed equity curve directly instead of reconstructing from legs.
# ──────────────────────────────────────────────────────────────────────────────
def equity_curve_df(
    t_from_dt=None,
    t_to_dt=None,
    run_id: str = "",
    strategy_id: str = "",
    limit: int = 100_000,
) -> pd.DataFrame:
    """Fetch mark-to-market equity curve from the DB (produced by backtester)."""
    wheres = []
    params: Dict[str, Any] = {}

    if run_id:
        wheres.append("run_id = :run_id")
        params["run_id"] = run_id
    if strategy_id:
        wheres.append("strategy_id = :strategy_id")
        params["strategy_id"] = strategy_id
    if t_from_dt is not None:
        wheres.append("ts >= :t_from")
        params["t_from"] = _naive_utc(t_from_dt) if t_from_dt else None
    if t_to_dt is not None:
        wheres.append("ts < :t_to")
        params["t_to"] = _naive_utc(t_to_dt) if t_to_dt else None

    where_str = " AND ".join(wheres) if wheres else "1=1"

    sql = f"""
        SELECT
            ts, equity, cash, open_pnl,
            positions_open AS n_open_trades, net_exposure,
            drawdown, runup
        FROM {fq(_EQUITY_TABLE)}
        WHERE {where_str}
        ORDER BY ts ASC
        LIMIT {limit}
    """

    try:
        df = query_df(sql, params)
    except Exception as e:
        print(f"[data] equity_curve query error: {e}")
        df = pd.DataFrame()

    if not df.empty:
        df = DataFramePreprocessor.normalize_timestamps(df)
        for col in ["equity", "cash", "open_pnl", "drawdown", "runup"]:
            if col in df.columns:
                df[col] = pd.to_numeric(df[col], errors="coerce").fillna(0.0)

    return df

# ──────────────────────────────────────────────────────────────────────────────
# Backtest Summary — pre-computed KPIs from the backtester
#
# NEW: Reads the backtester's summary row so finplot doesn't need to
# recompute win rate, profit factor, max drawdown, etc. from trade legs.
# ──────────────────────────────────────────────────────────────────────────────
def backtest_summary_df(
    strategy_id: str = "",
    run_id: str = "",
) -> pd.DataFrame:
    """Fetch the latest backtest summary row from the DB.

    The backtester writes one row per run with pre-computed KPIs:
    n_trades, hit_rate, profit_factor, pnl_total, max_dd, avg_win, avg_loss,
    total_fees, n_scalp, n_daytrade, n_htf_runner, avg_mfe_pct, avg_mae_pct, etc.

    Returns at most 1 row (the most recent summary for the given filters).
    """
    wheres = []
    params: Dict[str, Any] = {}

    if strategy_id:
        wheres.append("strategy_id = :strategy_id")
        params["strategy_id"] = strategy_id
    if run_id:
        wheres.append("run_id = :run_id")
        params["run_id"] = run_id

    where_str = " AND ".join(wheres) if wheres else "1=1"

    sql = f"""
        SELECT
            run_id, strategy_id, symbol,
            n_trades, hit_rate, pnl_total, profit_factor,
            max_dd, max_dd_pct,
            avg_win, avg_loss,
            avg_hold_bars, avg_mfe_pct, avg_mae_pct,
            total_fees,
            n_scalp, n_daytrade, n_htf_runner,
            contract_type, conflict_rule,
            start_ts, end_ts, ts
        FROM {fq(_SUMMARY_TABLE)}
        WHERE {where_str}
        ORDER BY ts DESC
        LIMIT 1
    """

    try:
        df = query_df(sql, params)
    except Exception as e:
        print(f"[data] backtest_summary query error: {e}")
        df = pd.DataFrame()

    return df

# ──────────────────────────────────────────────────────────────────────────────
# Volume / CVD / OBV / Delta / Buy-Sell
# ──────────────────────────────────────────────────────────────────────────────
def volume_series_time(symbol, interval, t_from_dt, t_to_dt, source="charting.candles"):
    df = raw_candles_df(symbol, interval, t_from_dt, t_to_dt) if source == "market_data.raw_candles" else candles_df(symbol, interval, t_from_dt, t_to_dt)
    if df is None or df.empty: return pd.DataFrame(columns=["ts","value"])
    return df[["ts","volume"]].rename(columns={"volume":"value"})

def volume_series_renko(symbol, brick_setting, t_from_dt, t_to_dt):
    df = renko_candles_df(symbol, brick_setting, t_from_dt, t_to_dt)
    return pd.DataFrame(columns=["ts","value"]) if df is None or df.empty else df[["ts","volume"]].rename(columns={"volume":"value"})

def volume_series_tr(symbol, reversal_setting, t_from_dt, t_to_dt):
    df = tr_candles_df(symbol, reversal_setting, t_from_dt, t_to_dt)
    return pd.DataFrame(columns=["ts","value"]) if df is None or df.empty else df[["ts","volume"]].rename(columns={"volume":"value"})

def _interval_to_ms(interval: str) -> Optional[int]:
    s = interval.strip().lower()
    if not s:
        return None
    try:
        if s.endswith("ms"):
            return int(s[:-2])
        unit = s[-1]
        n = int(s[:-1])
    except (ValueError, IndexError):
        return None
    factors = {"s": 1_000, "m": 60_000, "h": 3_600_000, "d": 86_400_000}
    return n * factors.get(unit, 0) or None


def _load_cvd_obv_column(symbol, interval, t_from_dt, t_to_dt, column: str):
    interval_ms = _interval_to_ms(interval)
    def _f(tf, tt):
        df = _catalog.read_custom_data(
            "CvdObvSnapshot", symbol, tf, tt,
            columns=["interval_ms", column],
        )
        if df.empty:
            return pd.DataFrame(columns=["ts", "value"])
        if interval_ms is not None:
            df = df[df["interval_ms"] == interval_ms]
        return df[["ts", column]].rename(columns={column: "value"}).reset_index(drop=True)
    key = f"series|{column}|{symbol}|{interval}"
    return _live_fetch(key=key, t_from_dt=t_from_dt, t_to_dt=t_to_dt, fetch_fn=_f)


def load_cvd_series(symbol, interval, t_from_dt, t_to_dt):
    return _load_cvd_obv_column(symbol, interval, t_from_dt, t_to_dt, "cvd")


def load_obv_series(symbol, interval, t_from_dt, t_to_dt):
    return _load_cvd_obv_column(symbol, interval, t_from_dt, t_to_dt, "obv")


def load_delta_series(symbol, interval, t_from_dt, t_to_dt):
    return _load_cvd_obv_column(symbol, interval, t_from_dt, t_to_dt, "delta")


def load_buy_sell_volume(symbol, interval, t_from_dt, t_to_dt):
    interval_ms = _interval_to_ms(interval)
    def _f(tf, tt):
        df = _catalog.read_custom_data(
            "CvdObvSnapshot", symbol, tf, tt,
            columns=["interval_ms", "buy_vol", "sell_vol"],
        )
        if df.empty:
            return pd.DataFrame(columns=["ts", "buy_volume", "sell_volume"])
        if interval_ms is not None:
            df = df[df["interval_ms"] == interval_ms]
        return df.rename(
            columns={"buy_vol": "buy_volume", "sell_vol": "sell_volume"}
        )[["ts", "buy_volume", "sell_volume"]].reset_index(drop=True)
    key = f"series|buy_sell|{symbol}|{interval}"
    return _live_fetch(key=key, t_from_dt=t_from_dt, t_to_dt=t_to_dt, fetch_fn=_f)


def load_zigzag_pivots(symbol, indicator: str, t_from_dt, t_to_dt):
    """Read confirmed pivot events emitted by `PivotActor` (zigzag /
    zigzag_range / ...). Returns columns ``ts, price, is_high, pivot_kind,
    cum_volume, label``.
    """
    def _f(tf, tt):
        df = _catalog.read_custom_data(
            "ZigZagPivotEvent", symbol, tf, tt,
            columns=["indicator", "label", "pivot_kind", "price", "is_high", "cum_volume"],
        )
        if df.empty:
            return pd.DataFrame(columns=["ts", "price", "is_high", "pivot_kind", "cum_volume", "label"])
        df = df[df["indicator"] == indicator]
        return df[["ts", "price", "is_high", "pivot_kind", "cum_volume", "label"]].reset_index(drop=True)
    key = f"pivots|{symbol}|{indicator}"
    return _live_fetch(key=key, t_from_dt=t_from_dt, t_to_dt=t_to_dt, fetch_fn=_f)

# ──────────────────────────────────────────────────────────────────────────────
# Market Profile / Naked POC
# ──────────────────────────────────────────────────────────────────────────────
def load_market_profiles(symbol, interval, t_from_dt, t_to_dt):
    """Read total-volume market-profile snapshots from the Nautilus catalog.

    The catalog stores snapshots at a fixed cadence (currently 30s); the
    ``interval`` arg is accepted for signature compatibility and ignored.
    Returns columns ``ts, poc, vah, val, eq``. Nothing draws them: ``vah``,
    ``val`` and ``eq`` are wrong in the catalog, see `load_daily_profiles`.
    """
    key = f"mp|{symbol}|{interval}"
    def _f(tf, tt):
        df = _catalog.read_custom_data(
            "MarketProfileSnapshot", symbol, tf, tt,
            columns=["profile_type", "poc", "vah", "val", "eq"],
        )
        if df.empty:
            return pd.DataFrame(columns=["ts", "poc", "vah", "val", "eq"])
        df = df[df["profile_type"] == "total"]
        return df[["ts", "poc", "vah", "val", "eq"]].reset_index(drop=True)
    return _live_fetch(key=key, t_from_dt=t_from_dt, t_to_dt=t_to_dt, fetch_fn=_f)

def load_daily_profiles(symbol, interval, t_from_dt, t_to_dt):
    """Read the volume profile of every finished day (DailyVolumeProfile) from
    the Nautilus catalog and explode it into long-form level rows for the
    BatchedLevelRenderer.

    scripts/write_daily_profiles.py wrote them, until the end of 2024. There are
    none for later days. DailyProfileEvent has those too, but its value areas are
    wrong: they hold the middle 40 % of the volume instead of the 70 % around the
    POC. These here are the same as in the trading rules and the quick check.

    Each completed day D (event ts = D+1 00:00 UTC) yields one row per level,
    ``poc``/``vah``/``val``, projected onto the following day via ``x_stop_ts``.
    The per-day context scorecard fields (``context_score``/``context_label``/
    ``context_reasons``/``profile_shape``) are carried on every row so the layout
    overlay can read them for the most-recent day.

    Single prints are not drawn on purpose: a trending day has 1,000 or more of
    them, which buries the chart. They are in DailyProfileEvent.

    Returns columns:
        ts, kind ("poc"|"vah"|"val"), value, first_touch_ts, x_stop_ts,
        context_score, context_label, context_reasons, profile_shape
    """
    context = ["context_score", "context_label", "context_reasons", "profile_shape"]
    cols = ["ts", "kind", "value", "first_touch_ts", "x_stop_ts", *context]
    key = f"daily_profile|{symbol}|{interval}"

    def _f(tf, tt):
        df = _catalog.read_custom_data("DailyVolumeProfile", symbol, tf, tt)
        if df.empty:
            return pd.DataFrame(columns=cols)

        # Each level applies to the day following formation (event ts = D+1 00:00).
        day_ns = 24 * 60 * 60 * 1_000_000_000
        rows = []
        for _, r in df.iterrows():
            for kind in ("poc", "vah", "val"):
                rows.append({
                    "ts": r["ts"], "kind": kind, "value": float(r[kind]),
                    "first_touch_ts": 0, "x_stop_ts": r["ts"].value + day_ns,
                    **{name: r[name] for name in context},
                })
        return pd.DataFrame(rows, columns=cols)

    return _live_fetch(key=key, t_from_dt=t_from_dt, t_to_dt=t_to_dt,
                       fetch_fn=_f, merge_subset=("ts", "kind", "value"))

def load_naked_pocs(symbol, interval, t_from_dt, t_to_dt, *, intervals=None):
    """Read naked POC events from the Nautilus catalog, joined with
    invalidation events to attach ``first_touch_ts`` (ms; 0 if still naked).

    Returns columns ``ts, period, value, first_touch_ts``.
    """
    effective = intervals if intervals else [interval]
    seen = set(); unique = [iv for iv in effective if iv not in seen and not seen.add(iv)]
    key = f"mp_naked|{symbol}|{'_'.join(unique)}"
    requested_kinds = {
        _INTERVAL_TO_SESSION_KIND[iv] for iv in unique if iv in _INTERVAL_TO_SESSION_KIND
    }

    def _f(tf, tt):
        empty = pd.DataFrame(columns=["ts", "period", "value", "first_touch_ts"])
        if not requested_kinds:
            return empty

        formed = _catalog.read_custom_data(
            "NakedPocEvent", symbol, tf, tt,
            columns=["poc_price", "session_kind"],
        )
        if formed.empty:
            return empty
        formed = formed[formed["session_kind"].isin(requested_kinds)]
        if formed.empty:
            return empty

        # Invalidations need a wider window than [tf, tt] — a POC formed
        # inside the window may be invalidated later. Read everything from
        # tf onward; the join filters to matching formations.
        invalid = _catalog.read_custom_data(
            "NakedPocInvalidatedEvent", symbol, tf, None,
            columns=["poc_price", "session_kind", "formed_ts"],
        )

        # Join on (session_kind, poc_price, ts_event_of_formation == formed_ts).
        # NakedPocInvalidatedEvent.formed_ts is the nanosecond ts_event of the
        # original NakedPocEvent. Convert the formed df's ts back to ns for the
        # join key.
        formed = formed.copy()
        formed["formed_ts_ns"] = formed["ts"].astype("int64")  # tz-aware → ns
        formed["first_touch_ts"] = 0  # default: still naked

        if not invalid.empty:
            invalid = invalid[invalid["session_kind"].isin(requested_kinds)]
        if not invalid.empty:
            invalid = invalid[["poc_price", "session_kind", "formed_ts", "ts"]].rename(
                columns={"formed_ts": "formed_ts_ns", "ts": "_inv_ts"}
            )
            merged = formed.merge(
                invalid, on=["poc_price", "session_kind", "formed_ts_ns"], how="left"
            )
            # ts → ms
            touch_ms = (merged["_inv_ts"].astype("int64") // 1_000_000).where(
                merged["_inv_ts"].notna(), 0
            )
            merged["first_touch_ts"] = touch_ms.astype("int64")
            formed = merged

        formed["period"] = formed["session_kind"].map(_SESSION_KIND_TO_INTERVAL)
        formed = formed.rename(columns={"poc_price": "value"})
        return formed[["ts", "period", "value", "first_touch_ts"]].reset_index(drop=True)

    return _live_fetch(
        key=key, t_from_dt=t_from_dt, t_to_dt=t_to_dt, fetch_fn=_f, merge_subset=("ts", "period")
    )

# ──────────────────────────────────────────────────────────────────────────────
# Open Interest — Bybit REST + local parquet cache
# ──────────────────────────────────────────────────────────────────────────────
import urllib.request
import urllib.parse as _urllib_parse
import json as _json
import pathlib as _pathlib


def _bybit_category(symbol: str) -> str:
    """Derive Bybit category from instrument symbol string."""
    sym = symbol.upper()
    # BTCUSD / ETHUSD → inverse;  BTCUSDT / ETHUSDT / SOLUSDT → linear
    if sym.endswith("USDT") or sym.endswith("USDC"):
        return "linear"
    return "inverse"


def _strip_bybit_symbol(symbol: str) -> str:
    """'BTCUSD-INVERSE.BYBIT' → 'BTCUSD', 'BTCUSD' → 'BTCUSD'."""
    s = symbol.split(".")[0]   # drop exchange suffix
    s = s.split("-")[0]         # drop '-INVERSE' / '-LINEAR'
    return s.upper()


_OI_CACHE_DIR = _pathlib.Path.home() / ".cache" / "atm_finplot" / "oi"
_BYBIT_OI_URL = "https://api.bybit.com/v5/market/open-interest"


def _fetch_bybit_oi(raw_symbol: str, category: str, start_ms: int, end_ms: int) -> pd.DataFrame:
    """Fetch all 5-min OI rows from Bybit for [start_ms, end_ms). Returns ts/value df."""
    rows = []
    cursor = None
    while True:
        params = (
            f"category={category}&symbol={raw_symbol}"
            f"&intervalTime=5min&limit=200"
            f"&startTime={start_ms}&endTime={end_ms}"
        )
        if cursor:
            params += f"&cursor={_urllib_parse.quote(str(cursor), safe='')}"
        try:
            with urllib.request.urlopen(f"{_BYBIT_OI_URL}?{params}", timeout=15) as r:
                data = _json.loads(r.read())
        except Exception:
            break
        if data.get("retCode") != 0:
            break
        result = data.get("result", {})
        for item in result.get("list", []):
            try:
                rows.append((int(item["timestamp"]), float(item["openInterest"])))
            except (KeyError, ValueError):
                continue
        cursor = result.get("nextPageCursor")
        if not cursor or not result.get("list"):
            break
    if not rows:
        return pd.DataFrame(columns=["ts", "value"])
    df = pd.DataFrame(rows, columns=["ts_ms", "value"])
    df["ts"] = pd.to_datetime(df["ts_ms"], unit="ms", utc=True)
    return df[["ts", "value"]].drop_duplicates("ts").sort_values("ts").reset_index(drop=True)


def _load_oi_cache(cache_path: _pathlib.Path) -> pd.DataFrame:
    if not cache_path.exists():
        return pd.DataFrame(columns=["ts", "value"])
    try:
        df = pd.read_parquet(cache_path)
        if "ts" not in df.columns:
            return pd.DataFrame(columns=["ts", "value"])
        if df["ts"].dt.tz is None:
            df["ts"] = df["ts"].dt.tz_localize("UTC")
        return df.sort_values("ts").reset_index(drop=True)
    except Exception:
        return pd.DataFrame(columns=["ts", "value"])


def _save_oi_cache(cache_path: _pathlib.Path, df: pd.DataFrame) -> None:
    try:
        cache_path.parent.mkdir(parents=True, exist_ok=True)
        df.to_parquet(cache_path, index=False)
    except Exception:
        pass


def load_open_interest(symbol, exchange, category, t_from_dt, t_to_dt, **kw):
    raw_sym  = _strip_bybit_symbol(symbol)
    cat      = category or _bybit_category(raw_sym)
    cache_path = _OI_CACHE_DIR / f"{raw_sym}_5m.parquet"
    key = f"oi|bybit|{cat}|{raw_sym}"

    def _f(tf, tt):
        # tf/tt are pd.Timestamp (UTC-aware) coming from _live_fetch
        try:
            tf_ts = pd.Timestamp(tf) if not isinstance(tf, pd.Timestamp) else tf
            tt_ts = pd.Timestamp(tt) if not isinstance(tt, pd.Timestamp) else tt
            if tf_ts.tz is None:
                tf_ts = tf_ts.tz_localize("UTC")
            if tt_ts.tz is None:
                tt_ts = tt_ts.tz_localize("UTC")
        except Exception:
            return pd.DataFrame(columns=["ts", "value"])

        cached = _load_oi_cache(cache_path)

        # Identify gaps not covered by the cache and fetch them
        need_fetch: List[Tuple[int, int]] = []
        tf_ms = int(tf_ts.timestamp() * 1000)
        tt_ms = int(tt_ts.timestamp() * 1000)

        if cached.empty:
            need_fetch.append((tf_ms, tt_ms))
        else:
            c_min = int(cached["ts"].min().timestamp() * 1000)
            c_max = int(cached["ts"].max().timestamp() * 1000)
            if tf_ms < c_min:
                need_fetch.append((tf_ms, c_min))
            if tt_ms > c_max + 5 * 60 * 1000:   # > one bar beyond cache end
                need_fetch.append((c_max + 1, tt_ms))

        if need_fetch:
            new_frames = [cached] if not cached.empty else []
            for s_ms, e_ms in need_fetch:
                chunk = _fetch_bybit_oi(raw_sym, cat, s_ms, e_ms)
                if not chunk.empty:
                    new_frames.append(chunk)
            if new_frames:
                merged = pd.concat(new_frames, ignore_index=True)
                merged = merged.drop_duplicates("ts").sort_values("ts").reset_index(drop=True)
                _save_oi_cache(cache_path, merged)
                cached = merged

        if cached.empty:
            return pd.DataFrame(columns=["ts", "value"])
        mask = (cached["ts"] >= tf_ts) & (cached["ts"] < tt_ts)
        return cached[mask].reset_index(drop=True)

    return _live_fetch(key=key, t_from_dt=t_from_dt, t_to_dt=t_to_dt, fetch_fn=_f)

# ──────────────────────────────────────────────────────────────────────────────
# TR / Renko helpers
# ──────────────────────────────────────────────────────────────────────────────
def get_available_tr_params(symbol):
    try:
        df = query_df(f"SELECT DISTINCT tick_trend, tick_reversal FROM {fq('charting.trendreversal')} WHERE symbol=:symbol ORDER BY tick_trend, tick_reversal", {"symbol": symbol})
        if df.empty: return []
        return [f"TR {int(r['tick_trend']) if r['tick_trend']==int(r['tick_trend']) else r['tick_trend']}/{int(r['tick_reversal']) if r['tick_reversal']==int(r['tick_reversal']) else r['tick_reversal']}" for _, r in df.iterrows()]
    except: return []

def parse_tr_interval(label):
    s = label.strip()
    if s.upper().startswith("TR"): s = s[2:].strip()
    parts = s.split("/")
    if len(parts) == 2:
        try: return float(parts[0].strip()), float(parts[1].strip())
        except ValueError: pass
    return 44.0, 26.0

def trendreversal_candles_df(symbol, tick_trend, tick_reversal, t_from_dt, t_to_dt, endpoint=None):
    key = f"tr_candles|{symbol}|{tick_trend}|{tick_reversal}|time"
    def _f(tf, tt):
        return query_df(f"SELECT ts,open,high,low,close,volume FROM {fq('charting.trendreversal')} WHERE symbol=:symbol AND tick_trend=:tick_trend AND tick_reversal=:tick_reversal AND ts>=:t_from AND ts<:t_to ORDER BY ts",
                        {"symbol": symbol, "tick_trend": tick_trend, "tick_reversal": tick_reversal, "t_from": tf, "t_to": tt})
    return _live_fetch(key=key, t_from_dt=t_from_dt, t_to_dt=t_to_dt, fetch_fn=_f)

def get_available_renko_sizes(symbol):
    try:
        df = query_df(f"SELECT DISTINCT brick_size FROM {fq('charting.renko')} WHERE symbol=:symbol ORDER BY brick_size", {"symbol": symbol})
        if df.empty: return []
        return [f"RK {int(r['brick_size']) if r['brick_size']==int(r['brick_size']) else r['brick_size']}" for _, r in df.iterrows()]
    except: return []

def parse_renko_interval(label):
    s = label.strip()
    if s.upper().startswith("RK"): s = s[2:].strip()
    try: return float(s)
    except ValueError: return 100.0

def renko_candles_df_v2(symbol, brick_size, t_from_dt, t_to_dt, endpoint=None):
    key = f"renko_candles|{symbol}|{brick_size}|time"
    def _f(tf, tt):
        return query_df(f"SELECT ts,open,high,low,close,volume FROM {fq('charting.renko')} WHERE symbol=:symbol AND brick_size=:brick_size AND ts>=:t_from AND ts<:t_to ORDER BY ts",
                        {"symbol": symbol, "brick_size": brick_size, "t_from": tf, "t_to": tt})
    return _live_fetch(key=key, t_from_dt=t_from_dt, t_to_dt=t_to_dt, fetch_fn=_f)

# ──────────────────────────────────────────────────────────────────────────────
# Debug helpers
# ──────────────────────────────────────────────────────────────────────────────
def table_minmax_ts(table, where_sql="", params=None): return query_df(f"SELECT MIN(ts) AS min_ts, MAX(ts) AS max_ts FROM {fq(table)}" + (f" WHERE {where_sql}" if where_sql else ""), params or {})
def table_count(table, where_sql="", params=None):
    df = query_df(f"SELECT COUNT(*) AS n FROM {fq(table)}" + (f" WHERE {where_sql}" if where_sql else ""), params or {})
    return int(df.iloc[0]["n"]) if not df.empty else 0
def table_last_rows(table, limit=5, where_sql="", params=None):
    p = dict(params or {}); p["limit"] = int(limit)
    return query_df(f"SELECT * FROM {fq(table)}" + (f" WHERE {where_sql}" if where_sql else "") + " ORDER BY ts DESC LIMIT :limit", p)
def sql_df(sql, db=None): return query_df(sql)