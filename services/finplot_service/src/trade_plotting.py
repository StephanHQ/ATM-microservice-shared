"""
trade_plotting.py — Trade lifecycle visualization overlays.

Change 5: ONE ScatterPlotItem for all markers (entries + exits) with
per-point style arrays and viewport pre-filtering. 10k→~500 visible
markers per paint cycle.

Change 7: Trade brackets (SL/TP lines, entry→exit diagonals) rendered
via QPicture — stable (closed trades, built once per new closure) and
active (open trade, rebuilt each cycle) split into two QPictures merged
into one _PictureItem per repaint.

QPen/QBrush instances are cached and reused — SymbolAtlas is
identity-keyed, so new instances with same color = two atlas entries.
"""

import os
import numpy as np
import pandas as pd
import pyqtgraph as pg
from PyQt6.QtCore import Qt, QPointF, QTimer
from PyQt6.QtGui import QPainter, QPicture
from typing import Any, Dict, List, Optional, Tuple

# FINPLOT_VERBOSE=1 keeps the chatty per-poll diagnostic prints. Gated
# because Cocoa flushes stdout synchronously and the prints show up as lag.
_VERBOSE = bool(int(os.environ.get("FINPLOT_VERBOSE", "0") or "0"))
def _vprint(*a, **kw):
    if _VERBOSE: print(*a, **kw)

# ── Color scheme ──────────────────────────────────────────────────────
ENTRY_LONG_COLOR  = "#2AAE67"
ENTRY_SHORT_COLOR = "#D64B4B"
ENTRY_FILL_COLOR  = "#FFFFFF"
EXIT_TP_COLOR     = "#26d07c"
EXIT_SL_COLOR     = "#ef4a4a"
EXIT_OTHER_COLOR  = "#FF9800"
WIN_DIAGONAL      = "#2AAE6780"
LOSS_DIAGONAL     = "#D64B4B80"
SL_LINE_COLOR     = "#ef4a4a60"
TP_LINE_COLOR     = "#26d07c60"

# ── Z-value hierarchy ─────────────────────────────────────────────────
Z_DIAGONAL = 5
Z_BRACKET  = 5
Z_SCATTER  = 10


# ══════════════════════════════════════════════════════════════════════
# QPicture GraphicsObject (shared with plotting.py pattern)
# ══════════════════════════════════════════════════════════════════════

class _QPictureItem(pg.GraphicsObject):
    """Minimal GraphicsObject that paints a QPicture. Zero Python per-element paint."""
    def __init__(self):
        super().__init__()
        self._picture = QPicture()
        self._rect = pg.QtCore.QRectF()

    def set_picture(self, picture: QPicture):
        self.prepareGeometryChange()
        self._picture = picture
        self._rect = pg.QtCore.QRectF(picture.boundingRect())
        self.update()

    def boundingRect(self):
        return self._rect

    def paint(self, p, *_):
        p.drawPicture(0, 0, self._picture)


# ══════════════════════════════════════════════════════════════════════
# Coordinate helpers
# ══════════════════════════════════════════════════════════════════════

def _ts_to_x(ts_val: Any, candle_ns: np.ndarray, n_candles: int) -> float:
    try:
        ns = pd.Timestamp(ts_val).value
    except Exception:
        return 0.0
    idx = int(np.searchsorted(candle_ns, ns, side="right")) - 1
    return float(max(0, min(idx, n_candles - 1)))


def _ts_series_to_x(ts_series: pd.Series, candle_ns: np.ndarray, n_candles: int) -> np.ndarray:
    try:
        converted = pd.to_datetime(ts_series, utc=True, errors="coerce")
        if converted.dt.tz is not None:
            converted = converted.dt.tz_localize(None)
        ns_arr = converted.values.astype("datetime64[ns]").astype(np.int64)
    except Exception:
        try:
            ns_arr = pd.to_datetime(ts_series, errors="coerce").values.astype("datetime64[ns]").astype(np.int64)
        except Exception:
            return np.zeros(len(ts_series), dtype=np.float64)

    indices = np.searchsorted(candle_ns, ns_arr, side="right") - 1
    return np.clip(indices, 0, max(n_candles - 1, 0)).astype(np.float64)


# ══════════════════════════════════════════════════════════════════════
# TradeOverlayRenderer
# ══════════════════════════════════════════════════════════════════════

class TradeOverlayRenderer:

    def __init__(self, ax_viewbox):
        self.vb = ax_viewbox

        # Change 5: ONE scatter item for ALL markers
        self._scatter = pg.ScatterPlotItem(pxMode=True)
        self._scatter.setZValue(Z_SCATTER)
        self.vb.addItem(self._scatter, ignoreBounds=True)

        # Change 7: QPicture bracket rendering
        self._bracket_item = _QPictureItem()
        self._bracket_item.setZValue(Z_DIAGONAL)
        self.vb.addItem(self._bracket_item, ignoreBounds=True)

        # Cached QPen/QBrush — SymbolAtlas is identity-keyed, MUST reuse instances
        self._pen_cache = {
            'long_entry':  pg.mkPen(ENTRY_LONG_COLOR,  width=1.5),
            'short_entry': pg.mkPen(ENTRY_SHORT_COLOR, width=1.5),
            'exit_tp':     pg.mkPen(None),
            'exit_sl':     pg.mkPen(None),
            'exit_other':  pg.mkPen(None),
        }
        self._brush_cache = {
            'long_entry':  pg.mkBrush(ENTRY_FILL_COLOR),
            'short_entry': pg.mkBrush(ENTRY_FILL_COLOR),
            'exit_tp':     pg.mkBrush(EXIT_TP_COLOR),
            'exit_sl':     pg.mkBrush(EXIT_SL_COLOR),
            'exit_other':  pg.mkBrush(EXIT_OTHER_COLOR),
        }
        self._pen_win    = pg.mkPen(color=WIN_DIAGONAL,   width=1, style=Qt.PenStyle.SolidLine)
        self._pen_loss   = pg.mkPen(color=LOSS_DIAGONAL,  width=1, style=Qt.PenStyle.SolidLine)
        self._pen_sl     = pg.mkPen(color=SL_LINE_COLOR,  width=1, style=Qt.PenStyle.DashLine)
        self._pen_tp     = pg.mkPen(color=TP_LINE_COLOR,  width=1, style=Qt.PenStyle.DashLine)

        # Full marker arrays (rebuilt when trades fingerprint changes)
        self._full_x       = np.array([], dtype=np.float64)
        self._full_y       = np.array([], dtype=np.float64)
        self._full_symbols = np.array([], dtype=object)
        self._full_pens    = np.array([], dtype=object)
        self._full_brushes = np.array([], dtype=object)
        self._full_sizes   = np.array([], dtype=np.float64)

        # Hover query data
        self._entry_data: List[Tuple[float, float, str, str]] = []
        self._entry_xs: Optional[np.ndarray] = None
        self._entry_ys: Optional[np.ndarray] = None

        # Fingerprints
        self._last_trades_fp: Optional[tuple] = None

        # Stable bracket QPicture (closed trades, rebuilt only on new closures)
        self._stable_rt_ids: set = set()
        self._stable_picture: QPicture = QPicture()
        self._stable_dirty: bool = True

        # Visibility state
        self._last_visibility: Optional[tuple] = None

        # Debounced viewport re-filter — direct connection caused cascade:
        # sigXRangeChanged → setData → informViewBoundsChanged → ...
        self._marker_timer = QTimer()
        self._marker_timer.setSingleShot(True)
        self._marker_timer.setInterval(250)
        self._marker_timer.timeout.connect(self._push_visible_markers)
        self._last_pushed_range = None
        self.vb.sigXRangeChanged.connect(self._on_range_changed)

    # ── Debounced range handler ───────────────────────────────────────

    def _on_range_changed(self, *_args):
        """Coalesce rapid sigXRangeChanged into one marker push."""
        if not self._marker_timer.isActive():
            self._marker_timer.start()

    # ── Public API ────────────────────────────────────────────────────

    def update(
        self,
        trades_df: Optional[pd.DataFrame],
        completed_trades_df: Optional[pd.DataFrame],
        signals_df: Optional[pd.DataFrame],
        candle_ns: np.ndarray,
        n_candles: int,
    ) -> None:
        if n_candles == 0 or candle_ns is None or len(candle_ns) == 0:
            self.clear_all()
            return

        fp = self._compute_fingerprint(trades_df, signals_df)
        if fp == self._last_trades_fp:
            return
        self._last_trades_fp = fp

        self._rebuild_full_marker_arrays(trades_df, signals_df, candle_ns, n_candles)
        self._rebuild_brackets(trades_df, signals_df, candle_ns, n_candles)
        self._last_pushed_range = None  # Force fresh push after data rebuild
        self._push_visible_markers()

    def set_visibility(
        self,
        show_entries: bool = True,
        show_tp_sl: bool = True,
        show_trades: bool = True,
    ) -> None:
        new_vis = (show_entries, show_tp_sl, show_trades)
        if new_vis == self._last_visibility:
            return
        self._last_visibility = new_vis
        self._scatter.setVisible(show_entries)
        self._bracket_item.setVisible(show_trades or show_tp_sl)

    def clear_all(self) -> None:
        self._marker_timer.stop()
        self._last_pushed_range = None
        self._scatter.setData([], [])
        self._bracket_item.set_picture(QPicture())
        self._full_x = np.array([], dtype=np.float64)
        self._full_y = np.array([], dtype=np.float64)
        self._full_symbols = np.array([], dtype=object)
        self._full_pens    = np.array([], dtype=object)
        self._full_brushes = np.array([], dtype=object)
        self._full_sizes   = np.array([], dtype=np.float64)
        self._entry_data.clear()
        self._entry_xs = None
        self._entry_ys = None
        self._last_trades_fp = None
        self._stable_rt_ids.clear()
        self._stable_picture = QPicture()
        self._stable_dirty = True

    # ── Hover query ───────────────────────────────────────────────────

    def get_nearest_entry(
        self,
        x: float,
        y: float,
        x_tolerance: float = 3.0,
    ) -> str:
        if not self._entry_data or self._entry_xs is None:
            return ""
        x_dist = np.abs(self._entry_xs - x)
        within = x_dist <= x_tolerance
        if not within.any():
            return ""
        candidates = np.where(within)[0]
        y_dist = np.abs(self._entry_ys[candidates] - y)
        best_idx = candidates[int(np.argmin(y_dist))]
        _, price, label, side = self._entry_data[best_idx]
        arrow = "▲" if side == "long" else "▼"
        return f"{arrow} {label} @ {price:,.2f}"

    # ── Fingerprint ───────────────────────────────────────────────────

    @staticmethod
    def _compute_fingerprint(trades_df, signals_df=None):
        n_t = 0 if trades_df is None or trades_df.empty else len(trades_df)
        n_s = 0 if signals_df is None or signals_df.empty else len(signals_df)
        try:
            max_ts = str(trades_df["ts"].iloc[-1]) if n_t else ""
        except Exception:
            max_ts = ""
        return (n_t, n_s, max_ts)

    # ── Change 5: build full marker arrays ───────────────────────────

    def _rebuild_full_marker_arrays(
        self,
        trades_df: Optional[pd.DataFrame],
        signals_df: Optional[pd.DataFrame],
        candle_ns: np.ndarray,
        n_candles: int,
    ) -> None:
        self._entry_data.clear()

        all_x, all_y = [], []
        all_symbols, all_pens, all_brushes, all_sizes = [], [], [], []

        # ── 1. Flat-side signals (divergence markers etc.) ──────────────
        if signals_df is not None and not signals_df.empty:
            sig = signals_df.copy()
            flat_mask = sig.get("side", pd.Series(dtype=str)).fillna("").str.lower() == "flat"
            flat_sigs = sig[flat_mask]
            if not flat_sigs.empty:
                sx = _ts_series_to_x(flat_sigs["ts"], candle_ns, n_candles)
                sy = pd.to_numeric(flat_sigs["price"], errors="coerce").values.astype(np.float64)
                labels = flat_sigs.get("signal_label", pd.Series(dtype=str)).fillna("").values
                valid = ~np.isnan(sy) & (sy > 0)
                for i in np.where(valid)[0]:
                    lbl = str(labels[i])
                    is_bear = "bear_div" in lbl.lower()
                    color = "#FF5252" if is_bear else "#69F0AE"
                    all_x.append(sx[i])
                    all_y.append(sy[i])
                    all_symbols.append("d")
                    all_pens.append(pg.mkPen(None))
                    all_brushes.append(pg.mkBrush(color))
                    all_sizes.append(10.0)

        # ── 2. Trade markers (entries / exits) ───────────────────────────
        if trades_df is not None and not trades_df.empty:
            df = trades_df.copy()
            for col in ("reason", "signal", "side", "price", "ts", "signal_label"):
                if col not in df.columns:
                    df[col] = ""

            x_arr = _ts_series_to_x(df["ts"], candle_ns, n_candles)
            y_arr = pd.to_numeric(df["price"], errors="coerce").values.astype(np.float64)

            reason_lower = df["reason"].fillna("").str.strip().str.lower()
            signal_lower = df["signal"].fillna("").str.lower()
            side_lower   = df["side"].fillna("").str.lower()

            valid    = ~np.isnan(y_arr) & (y_arr > 0)
            is_entry = reason_lower.isin(["enter", "entry"]).values & valid
            is_exit  = ~is_entry & valid
            is_long  = side_lower.str.contains("long|buy",   regex=True, na=False).values
            is_short = side_lower.str.contains("short|sell", regex=True, na=False).values
            is_tp    = signal_lower.str.contains("_exit_tp|exit_tp|take_profit", regex=True, na=False).values
            is_sl    = signal_lower.str.contains("stop_loss|_exit_sl|exit_sl",   regex=True, na=False).values

            long_mask  = is_entry & is_long
            short_mask = is_entry & is_short
            tp_mask    = is_exit & is_tp
            sl_mask    = is_exit & is_sl
            other_mask = is_exit & ~is_tp & ~is_sl

            n = len(df)
            symbols = np.empty(n, dtype=object)
            pens    = np.empty(n, dtype=object)
            brushes = np.empty(n, dtype=object)
            sizes   = np.full(n, 9.0, dtype=np.float64)

            symbols[long_mask]  = 't1'; pens[long_mask]  = self._pen_cache['long_entry'];  brushes[long_mask]  = self._brush_cache['long_entry'];  sizes[long_mask]  = 16.0
            symbols[short_mask] = 't';  pens[short_mask] = self._pen_cache['short_entry']; brushes[short_mask] = self._brush_cache['short_entry']; sizes[short_mask] = 16.0
            symbols[tp_mask]    = 'o';  pens[tp_mask]    = self._pen_cache['exit_tp'];     brushes[tp_mask]    = self._brush_cache['exit_tp'];     sizes[tp_mask]    = 12.0
            symbols[sl_mask]    = 'x';  pens[sl_mask]    = self._pen_cache['exit_sl'];     brushes[sl_mask]    = self._brush_cache['exit_sl'];     sizes[sl_mask]    = 12.0
            symbols[other_mask] = 'd';  pens[other_mask] = self._pen_cache['exit_other'];  brushes[other_mask] = self._brush_cache['exit_other'];  sizes[other_mask] = 11.0

            active = long_mask | short_mask | tp_mask | sl_mask | other_mask
            _vprint(f"[TradeOverlay] trades df rows={n} valid={int(valid.sum())} "
                  f"entry={int(is_entry.sum())} exit={int(is_exit.sum())} "
                  f"long={int(long_mask.sum())} short={int(short_mask.sum())} "
                  f"tp={int(tp_mask.sum())} sl={int(sl_mask.sum())} active={int(active.sum())}")
            all_x.extend(x_arr[active].tolist())
            all_y.extend(y_arr[active].tolist())
            all_symbols.extend(symbols[active].tolist())
            all_pens.extend(pens[active].tolist())
            all_brushes.extend(brushes[active].tolist())
            all_sizes.extend(sizes[active].tolist())

            # Hover entry data
            entry_mask = is_entry & (long_mask | short_mask)
            if entry_mask.any():
                labels    = df["signal_label"].fillna("").values
                sides_raw = np.where(is_long, "long", "short")
                for i in np.where(entry_mask)[0]:
                    raw = str(labels[i])
                    short_lbl = raw.split(" | ")[-1][:20] if " | " in raw else raw[:20]
                    if short_lbl:
                        self._entry_data.append((float(x_arr[i]), float(y_arr[i]), short_lbl, sides_raw[i]))

        self._full_x       = np.array(all_x,       dtype=np.float64)
        self._full_y       = np.array(all_y,       dtype=np.float64)
        self._full_symbols = np.array(all_symbols,  dtype=object)
        self._full_pens    = np.array(all_pens,     dtype=object)
        self._full_brushes = np.array(all_brushes,  dtype=object)
        self._full_sizes   = np.array(all_sizes,    dtype=np.float64)

        if self._entry_data:
            self._entry_xs = np.array([e[0] for e in self._entry_data], dtype=np.float64)
            self._entry_ys = np.array([e[1] for e in self._entry_data], dtype=np.float64)
        else:
            self._entry_xs = None
            self._entry_ys = None

    def _push_visible_markers(self):
        """Filter to viewport and push to the single ScatterPlotItem."""
        if len(self._full_x) == 0:
            self._scatter.setData([], [])
            return

        try:
            xr = self.vb.viewRange()[0]
        except Exception:
            return

        current_range = (round(xr[0], 1), round(xr[1], 1))
        if current_range == self._last_pushed_range:
            return
        self._last_pushed_range = current_range

        # Viewport pre-filter disabled for small marker counts (typical
        # backtest has <500 markers per strategy on the visible window —
        # cheaper to push all than to recompute the mask on every pan tick,
        # and avoids the pitfall where the chart's default viewport zoom
        # to the last 200 candles makes the filter drop all earlier markers).
        mask = np.ones(len(self._full_x), dtype=bool) if len(self._full_x) <= 2000 \
               else ((self._full_x >= xr[0] - 50) & (self._full_x <= xr[1] + 50))

        if not mask.any():
            self._scatter.setData([], [])
            return

        self._scatter.setData(
            x=self._full_x[mask],
            y=self._full_y[mask],
            symbol=list(self._full_symbols[mask]),
            pen=list(self._full_pens[mask]),
            brush=list(self._full_brushes[mask]),
            size=list(self._full_sizes[mask]),
        )

    # ── Change 7: QPicture brackets ──────────────────────────────────

    def _rebuild_brackets(
        self,
        trades_df: Optional[pd.DataFrame],
        signals_df: Optional[pd.DataFrame],
        candle_ns: np.ndarray,
        n_candles: int,
    ) -> None:
        if trades_df is None or trades_df.empty:
            self._bracket_item.set_picture(QPicture())
            return

        df = trades_df.copy()
        for col in ("reason", "signal", "side", "price", "ts",
                    "realized_pnl", "signal_label", "round_trip_id"):
            if col not in df.columns:
                df[col] = "" if col in ("reason", "signal", "side", "signal_label") else np.nan

        entry_mask = df["reason"].fillna("").str.strip().str.lower().isin(["enter", "entry"])

        # Build sl/tp lookup
        sl_tp_map: Dict[int, Tuple[float, float]] = {}
        if signals_df is not None and not signals_df.empty:
            sig = signals_df.copy()
            if "sl" in sig.columns:
                sig["_sl"] = pd.to_numeric(sig["sl"], errors="coerce").fillna(0)
                sig["_tp"] = pd.to_numeric(sig.get("tp", 0), errors="coerce").fillna(0)
                sig = sig[sig["_sl"] > 0].copy()
                if not sig.empty:
                    sig["_ts"] = pd.to_datetime(sig["ts"], utc=True, errors="coerce")
                    if sig["_ts"].dt.tz is not None:
                        sig["_ts"] = sig["_ts"].dt.tz_localize(None)
                    sig = sig.sort_values("_ts")
                    for _, r in sig.iterrows():
                        sl_tp_map[r["_ts"].value] = (float(r["_sl"]), float(r["_tp"]))

        # Classify round trips
        closed_rt_ids: set = set()
        open_rt_id = None
        rt_data: Dict[Any, Dict] = {}

        for rt_id, group in df.groupby("round_trip_id", sort=False):
            idx       = group.index
            ent_flags = entry_mask.reindex(idx, fill_value=False)
            entries   = group[ent_flags]
            exits     = group[~ent_flags]
            if entries.empty:
                continue
            entry_row = entries.iloc[0]
            try:
                entry_p = float(entry_row["price"])
            except (ValueError, TypeError):
                continue
            if entry_p <= 0 or np.isnan(entry_p):
                continue

            entry_x = _ts_to_x(entry_row["ts"], candle_ns, n_candles)

            # SL/TP lookup
            sl_price, tp_price = 0.0, 0.0
            if sl_tp_map:
                try:
                    entry_ns = pd.Timestamp(entry_row["ts"]).value
                except Exception:
                    entry_ns = None
                if entry_ns is not None:
                    if entry_ns in sl_tp_map:
                        sl_price, tp_price = sl_tp_map[entry_ns]
                    else:
                        best_dist = 60_000_000_000
                        for k, (s, t) in sl_tp_map.items():
                            d = abs(k - entry_ns)
                            if d < best_dist:
                                best_dist = d
                                sl_price, tp_price = s, t

            rt_data[rt_id] = {
                "entry_x": entry_x, "entry_p": entry_p,
                "sl": sl_price, "tp": tp_price,
                "exits": exits,
            }

            if exits.empty:
                open_rt_id = rt_id
            else:
                closed_rt_ids.add(rt_id)

        # Rebuild stable QPicture if new closures
        new_closures = closed_rt_ids - self._stable_rt_ids
        if new_closures or self._stable_dirty:
            self._stable_rt_ids = closed_rt_ids.copy()
            stable_pic = QPicture()
            sp = QPainter(stable_pic)
            for rt_id in closed_rt_ids:
                d = rt_data.get(rt_id)
                if d is None:
                    continue
                self._draw_bracket(sp, d, candle_ns, n_candles, is_open=False)
            sp.end()
            self._stable_picture = stable_pic
            self._stable_dirty = False

        # Active QPicture (open trade)
        active_pic = QPicture()
        if open_rt_id is not None:
            d = rt_data.get(open_rt_id)
            if d is not None:
                ap = QPainter(active_pic)
                self._draw_bracket(ap, d, candle_ns, n_candles, is_open=True)
                ap.end()

        # Merge stable + active
        merged = QPicture()
        mp = QPainter(merged)
        mp.drawPicture(0, 0, self._stable_picture)
        mp.drawPicture(0, 0, active_pic)
        mp.end()
        self._bracket_item.set_picture(merged)

    def _draw_bracket(
        self,
        painter: QPainter,
        d: Dict,
        candle_ns: np.ndarray,
        n_candles: int,
        is_open: bool,
    ) -> None:
        entry_x = d["entry_x"]
        entry_p = d["entry_p"]
        sl      = d["sl"]
        tp      = d["tp"]
        exits   = d["exits"]
        last_x  = float(n_candles - 1)

        if is_open:
            final_x = last_x
            if sl > 0:
                painter.setPen(self._pen_sl)
                painter.drawLine(QPointF(entry_x, sl), QPointF(final_x, sl))
            if tp > 0:
                painter.setPen(self._pen_tp)
                painter.drawLine(QPointF(entry_x, tp), QPointF(final_x, tp))
            return

        exit_sorted = exits.sort_values("ts")
        final_x = _ts_to_x(exit_sorted.iloc[-1]["ts"], candle_ns, n_candles)
        if final_x <= entry_x:
            final_x = entry_x + 0.5

        if sl > 0:
            painter.setPen(self._pen_sl)
            painter.drawLine(QPointF(entry_x, sl), QPointF(final_x, sl))
        if tp > 0:
            painter.setPen(self._pen_tp)
            painter.drawLine(QPointF(entry_x, tp), QPointF(final_x, tp))

        for _, exit_row in exit_sorted.iterrows():
            try:
                exit_p = float(exit_row["price"])
                pnl    = float(exit_row.get("realized_pnl", 0) or 0)
            except (ValueError, TypeError):
                continue
            if exit_p <= 0 or np.isnan(exit_p):
                continue
            ex_x = _ts_to_x(exit_row["ts"], candle_ns, n_candles)
            if ex_x <= entry_x:
                ex_x = entry_x + 0.5
            pen = self._pen_win if pnl >= 0 else self._pen_loss
            painter.setPen(pen)
            painter.drawLine(QPointF(entry_x, entry_p), QPointF(ex_x, exit_p))
