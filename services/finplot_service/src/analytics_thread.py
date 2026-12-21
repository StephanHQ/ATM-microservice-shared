"""
analytics_thread.py — Background analytics via MULTIPROCESSING.

Tab index mapping (must match strategy_panel.py tab order):
  0 = Overview (equity curve, loss streaks, KPI cards, NEW stats)
  1 = Trades table (handled on main thread — just a table fill)
  2 = Labels (per_label_stats)
  3 = Time-of-Day
  4 = MFE/MAE + Holding Time
  5 = Zone Re-Entry
  6 = TP Decomposition + Per-Label Loss Streaks

REFACTOR (2025-04-16): Accepts pre-computed summary + equity curve from
the backtester's DB tables. Uses them when available instead of
recomputing from trade legs. Falls back to full computation when empty.

POLARS MIGRATION: stats.py now uses polars internally.
  Subprocess receives pickled pandas DataFrames (from data.py),
  stats.py converts to polars at the boundary.
"""
import os
import pickle
import threading
import time
import traceback
from concurrent.futures import ProcessPoolExecutor, Future
from typing import Any, Dict, Optional, Tuple

import pandas as pd
from PyQt6.QtCore import QThread, pyqtSignal

# ══════════════════════════════════════════════════════════════════
# MODULE-LEVEL FUNCTION — runs in the WORKER PROCESS
# ══════════════════════════════════════════════════════════════════

def _compute_in_process(
    trades_pkl: bytes,
    ct_pkl: bytes,
    candles_pkl: bytes,
    summary_pkl: bytes,
    equity_pkl: bytes,
    initial_equity: float,
    visible_tab: int,
    trades_fingerprint: tuple,
    prev_fingerprint: Optional[tuple],
) -> Dict[str, Any]:
    from common.stats import (
        equity_from_trades,
        trade_level_stats,
        per_label_stats,
        compute_loss_streaks,
        time_of_day_stats,
        holding_time_stats,
        mfe_mae_percentiles,
        zone_reentry_stats,
        per_label_loss_streaks,
        tp_decomposition,
        # NEW
        price_range_stats,
        profile_win_rates,
        r_multiple_stats,
        entry_to_mfe_timing,
    )
    import pandas as _pd

    trades = pickle.loads(trades_pkl) if trades_pkl else _pd.DataFrame()
    ct = pickle.loads(ct_pkl) if ct_pkl else _pd.DataFrame()
    candles = pickle.loads(candles_pkl) if candles_pkl else _pd.DataFrame()
    summary_df = pickle.loads(summary_pkl) if summary_pkl else _pd.DataFrame()
    equity_db = pickle.loads(equity_pkl) if equity_pkl else _pd.DataFrame()

    results: Dict[str, Any] = {"_tab": visible_tab}

    if trades.empty and ct.empty:
        return results

    # ── Convert summary DataFrame row to dict for fast path ──
    summary_row = None
    if not summary_df.empty:
        summary_row = summary_df.iloc[0].to_dict()

    # Always compute top-level stats (uses summary fast path if available)
    results["stats"] = trade_level_stats(
        trades, completed_trades=ct, summary_row=summary_row,
    )

    if visible_tab == 0:
        # ── Equity curve: prefer DB-stored curve from backtester ──
        if not equity_db.empty and "equity" in equity_db.columns and len(equity_db) > 1:
            results["equity"] = equity_db
        else:
            # Fallback: reconstruct from trade legs
            start_ts = None
            if not trades.empty and "ts" in trades.columns:
                start_ts = _pd.to_datetime(trades["ts"]).min()
            results["equity"] = equity_from_trades(
                trades,
                initial_equity=initial_equity,
                start_ts=start_ts,
                end_ts=_pd.Timestamp.now(tz="UTC"),
            )

        results["streaks"] = compute_loss_streaks(trades)

        # ── Additional context stats ──
        if not candles.empty:
            results["price_range"] = price_range_stats(candles)

        if not ct.empty:
            results["profile_wr"] = profile_win_rates(ct)
            results["r_multiple"] = r_multiple_stats(ct)
            results["mfe_timing"] = entry_to_mfe_timing(ct)

    elif visible_tab == 1:
        pass  # Trades table handled on main thread

    elif visible_tab == 2:
        results["label_stats"] = per_label_stats(trades, completed_trades=ct)

    elif visible_tab == 3:
        results["time_of_day"] = time_of_day_stats(trades)

    elif visible_tab == 4:
        if not ct.empty:
            results["mfe_mae"] = mfe_mae_percentiles(ct)
            results["holding_time"] = holding_time_stats(ct)

    elif visible_tab == 5:
        results["zone_reentry"] = zone_reentry_stats(trades)

    elif visible_tab == 6:
        # TP decomposition: pass completed_trades for fast path
        results["tp_decomposition"] = tp_decomposition(trades, completed_trades=ct)
        results["label_streaks"] = per_label_loss_streaks(trades)

    return results

# ══════════════════════════════════════════════════════════════════
# Process pool initializer
# ══════════════════════════════════════════════════════════════════

def _init_worker():
    import sys
    from pathlib import Path
    parent = str(Path(__file__).parent.parent)
    if parent not in sys.path:
        sys.path.insert(0, parent)

class AnalyticsWorker(QThread):
    results_ready = pyqtSignal(int, dict)

    _POLL_MS = 500

    def __init__(self, parent=None):
        super().__init__(parent)
        self._lock = threading.Lock()
        self._pending: Optional[Dict[str, Any]] = None
        self._request_counter = 0
        self._wakeup = threading.Event()
        self.running = True
        self._last_trades_fingerprint: Optional[tuple] = None
        self._pool: Optional[ProcessPoolExecutor] = None

    def _ensure_pool(self):
        if self._pool is None:
            self._pool = ProcessPoolExecutor(max_workers=1, initializer=_init_worker)

    def submit(
        self,
        trades: pd.DataFrame,
        completed_trades: pd.DataFrame,
        candles: pd.DataFrame,
        signals: pd.DataFrame,
        initial_equity: float,
        visible_tab: int,
        summary: pd.DataFrame = None,
        equity_curve: pd.DataFrame = None,
    ):
        fp = self._trades_fingerprint(trades)
        trades_pkl = pickle.dumps(trades) if trades is not None and not trades.empty else b""
        ct_pkl = pickle.dumps(completed_trades) if completed_trades is not None and not completed_trades.empty else b""
        candles_pkl = pickle.dumps(candles) if candles is not None and not candles.empty else b""
        summary_pkl = pickle.dumps(summary) if summary is not None and not summary.empty else b""
        equity_pkl = pickle.dumps(equity_curve) if equity_curve is not None and not equity_curve.empty else b""

        with self._lock:
            self._request_counter += 1
            self._pending = {
                "trades_pkl": trades_pkl,
                "ct_pkl": ct_pkl,
                "candles_pkl": candles_pkl,
                "summary_pkl": summary_pkl,
                "equity_pkl": equity_pkl,
                "initial_equity": initial_equity,
                "visible_tab": visible_tab,
                "request_id": self._request_counter,
                "fingerprint": fp,
                "prev_fingerprint": self._last_trades_fingerprint,
            }
            self._last_trades_fingerprint = fp
        self._wakeup.set()

    @staticmethod
    def _trades_fingerprint(trades: pd.DataFrame) -> tuple:
        if trades is None or trades.empty: return (0,)
        n = len(trades)
        try: max_ts = str(trades["ts"].max())
        except: max_ts = ""
        try: last_pnl = float(trades["realized_pnl"].iloc[-1])
        except: last_pnl = 0.0
        return (n, max_ts, last_pnl)

    def stop(self):
        self.running = False
        self._wakeup.set()
        if self._pool is not None:
            self._pool.shutdown(wait=False, cancel_futures=True)
            self._pool = None
        self.wait(5000)

    def run(self):
        self._ensure_pool()
        while self.running:
            self._wakeup.wait(timeout=self._POLL_MS / 1000.0)
            self._wakeup.clear()
            if not self.running: break

            with self._lock:
                req = self._pending
                self._pending = None
            if req is None: continue

            t0 = time.monotonic()
            request_id = req["request_id"]

            try:
                future: Future = self._pool.submit(
                    _compute_in_process,
                    trades_pkl=req["trades_pkl"],
                    ct_pkl=req["ct_pkl"],
                    candles_pkl=req["candles_pkl"],
                    summary_pkl=req["summary_pkl"],
                    equity_pkl=req["equity_pkl"],
                    initial_equity=req["initial_equity"],
                    visible_tab=req["visible_tab"],
                    trades_fingerprint=req["fingerprint"],
                    prev_fingerprint=req["prev_fingerprint"],
                )
                results = future.result(timeout=30.0)
            except Exception as e:
                print(f"[AnalyticsWorker] process error: {e}")
                traceback.print_exc()
                continue

            elapsed_ms = (time.monotonic() - t0) * 1000

            with self._lock:
                if self._pending is not None:
                    print(f"[AnalyticsWorker] discarding stale result "
                          f"(req#{request_id}, {elapsed_ms:.0f}ms) — newer pending")
                    continue

            results["_elapsed_ms"] = elapsed_ms
            self.results_ready.emit(request_id, results)

            if elapsed_ms > 50:
                print(f"[AnalyticsWorker] req#{request_id} tab={req['visible_tab']} "
                      f"took {elapsed_ms:.0f}ms (in subprocess)")