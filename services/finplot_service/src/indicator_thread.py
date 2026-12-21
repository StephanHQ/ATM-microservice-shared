"""
indicator_thread.py — Background indicator data fetcher.

EXTRACTED from data_thread.py to run on its own polling cycle,
independent of candle/signal/trade fetching.

KEY DIFFERENCES from the old combined DataWorker:
  1. Own polling cycle (8-30s, adaptive) — slow indicator queries
     don't delay candle updates.
  2. Processes backfill notifications independently.
  3. Caches (series, HTF, pivots) are local to this thread.
  4. Reads AppState for config but doesn't modify it.

SIGNALS:
  indicator_data_ready(dict)   — {idx: pd.DataFrame} for each indicator
  indicator_status_ready(dict) — {idx: {status, detail, rows}}
"""
import sys
import time
import threading
import traceback
from pathlib import Path
from datetime import datetime as _dt, timedelta as _td
from typing import Any, Dict, List, Optional, Set, Tuple

import pandas as pd
from PyQt6.QtCore import QThread, pyqtSignal

sys.path.insert(0, str(Path(__file__).parent.parent))

from common.data import (
    load_cvd_series, load_obv_series, load_delta_series,
    load_open_interest, load_market_profiles, load_naked_pocs,
    load_daily_profiles, volume_series_time,
)
from common.sql import query_df, fq
from common.candles_jobs import enqueue_indicator
from common.keys import build_key

from notify_listener import drain_completed

# ── Pre-computed indicator loaders ────────────────────────────────
PRECOMPUTED = {
    "obv": lambda sym, iv, tf, tt: load_obv_series(sym, iv, tf, tt),
    "cvd": lambda sym, iv, tf, tt: load_cvd_series(sym, iv, tf, tt),
    "delta": lambda sym, iv, tf, tt: load_delta_series(sym, iv, tf, tt),
    "open_interest": lambda sym, iv, tf, tt: load_open_interest(sym, None, None, tf, tt),
    "market_profile": lambda sym, iv, tf, tt: load_market_profiles(sym, iv, tf, tt),
    "daily_profile": lambda sym, iv, tf, tt: load_daily_profiles(sym, iv, tf, tt),
    "volume": lambda sym, iv, tf, tt: volume_series_time(sym, iv, tf, tt),
    # VWAP/AVWAP are computed locally in layout.py from _last_candles;
    # these no-op entries just trigger the update_indicators callback.
    "vwap":  lambda sym, iv, tf, tt: pd.DataFrame(columns=["ts", "value"]),
    "avwap": lambda sym, iv, tf, tt: pd.DataFrame(columns=["ts", "value"]),
}
PIVOT_IDS = frozenset({"zigzag", "zigzag_range", "zigzag_tentative", "divergence"})

# ── Tuning ────────────────────────────────────────────────────────
ENQUEUE_COOLDOWN_S      = 300
HTF_INDICATOR_CACHE_TTL = 300.0
HTF_MIN_LOOKBACK_DAYS   = 365
NOTIFY_RETRY_GRACE_S    = 5

# Poll intervals
BASE_POLL_MS   = 12000
IDLE_POLL_MS   = 45000
ACTIVE_POLL_MS = 12000

STATUS_OK           = "ok"
STATUS_EMPTY        = "empty"
STATUS_BACKFILLING  = "backfilling"
STATUS_TIMEOUT      = "timeout"
STATUS_ERROR        = "error"
STATUS_LOADING      = "loading"
STATUS_HIDDEN       = "hidden"


class IndicatorWorker(QThread):
    """
    Dedicated thread for indicator data fetching.

    Reads state.active_indicators and state.effective_date_range
    each cycle. Emits indicator data + status to the main thread.
    """

    indicator_data_ready = pyqtSignal(object)    # dict: {idx: DataFrame}
    indicator_status_ready = pyqtSignal(object)  # dict: {idx: {status, detail, rows}}

    def __init__(self, state):
        super().__init__()
        self.state = state
        self.running = True
        self._force = True   # fetch immediately on first run, no 12 s wait
        self._wakeup = threading.Event()

        # Config tracking
        self._last_config: Optional[tuple] = None

        # ── Caches ──
        self._series_cache: Dict[str, Dict] = {}
        self._htf_cache: Dict[int, pd.DataFrame] = {}
        self._htf_cache_ts: float = 0
        self._htf_cache_statuses: Dict[int, Dict] = {}

        # Adaptive polling
        self._current_poll_ms = BASE_POLL_MS
        self._consecutive_idle = 0
        self._force_bypass = False

        # Wiring — react to config/indicator changes
        state.symbol_changed.connect(lambda _: self._mark_force())
        state.interval_changed.connect(lambda _: self._mark_force())
        state.candle_source_changed.connect(lambda _: self._mark_force())
        state.lookback_changed.connect(lambda _: self._mark_force())
        state.date_range_changed.connect(self._mark_force)
        state.indicators_changed.connect(self._mark_force)

    def _mark_force(self):
        self._force = True
        self._consecutive_idle = 0
        self._current_poll_ms = ACTIVE_POLL_MS
        self._wakeup.set()

    def force_refresh(self):
        self._force = True
        self._consecutive_idle = 0
        self._current_poll_ms = ACTIVE_POLL_MS
        self._force_bypass = True
        self._wakeup.set()

    def _config_key(self) -> tuple:
        return (
            self.state.symbol, self.state.interval,
            self.state.candle_source, self.state.lookback,
        )

    def run(self):
        while self.running:
            # ── GIL-friendly wait: one blocking call ──
            # Event.wait() releases the GIL for the full duration.
            # Wakes on: timeout, force_refresh(), or _mark_force().
            if not self._force:
                wait_s = (self._current_poll_ms if self.state.auto_refresh else 2000) / 1000.0
                self._wakeup.wait(timeout=wait_s)
                self._wakeup.clear()

            if not self.running:
                break

            should_fetch = self._force or self.state.auto_refresh
            cfg = self._config_key()

            if cfg != self._last_config:
                should_fetch = True
                self._invalidate_all_caches("config changed")

            if not should_fetch:
                continue

            if not self.state.charts_active and not self._force_bypass:
                continue
            self._force_bypass = False

            self._force = False
            self._last_config = cfg

            try:
                self._fetch_indicators()
            except Exception as e:
                print(f"[IndicatorWorker] fetch error: {e}")
                traceback.print_exc()

    def stop(self):
        self.running = False
        self._wakeup.set()  # unblock the wait
        self.wait(3000)

    # ══════════════════════════════════════════════════════════════
    # Cache management
    # ══════════════════════════════════════════════════════════════

    def _invalidate_all_caches(self, reason: str):
        self._htf_cache.clear()
        self._htf_cache_ts = 0
        self._htf_cache_statuses.clear()
        self._series_cache.clear()
        print(f"[IndicatorWorker] caches invalidated ({reason})")

    # ══════════════════════════════════════════════════════════════
    # Backfill notifications
    # ══════════════════════════════════════════════════════════════

    def _process_backfill_notifications(self):
        completed = drain_completed()
        if not completed:
            return False

        sym = self.state.symbol
        near_expired = time.time() - ENQUEUE_COOLDOWN_S + NOTIFY_RETRY_GRACE_S

        print(f"[IndicatorWorker] drained {len(completed)} notification(s)")

        for job_name, payload in completed.items():
            rows = payload.get("rows", 0)
            matched = False
            for ind_idx, ind in enumerate(self.state.active_indicators):
                key = ind.get("indicator_key", "")
                if key:
                    expected = f"{sym}_{key}"
                    if job_name == expected or job_name.endswith(key):
                        ind["_last_enqueue"] = near_expired
                        ind.pop("_first_seen_empty", None)
                        self._series_cache.pop(key, None)
                        if "raw_candles" in ind.get("source", ""):
                            self._htf_cache.pop(ind_idx, None)
                            self._htf_cache_statuses.pop(ind_idx, None)
                        matched = True
                        print(f"[IndicatorWorker] backfill done: {ind.get('id', '?')} "
                              f"({rows} rows) — cooldown fast-tracked")
                        break
                ind_name = ind.get("name", "")
                if ind_name and (job_name == ind_name or job_name.endswith(ind_name)):
                    ind["_last_enqueue"] = near_expired
                    ind.pop("_first_seen_empty", None)
                    ik = ind.get("indicator_key", "")
                    if ik:
                        self._series_cache.pop(ik, None)
                    if "raw_candles" in ind.get("source", ""):
                        self._htf_cache.pop(ind_idx, None)
                        self._htf_cache_statuses.pop(ind_idx, None)
                    matched = True
                    break

            if not matched:
                print(f"[IndicatorWorker] unmatched notification: {job_name}")

        return True

    # ══════════════════════════════════════════════════════════════
    # Main indicator fetch
    # ══════════════════════════════════════════════════════════════

    def _fetch_indicators(self):
        indicators = self.state.active_indicators
        if not indicators:
            return

        t_from, t_to = self.state.effective_date_range
        sym = self.state.symbol
        iv = self.state.interval
        statuses: Dict[int, Dict] = {}

        precomputed_jobs = []
        analytics_fast = []
        analytics_slow = []
        analytics_pivots = []
        npoc_jobs = []
        untouched_open_jobs = []

        for idx, ind in enumerate(indicators):
            if not ind.get("visible", True):
                statuses[idx] = {"status": STATUS_HIDDEN, "detail": "Hidden", "rows": 0}
                continue

            ind_id = ind["id"]

            if ind_id == "naked_poc":
                npoc_jobs.append((idx, ind))
                continue

            # untouched_open uses LIKE-pattern SQL to avoid key-mismatch
            if ind_id == "untouched_open":
                untouched_open_jobs.append((idx, ind))
                continue

            # Pre-computed indicators always use their direct loader;
            # strategy_source only controls UI grouping, not data routing.
            if ind_id in PRECOMPUTED:
                precomputed_jobs.append((idx, ind))
                continue

            is_strategy_linked = bool(ind.get("strategy_source"))

            # Build key if missing
            if not ind.get("indicator_key"):
                try:
                    params = ind.get("params", {})
                    ind_interval = params.get("interval", iv)
                    clean_params = {k: v for k, v in params.items() if k != "interval"}
                    source = ind.get("source", "candles.close")
                    is_non_time = any(s in source for s in ("trendreversal", "renko"))
                    tf_for_key = "" if is_non_time else ind_interval
                    key = build_key(
                        id=ind_id, params=clean_params,
                        timeframe=tf_for_key, source=source,
                    )
                    ind["indicator_key"] = key
                except Exception as e:
                    statuses[idx] = {"status": STATUS_ERROR, "detail": str(e)[:80], "rows": 0}
                    continue

            key = ind["indicator_key"]
            if ind_id in PIVOT_IDS:
                analytics_pivots.append((idx, ind, key))
            else:
                source = ind.get("source", "")
                if "raw_candles" in source:
                    analytics_slow.append((idx, ind, key))
                else:
                    analytics_fast.append((idx, ind, key))

        self._process_backfill_notifications()

        result: Dict[int, pd.DataFrame] = {}

        # ── Fast series (charting.candles based) ──
        if analytics_fast:
            batch_result, batch_statuses = self._batch_fetch_series(
                sym, analytics_fast, t_from, t_to,
            )
            result.update(batch_result)
            statuses.update(batch_statuses)

        # ── Slow series (raw_candles based — HTF, cached) ──
        now = time.time()
        htf_cache_expired = (now - self._htf_cache_ts) > HTF_INDICATOR_CACHE_TTL

        if analytics_slow:
            htf_t_from = t_from
            _min_htf = _dt.utcnow() - _td(days=HTF_MIN_LOOKBACK_DAYS)
            if isinstance(htf_t_from, _dt) and htf_t_from > _min_htf:
                htf_t_from = _min_htf

            if htf_cache_expired:
                batch_result, batch_statuses = self._batch_fetch_series(
                    sym, analytics_slow, htf_t_from, t_to,
                )
                result.update(batch_result)
                statuses.update(batch_statuses)
                if batch_result:
                    self._htf_cache = dict(batch_result)
                    self._htf_cache_statuses = dict(batch_statuses)
                    self._htf_cache_ts = now
                else:
                    self._htf_cache_ts = now - HTF_INDICATOR_CACHE_TTL + 5
            else:
                result.update(self._htf_cache)
                statuses.update(self._htf_cache_statuses)

        # ── Pivots ──
        if analytics_pivots:
            batch_result, batch_statuses = self._batch_fetch_pivots(
                sym, analytics_pivots, t_from, t_to,
            )
            result.update(batch_result)
            statuses.update(batch_statuses)

        # ── Untouched open levels (LIKE-pattern query) ──
        if untouched_open_jobs:
            batch_result, batch_statuses = self._fetch_untouched_open_levels(
                sym, untouched_open_jobs, t_from, t_to,
            )
            result.update(batch_result)
            statuses.update(batch_statuses)

        # ── Pre-computed indicators ──
        for idx, ind in precomputed_jobs:
            try:
                ind_id = ind["id"]
                params = ind.get("params", {})
                ind_interval = params.get("interval", iv)

                src = self.state.candle_source
                is_tr = "trendreversal" in src
                is_renko = "renko" in src

                # When chart shows TR/Renko candles and the indicator is
                # CVD/OBV/delta, read the embedded order-flow columns from
                # the source table instead of charting.cvd_obv (which only
                # has time-based intervals like "1m").
                if ind_id in ("cvd", "obv", "delta") and (is_tr or is_renko):
                    df = self._fetch_orderflow_from_source(
                        sym, ind_id, t_from, t_to, is_tr=is_tr,
                    )
                    n = len(df) if df is not None and not df.empty else 0
                    if n > 0:
                        result[idx] = df
                        statuses[idx] = {"status": STATUS_OK, "detail": f"{n:,} rows", "rows": n}
                    else:
                        statuses[idx] = {"status": STATUS_EMPTY, "detail": "No data", "rows": 0}
                    continue

                # Volume on TR/Renko also comes from the source table
                if ind_id == "volume" and (is_tr or is_renko):
                    df = self._fetch_volume_from_source(sym, t_from, t_to, is_tr=is_tr)
                    n = len(df) if df is not None and not df.empty else 0
                    if n > 0:
                        result[idx] = df
                        statuses[idx] = {"status": STATUS_OK, "detail": f"{n:,} rows", "rows": n}
                    else:
                        statuses[idx] = {"status": STATUS_EMPTY, "detail": "No data", "rows": 0}
                    continue

                loader = PRECOMPUTED[ind_id]
                df = loader(sym, ind_interval, t_from, t_to)
                n = len(df) if df is not None and not df.empty else 0
                # Always put key in result — empty DF acts as sentinel so
                # layout.update_indicators sees the key and can trigger local compute.
                result[idx] = df if (df is not None and not df.empty) else pd.DataFrame()
                if n > 0:
                    statuses[idx] = {"status": STATUS_OK, "detail": f"{n:,} rows", "rows": n}
                else:
                    statuses[idx] = {"status": STATUS_EMPTY, "detail": "No data", "rows": 0}
            except Exception as e:
                statuses[idx] = {"status": STATUS_ERROR, "detail": str(e)[:80], "rows": 0}

        # ── Naked POCs ──
        for idx, ind in npoc_jobs:
            try:
                params = ind.get("params", {})
                intervals = self._resolve_npoc_intervals(params)
                df = load_naked_pocs(sym, intervals[0], t_from, t_to, intervals=intervals)
                n = len(df) if df is not None and not df.empty else 0
                if n > 0:
                    result[idx] = df
                    statuses[idx] = {"status": STATUS_OK, "detail": f"{n:,} rows", "rows": n}
                else:
                    statuses[idx] = {"status": STATUS_EMPTY, "detail": "No data", "rows": 0}
            except Exception as e:
                statuses[idx] = {"status": STATUS_ERROR, "detail": str(e)[:80], "rows": 0}

        # ── Adaptive polling ──
        has_data = bool(result)
        if has_data:
            self._consecutive_idle = 0
            self._current_poll_ms = ACTIVE_POLL_MS
        else:
            self._consecutive_idle += 1
            if self._consecutive_idle > 5:
                self._current_poll_ms = min(
                    self._current_poll_ms + 1000, IDLE_POLL_MS,
                )

        # ── Emit ──
        if result:
            self.indicator_data_ready.emit(result)
        self.indicator_status_ready.emit(statuses)

    # ══════════════════════════════════════════════════════════════
    # Batch series fetch (with incremental cache)
    # ══════════════════════════════════════════════════════════════

    def _batch_fetch_series(self, sym, items, t_from, t_to):
        result = {}
        statuses = {}

        keys = [key for _, _, key in items]
        key_to_idx = {key: idx for idx, _, key in items}
        key_to_ind = {key: ind for _, ind, key in items}

        if not keys:
            return result, statuses

        # ── INCREMENTAL PATH: all keys cached ──
        all_cached = all(
            key in self._series_cache
            and self._series_cache[key].get("df") is not None
            and not self._series_cache[key]["df"].empty
            for key in keys
        )

        if all_cached:
            min_max_ts = min(
                self._series_cache[key]["max_ts"] for key in keys
            )
            quoted_keys = ", ".join(
                f"'{k.replace(chr(39), chr(39)+chr(39))}'" for k in keys
            )
            sql = f"""
                SELECT indicator, ts, `value` AS value
                FROM `analytics`.`analytics_indicators`
                WHERE symbol = :symbol
                  AND indicator IN ({quoted_keys})
                  AND ts > :t_from AND ts < :t_to
                ORDER BY indicator, ts
            """
            try:
                df_inc = query_df(sql, {"symbol": sym, "t_from": min_max_ts, "t_to": t_to})
            except Exception as e:
                print(f"[IndicatorWorker] incremental series error: {e}")
                df_inc = pd.DataFrame()

            inc_groups = {}
            if not df_inc.empty:
                for key_val, grp in df_inc.groupby("indicator"):
                    inc_groups[key_val] = grp[["ts", "value"]].reset_index(drop=True)

            n_new_total = 0
            for key in keys:
                idx = key_to_idx[key]
                cached_df = self._series_cache[key]["df"]
                new_df = inc_groups.get(key)

                if new_df is not None and not new_df.empty:
                    merged = pd.concat([cached_df, new_df], ignore_index=True)
                    merged = (
                        merged.drop_duplicates(subset=["ts"], keep="last")
                        .sort_values("ts")
                        .reset_index(drop=True)
                    )
                    self._series_cache[key]["df"] = merged
                    self._series_cache[key]["max_ts"] = merged["ts"].max()
                    result[idx] = merged
                    n = len(merged)
                    n_new = len(new_df)
                    n_new_total += n_new
                    statuses[idx] = {
                        "status": STATUS_OK,
                        "detail": f"{n:,} rows (+{n_new})",
                        "rows": n,
                    }
                else:
                    result[idx] = cached_df
                    n = len(cached_df)
                    statuses[idx] = {
                        "status": STATUS_OK,
                        "detail": f"{n:,} rows (cached)",
                        "rows": n,
                    }

            if n_new_total > 0:
                print(f"[IndicatorWorker] incremental: {n_new_total} new rows "
                      f"across {len(inc_groups)} indicators")

            return result, statuses

        # ── FULL FETCH PATH ──
        quoted_keys = ", ".join(
            f"'{k.replace(chr(39), chr(39)+chr(39))}'" for k in keys
        )
        sql = f"""
            SELECT indicator, ts, `value` AS value
            FROM `analytics`.`analytics_indicators`
            WHERE symbol = :symbol
              AND indicator IN ({quoted_keys})
              AND ts >= :t_from AND ts < :t_to
            ORDER BY indicator, ts
        """
        try:
            df_all = query_df(sql, {"symbol": sym, "t_from": t_from, "t_to": t_to})

            if df_all.empty:
                for idx, ind, key in items:
                    self._handle_empty_indicator(idx, ind, key, sym, statuses)
                return result, statuses

            for key, group_df in df_all.groupby("indicator"):
                idx = key_to_idx.get(key)
                if idx is None:
                    continue
                indicator_df = group_df[["ts", "value"]].reset_index(drop=True)
                n = len(indicator_df)
                if n > 0:
                    result[idx] = indicator_df
                    statuses[idx] = {"status": STATUS_OK, "detail": f"{n:,} rows", "rows": n}
                    self._series_cache[key] = {
                        "df": indicator_df.copy(),
                        "max_ts": indicator_df["ts"].max(),
                    }

            found_keys = set(df_all["indicator"].unique()) if not df_all.empty else set()
            for idx, ind, key in items:
                if key not in found_keys and idx not in statuses:
                    self._handle_empty_indicator(idx, ind, key, sym, statuses)

        except Exception as e:
            print(f"[IndicatorWorker] batch series error: {e}")
            for idx, ind, key in items:
                statuses[idx] = {"status": STATUS_ERROR, "detail": str(e)[:80], "rows": 0}

        return result, statuses

    # ══════════════════════════════════════════════════════════════
    # Batch pivot fetch
    # ══════════════════════════════════════════════════════════════

    def _batch_fetch_pivots(self, sym, items, t_from, t_to):
        result = {}
        statuses = {}

        keys = [key for _, _, key in items]
        key_to_idx = {key: idx for idx, _, key in items}

        if not keys:
            return result, statuses

        quoted_keys = ", ".join(
            f"'{k.replace(chr(39), chr(39)+chr(39))}'" for k in keys
        )
        sql = f"""
            SELECT `indicator`, ts, first_touch_ts, `value` AS value,
                   is_high, pivot_kind, cum_volume, label, value_tag
            FROM `analytics`.`pivots`
            WHERE symbol = :symbol
              AND `indicator` IN ({quoted_keys})
              AND ts >= :t_from AND ts < :t_to
            ORDER BY `indicator`, ts
        """
        try:
            df_all = query_df(sql, {"symbol": sym, "t_from": t_from, "t_to": t_to})

            if df_all.empty:
                for idx, ind, key in items:
                    self._handle_empty_indicator(idx, ind, key, sym, statuses)
                return result, statuses

            for key, group_df in df_all.groupby("indicator"):
                idx = key_to_idx.get(key)
                if idx is None:
                    continue
                pivot_df = group_df.drop(columns=["indicator"]).reset_index(drop=True)
                if "first_touch_ts" in pivot_df.columns:
                    def to_ms(v):
                        if v is None or pd.isna(v): return 0
                        try:
                            val = float(v)
                            return int(val) if val > 0 else 0
                        except (TypeError, ValueError):
                            pass
                        try:
                            ts = pd.Timestamp(v)
                            if ts.tzinfo is None:
                                ts = ts.tz_localize("UTC")
                            ms = int(ts.timestamp() * 1000)
                            return ms if ms > 0 else 0
                        except Exception:
                            return 0
                    pivot_df["first_touch_ts"] = pivot_df["first_touch_ts"].apply(to_ms)
                n = len(pivot_df)
                if n > 0:
                    result[idx] = pivot_df
                    statuses[idx] = {"status": STATUS_OK, "detail": f"{n:,} rows", "rows": n}

            found_keys = set(df_all["indicator"].unique()) if not df_all.empty else set()
            for idx, ind, key in items:
                if key not in found_keys and idx not in statuses:
                    self._handle_empty_indicator(idx, ind, key, sym, statuses)

        except Exception as e:
            print(f"[IndicatorWorker] batch pivots error: {e}")
            for idx, ind, key in items:
                statuses[idx] = {"status": STATUS_ERROR, "detail": str(e)[:80], "rows": 0}

        return result, statuses

    # ══════════════════════════════════════════════════════════════
    # Untouched open levels (LIKE-pattern, avoids key mismatch)
    # ══════════════════════════════════════════════════════════════

    def _fetch_untouched_open_levels(self, sym, items, t_from, t_to):
        result = {}
        statuses = {}
        if not items:
            return result, statuses

        pk_in = "'2h', '4h', '8h', 'D', 'W', 'M', '3M'"

        # FIX: When show_touched=true, fetch ALL levels (both untouched and touched).
        # Previously the query always filtered to first_touch_ts = epoch, which
        # excluded any levels that had been correctly marked as touched.
        show_touched = any(
            ind.get("params", {}).get("show_touched", False)
            for _, ind in items
        )
        touch_filter = "" if show_touched else "AND first_touch_ts = TIMESTAMP '1970-01-01 00:00:00'"

        sql = f"""
            SELECT ts, first_touch_ts, `value` AS value, is_high,
                   pivot_kind, cum_volume, label, value_tag
            FROM `analytics`.`pivots`
            WHERE symbol = :symbol
              AND `indicator` LIKE 'untouched_open(%'
              AND pivot_kind IN ({pk_in})
              {touch_filter}
              AND ts >= :t_from AND ts < :t_to
            ORDER BY ts
        """
        try:
            df = query_df(sql, {"symbol": sym, "t_from": t_from, "t_to": t_to})

            if df is not None and not df.empty:
                df = df.copy()
                if "first_touch_ts" in df.columns:
                    def to_ms(v):
                        if v is None or pd.isna(v): return 0
                        try:
                            val = float(v)
                            return int(val) if val > 0 else 0
                        except (TypeError, ValueError):
                            pass
                        try:
                            ts = pd.Timestamp(v)
                            if ts.tzinfo is None:
                                ts = ts.tz_localize("UTC")
                            ms = int(ts.timestamp() * 1000)
                            return ms if ms > 0 else 0
                        except Exception:
                            return 0
                    df["first_touch_ts"] = df["first_touch_ts"].apply(to_ms)
                n = len(df)
                for idx, ind in items:
                    result[idx] = df
                    statuses[idx] = {"status": STATUS_OK, "detail": f"{n:,} rows", "rows": n}
            else:
                for idx, ind in items:
                    self._handle_empty_indicator(
                        idx, ind, ind.get("indicator_key", ""), sym, statuses
                    )
        except Exception as e:
            print(f"[IndicatorWorker] untouched_open error: {e}")
            for idx, ind in items:
                statuses[idx] = {"status": STATUS_ERROR, "detail": str(e)[:80], "rows": 0}

        return result, statuses

    # ══════════════════════════════════════════════════════════════
    # Empty indicator handling (enqueue backfill)
    # ══════════════════════════════════════════════════════════════

    def _handle_empty_indicator(self, idx, ind, key, sym, statuses):
        is_strat = bool(ind.get("strategy_source"))

        if is_strat:
            first_seen = ind.get("_first_seen_empty", 0)
            if first_seen == 0:
                ind["_first_seen_empty"] = time.time()
                statuses[idx] = {
                    "status": STATUS_BACKFILLING,
                    "detail": "Waiting for backfill…",
                    "rows": 0,
                }
            else:
                elapsed = int(time.time() - first_seen)
                statuses[idx] = {
                    "status": STATUS_BACKFILLING,
                    "detail": f"Backfilling… ({elapsed}s elapsed)",
                    "rows": 0,
                }
            return

        last_enq = ind.get("_last_enqueue", 0)
        elapsed = time.time() - last_enq

        if last_enq == 0:
            try:
                enqueue_indicator(sym, key)
            except Exception:
                pass
            ind["_last_enqueue"] = time.time()
            statuses[idx] = {
                "status": STATUS_BACKFILLING,
                "detail": "Enqueued — backfill starting…",
                "rows": 0,
            }
        elif elapsed < ENQUEUE_COOLDOWN_S:
            wait_s = int(ENQUEUE_COOLDOWN_S - elapsed)
            statuses[idx] = {
                "status": STATUS_BACKFILLING,
                "detail": f"Backfilling… (retry in ~{wait_s}s)",
                "rows": 0,
            }
        else:
            try:
                enqueue_indicator(sym, key)
            except Exception:
                pass
            ind["_last_enqueue"] = time.time()
            statuses[idx] = {
                "status": STATUS_BACKFILLING,
                "detail": "Re-enqueued…",
                "rows": 0,
            }

    # ══════════════════════════════════════════════════════════════
    # Helpers
    # ══════════════════════════════════════════════════════════════

    def _fetch_orderflow_from_source(
        self, sym: str, field: str, t_from, t_to, is_tr: bool = True,
    ) -> pd.DataFrame:
        """
        Fetch CVD/OBV/delta from the TR or Renko source table's embedded
        order-flow columns, so the chart panel shows the same data the
        strategy sees (per-bar, not per-1m-bucket).
        """
        from common.data import DataFramePreprocessor, parse_tr_interval, parse_renko_interval

        col_map = {
            "cvd": "cum_delta",
            "obv": "obv",
            "delta": "delta",
        }
        db_col = col_map.get(field, "cum_delta")

        iv = self.state.interval
        if is_tr:
            table = "charting.trendreversal"
            tt, tr = parse_tr_interval(iv)
            where_extra = f"AND tick_trend={tt} AND tick_reversal={tr}"
        else:
            table = "charting.renko"
            brick = parse_renko_interval(iv)
            where_extra = f"AND brick_size={brick}"

        sql = (
            f"SELECT ts, `{db_col}` AS value "
            f"FROM `{table.split('.')[0]}`.`{table.split('.')[1]}` "
            f"WHERE symbol = :symbol {where_extra} "
            f"AND ts >= :t_from AND ts < :t_to "
            f"ORDER BY ts ASC"
        )
        try:
            df = query_df(sql, {"symbol": sym, "t_from": t_from, "t_to": t_to})
            df = DataFramePreprocessor.normalize_timestamps(df)
            if not df.empty:
                return df
        except Exception as e:
            print(f"[IndicatorWorker] orderflow source SQL error ({field}): {e}")

        # SQL backend (charting.trendreversal) is dead — fall back to the
        # Redis trendreversal stream, which carries the same orderflow fields.
        if is_tr:
            try:
                from common import redis_streams as _rs
                _parsed = _rs.parse_tr_interval(iv)
                if _parsed is None:
                    return pd.DataFrame(columns=["ts", "value"])
                tt2, tr2 = _parsed
                df = _rs.tr_orderflow_df(sym, tt2, tr2, field=field, count=200_000)
                if not df.empty:
                    # Window filter — t_from/t_to may be naive or tz-aware.
                    ts = pd.to_datetime(df["ts"], utc=True)
                    def _to_utc(x):
                        t = pd.Timestamp(x)
                        return t.tz_convert("UTC") if t.tz is not None else t.tz_localize("UTC")
                    lo = _to_utc(t_from) if t_from else ts.min()
                    hi = _to_utc(t_to)   if t_to   else ts.max()
                    df = df.loc[(ts >= lo) & (ts < hi)].reset_index(drop=True)
                return df
            except Exception as e:
                print(f"[IndicatorWorker] orderflow Redis fallback error ({field}): {e}")
        return pd.DataFrame(columns=["ts", "value"])

    def _fetch_volume_from_source(
        self, sym: str, t_from, t_to, is_tr: bool = True,
    ) -> pd.DataFrame:
        """Fetch volume from TR or Renko source table."""
        from common.data import DataFramePreprocessor, parse_tr_interval, parse_renko_interval

        iv = self.state.interval
        if is_tr:
            table = "charting.trendreversal"
            tt, tr = parse_tr_interval(iv)
            where_extra = f"AND tick_trend={tt} AND tick_reversal={tr}"
        else:
            table = "charting.renko"
            brick = parse_renko_interval(iv)
            where_extra = f"AND brick_size={brick}"

        sql = (
            f"SELECT ts, volume AS value "
            f"FROM `{table.split('.')[0]}`.`{table.split('.')[1]}` "
            f"WHERE symbol = :symbol {where_extra} "
            f"AND ts >= :t_from AND ts < :t_to "
            f"ORDER BY ts ASC"
        )
        try:
            df = query_df(sql, {"symbol": sym, "t_from": t_from, "t_to": t_to})
            df = DataFramePreprocessor.normalize_timestamps(df)
            if not df.empty:
                return df
        except Exception as e:
            print(f"[IndicatorWorker] volume source SQL error: {e}")
        if is_tr:
            try:
                from common import redis_streams as _rs
                _parsed = _rs.parse_tr_interval(iv)
                if _parsed is None:
                    return pd.DataFrame(columns=["ts", "value"])
                tt2, tr2 = _parsed
                df = _rs.tr_orderflow_df(sym, tt2, tr2, field="volume", count=200_000)
                if not df.empty:
                    ts = pd.to_datetime(df["ts"], utc=True)
                    def _to_utc(x):
                        t = pd.Timestamp(x)
                        return t.tz_convert("UTC") if t.tz is not None else t.tz_localize("UTC")
                    lo = _to_utc(t_from) if t_from else ts.min()
                    hi = _to_utc(t_to)   if t_to   else ts.max()
                    df = df.loc[(ts >= lo) & (ts < hi)].reset_index(drop=True)
                return df
            except Exception as e:
                print(f"[IndicatorWorker] volume Redis fallback error: {e}")
        return pd.DataFrame(columns=["ts", "value"])

    @staticmethod
    def _resolve_npoc_intervals(params):
        explicit = params.get("intervals")
        if explicit and isinstance(explicit, list):
            return explicit
        r = []
        if params.get("show_daily", True):
            r.append("1d")
        if params.get("show_weekly", False):
            r.append("1W")
        if params.get("show_monthly", False):
            r.append("1M")
        return r or ["1d"]