"""
data_thread.py — Candle data fetcher via Redis (nautilus_service bar streams).

All data comes through Redis. GreptimeDB / MySQL removed.
"""
import threading
import traceback
from pathlib import Path
import sys

import pandas as pd
from PyQt6.QtCore import QThread, pyqtSignal

sys.path.insert(0, str(Path(__file__).parent.parent))

from common import redis_streams as _rs

BASE_POLL_MS   = 8000
IDLE_POLL_MS   = 20000
ACTIVE_POLL_MS = 8000


class DataWorker(QThread):
    """
    Reads OHLCV bars from Redis (nautilus_service bar streams).
    Emits data_ready(dict) with keys: candles, candles_changed,
    signals, trades, completed_trades, summary, equity_curve.
    """

    data_ready = pyqtSignal(object)

    def __init__(self, state):
        super().__init__()
        self.state = state
        self.running = True
        self._wakeup = threading.Event()
        self._wakeup.set()
        self._last_config = None
        self._force_bypass = False

        self._last_candle_count = 0
        self._last_candle_max_ts = None
        self._consecutive_no_change = 0
        self._current_poll_ms = BASE_POLL_MS

        state.symbol_changed.connect(lambda _: self._mark_force())
        state.interval_changed.connect(lambda _: self._mark_force())
        state.candle_source_changed.connect(lambda _: self._mark_force())
        state.lookback_changed.connect(lambda _: self._mark_force())
        state.date_range_changed.connect(self._mark_force)

    def _mark_force(self):
        self._consecutive_no_change = 0
        self._current_poll_ms = ACTIVE_POLL_MS
        self._wakeup.set()

    def force_refresh(self):
        self._consecutive_no_change = 0
        self._current_poll_ms = ACTIVE_POLL_MS
        self._force_bypass = True
        self._wakeup.set()

    def _config_key(self):
        return (self.state.symbol, self.state.interval)

    def run(self):
        while self.running:
            triggered = self._wakeup.wait(timeout=self._current_poll_ms / 1000.0)
            self._wakeup.clear()

            if not self.running:
                break

            should_fetch = triggered or self.state.auto_refresh
            cfg = self._config_key()

            if cfg != self._last_config:
                should_fetch = True

            if not should_fetch:
                continue

            if not self.state.charts_active and not self._force_bypass:
                continue
            self._force_bypass = False
            self._last_config = cfg

            try:
                changed = self._fetch_main()
                if changed:
                    self._consecutive_no_change = 0
                    self._current_poll_ms = ACTIVE_POLL_MS
                else:
                    self._consecutive_no_change += 1
                    if self._consecutive_no_change > 5:
                        self._current_poll_ms = min(
                            self._current_poll_ms + 2000, IDLE_POLL_MS,
                        )
            except Exception as e:
                print(f"[DataWorker] fetch error: {e}")
                traceback.print_exc()

    def _fetch_main(self) -> bool:
        sym = self.state.symbol
        iv = self.state.interval

        # TR-bar interval (e.g. "44x26") takes precedence over time-based parsing
        # since the strategy emits TR bars to the `trendreversal:` stream during
        # backtest. parse_tr_interval returns (trend, reversal) or None.
        tr_parsed = _rs.parse_tr_interval(iv)
        if tr_parsed and _rs.available():
            tt, tr = tr_parsed
            df_c = _rs.tr_bar_df(sym, tt, tr)
        else:
            parsed = _rs.parse_interval(iv)
            if parsed and _rs.available():
                step, agg = parsed
                df_c = _rs.bar_df(sym, step, agg)
            else:
                df_c = pd.DataFrame()

        n_c = len(df_c) if df_c is not None and not df_c.empty else 0
        new_max_ts = df_c["ts"].max() if n_c > 0 else None

        changed = (n_c != self._last_candle_count or new_max_ts != self._last_candle_max_ts)
        self._last_candle_count = n_c
        self._last_candle_max_ts = new_max_ts

        self.data_ready.emit({
            "candles": df_c,
            "candles_changed": changed,
            "signals": pd.DataFrame(),
            "trades": pd.DataFrame(),
            "completed_trades": pd.DataFrame(),
            "summary": pd.DataFrame(),
            "equity_curve": pd.DataFrame(),
        })
        return changed

    def stop(self):
        self.running = False
        self._wakeup.set()
        self.wait(3000)
