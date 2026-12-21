"""
redis_live_thread.py — Live data overlay from nautilus_service Redis streams.

Polls Redis periodically and emits:
  redis_indicators_ready(dict)  — {stream_label: pd.DataFrame[ts, value]}
  redis_pivots_ready(dict)      — {stream_label: pd.DataFrame}
  redis_signals_ready(df)       — pd.DataFrame of all recent signals

The stream_label is the full stream key suffix used as a display name
(e.g. "1-MINUTE:ema_20", "1-HOUR:zigzag_5pct").

This thread is independent of the MySQL-based IndicatorWorker and
DataWorker — it reads only from Redis (nautilus_service output).
"""
import sys
import threading
import traceback
from pathlib import Path
from typing import Dict, Optional

import pandas as pd
from PyQt6.QtCore import QThread, pyqtSignal

sys.path.insert(0, str(Path(__file__).parent.parent))

from common import redis_streams as rs
import profiles


def _overlay_allowed(declared, display: str, label: str) -> bool:
    """Whether an overlay stream passes the active profile's filter.

    `declared` is the profile's list for this overlay type (indicators/pivots),
    or None when the key is absent. None → no filter (allow all). Otherwise the
    overlay is kept if its full display key "<suffix>:<label>" OR its bare label
    is listed.
    """
    if declared is None:
        return True
    return display in declared or label in declared

POLL_ACTIVE_S = 5.0   # seconds between polls when chart is live
POLL_IDLE_S   = 30.0  # seconds between polls when charts are inactive


class RedisLiveThread(QThread):
    """
    Background thread that reads nautilus_service Redis streams and emits
    live indicator, pivot, and signal overlays to the main UI thread.
    """

    redis_indicators_ready  = pyqtSignal(object)  # dict {label: DataFrame}
    redis_pivots_ready      = pyqtSignal(object)  # dict {label: DataFrame}
    redis_signals_ready     = pyqtSignal(object)  # DataFrame
    redis_portfolio_ready   = pyqtSignal(object)  # dict (latest snapshot)
    redis_zones_ready       = pyqtSignal(object)  # dict {label: long-format zone events DF}

    def __init__(self, state):
        super().__init__()
        self.state   = state
        self.running = True
        self._wakeup = threading.Event()

        state.symbol_changed.connect(lambda _: self._wake())
        state.interval_changed.connect(lambda _: self._wake())
        state.candle_source_changed.connect(lambda _: self._wake())

    def _wake(self):
        self._wakeup.set()

    def force_refresh(self):
        self._wakeup.set()

    def stop(self):
        self.running = False
        self._wakeup.set()
        self.wait(3000)

    def run(self):
        if not rs.available():
            print("[RedisLiveThread] redis-py not available — thread idle")
            return

        while self.running:
            poll_s = POLL_ACTIVE_S if self.state.auto_refresh else POLL_IDLE_S
            self._wakeup.wait(timeout=poll_s)
            self._wakeup.clear()

            if not self.running:
                break

            try:
                self._fetch()
            except Exception as e:
                print(f"[RedisLiveThread] fetch error: {e}")
                traceback.print_exc()

    def _fetch(self):
        sym = self.state.symbol

        # Active profile drives per-overlay filtering. None (no profile applied,
        # e.g. manual stream selection) → no filtering, today's behaviour.
        prof = profiles.get_profile(self.state.active_profile) if self.state.active_profile else None
        ind_decl   = prof.get("indicators") if prof else None
        pivot_decl = prof.get("pivots")     if prof else None

        # ── Indicator streams ─────────────────────────────────────────
        ind_keys = rs.list_indicator_streams(sym)
        ind_data: Dict[str, pd.DataFrame] = {}
        for key in ind_keys:
            try:
                # key format: indicator:{iid}:{step}-{AGG}:{label}
                parts = key.split(":")
                if len(parts) < 4:
                    continue
                suffix, label = parts[2], parts[3]
                display = f"{suffix}:{label}"
                if not _overlay_allowed(ind_decl, display, label):
                    continue
                step_s, agg = suffix.split("-", 1)
                df = rs.indicator_df(sym, int(step_s), agg, label, count=20_000)
                if not df.empty:
                    ind_data[display] = df
            except Exception:
                pass

        if ind_data:
            self.redis_indicators_ready.emit(ind_data)

        # ── Pivot streams ─────────────────────────────────────────────
        pivot_keys = rs.list_pivot_streams(sym)
        pivot_data: Dict[str, pd.DataFrame] = {}
        for key in pivot_keys:
            try:
                parts = key.split(":")
                if len(parts) < 4:
                    continue
                suffix, label = parts[2], parts[3]
                display = f"{suffix}:{label}"
                if not _overlay_allowed(pivot_decl, display, label):
                    continue
                step_s, agg = suffix.split("-", 1)
                df = rs.pivot_df(sym, int(step_s), agg, label, count=5_000)
                if not df.empty:
                    pivot_data[display] = df
            except Exception:
                pass

        if pivot_data:
            self.redis_pivots_ready.emit(pivot_data)

        # ── Signal streams ─────────────────────────────────────────────
        df_sig = rs.all_signals_df(sym)
        if not df_sig.empty:
            self.redis_signals_ready.emit(df_sig)

        # ── Zone-event streams (cctr_zone_fib variant) ─────────────────
        # Stream keys: `zone:{iid}:{tr_label}:{strategy_label}` where tr_label
        # is e.g. "44x26" — NOT the "step-AGG" form used by time bars.
        #
        # Profile zone filter: when a profile is active, show only its own zone
        # (label == signal_label) and only if zones are enabled; otherwise none.
        zones_on  = bool(prof.get("zones")) if prof else True
        zone_self = prof.get("signal_label") if prof else None
        zone_keys = rs.list_zone_streams(sym)
        zone_data: Dict[str, pd.DataFrame] = {}
        for key in zone_keys:
            try:
                parts = key.split(":")
                if len(parts) < 4:
                    continue
                suffix, label = parts[2], parts[3]
                if prof is not None and (not zones_on or label != zone_self):
                    continue
                df = rs.zone_events_df(sym, suffix, label=label, count=20_000)
                if not df.empty:
                    display = f"{suffix}:{label}"
                    zone_data[display] = df
            except Exception as e:
                print(f"[RedisLiveThread] zone fetch error ({key}): {e}")
        # Always emit (even empty) so a profile that hides all zones clears the
        # overlay rather than leaving the prior profile's zones rendered.
        self.redis_zones_ready.emit(zone_data)

        # ── Portfolio stats stream ─────────────────────────────────────
        stats = rs.latest_portfolio_stats(sym)
        if stats:
            self.redis_portfolio_ready.emit(stats)
