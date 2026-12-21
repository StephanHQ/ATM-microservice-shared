"""
Finplot chart widget — candlesticks, volume, overlays, levels, trade markers.

ARCHITECTURE (v2 — y-axis fix):
  Finplot owns candles + volume ONLY. All overlays use raw pyqtgraph
  with ignoreBounds=True. This keeps scale_cols clean (OHLC only) so
  finplot's native update_y_zoom() computes the correct y-range.

  Trade lifecycle overlays → TradeOverlayRenderer (scatter + batched lines).
  Entry label hover → mouse move on scene queries TradeOverlayRenderer,
  emits hover_entry_changed(str) for the status bar.

  NEVER use fplt.labels()/fplt.plot() on the price axis.
"""
import sys, os, datetime, traceback
from pathlib import Path
sys.path.insert(0, str(Path(__file__).parent.parent))

import finplot as fplt
import pyqtgraph as pg
import pandas as pd
import numpy as np
from PyQt6.QtWidgets import (
    QWidget, QVBoxLayout, QHBoxLayout, QPushButton, QFileDialog, QLabel,
)
from PyQt6.QtCore import Qt, QTimer, pyqtSignal
from PyQt6.QtGui import QFont
from typing import Any, Dict, List, Optional, Set, Tuple

from common.indicators import get_indicator_descriptor, get_level_render_spec, get_level_style_for_timeframe
from plotting import BatchedLevelRenderer, prepare_level_data
from trade_plotting import TradeOverlayRenderer
from zone_plotting import ZoneOverlayRenderer, _ts_series_to_x
from fib_zigzag import (compute_fib_zigzag_signals_multi, compute_divergence_pivots_multi,
                        compute_fib50_sr_signals_multi, FIB_LO_PCT, FIB_HI_PCT)
import profiles

# ── PERF: enable faster QPainterPath generation ─────────────────
pg.setConfigOption('enableExperimental', True)
# ── PERF: cap mouse event rate; disable OpenGL (no GPU in container) ─
pg.setConfigOptions(mouseRateLimit=20, useOpenGL=False)

UP     = "#2AAE67"
DOWN   = "#D64B4B"
BG     = "#0E1117"
TEXT   = "#D9D9D9"

fplt.foreground = TEXT; fplt.background = BG
fplt.odd_plot_background = "#12161e"
fplt.cross_hair_color    = "#ffffff40"
fplt.draw_line_color     = "#ffffff60"
fplt.candle_bull_color = fplt.candle_bull_body_color = UP
fplt.candle_bear_color = fplt.candle_bear_body_color = DOWN
fplt.volume_bull_color = UP + "80"
fplt.volume_bear_color = DOWN + "80"

fplt.display_timezone = datetime.timezone.utc

PALETTE = [
    "#FFEB3B","#00BCD4","#FF9800","#9C27B0","#4CAF50",
    "#F44336","#03A9F4","#E91E63","#8BC34A","#FF5722",
]

Z_OVERLAY_PG   = 5
STEP_OVERLAY_IDS = frozenset({"fib_levels", "prev_day_levels"})

# ──────────────────────────────────────────────────────────────────────
_seq_label_state: Dict[str, Any] = {"active": False, "map": {}, "count": 0}
_orig_epoch2local = getattr(fplt, '_epoch2local', None)

# Set FINPLOT_VERBOSE=1 to keep the chatty per-poll diagnostic prints.
# By default they are suppressed — printing to a Mac terminal on every Redis
# tick is expensive (Cocoa flushes synchronously) and shows up as chart lag.
_VERBOSE = bool(int(os.environ.get("FINPLOT_VERBOSE", "0") or "0"))
def _vprint(*a, **kw):
    if _VERBOSE: print(*a, **kw, flush=True)


def _df_fingerprint(df) -> tuple:
    """Cheap identity fingerprint for a DataFrame — (len, last_ts) tuple.
    Used to detect whether the three indicator-update signal paths
    (precomputed / Redis live / pivots) are passing genuinely new data
    or just re-emitting the same payload."""
    if df is None: return (0, None)
    try:
        n = len(df)
        if n == 0: return (0, None)
        last_ts = None
        if "ts" in df.columns:
            try: last_ts = df["ts"].iloc[-1]
            except Exception: pass
        return (int(n), str(last_ts))
    except Exception:
        return (-1, None)


def _patched_epoch2local(t):
    st = _seq_label_state
    if st["active"] and isinstance(t, (int, float)) and t < 1_000_000:
        idx = max(0, min(int(round(t)), st["count"] - 1))
        ts = st["map"].get(idx)
        if ts is not None:
            try: return pd.Timestamp(ts).strftime('%Y-%m-%d %H:%M:%S')
            except: pass
        return str(idx)
    if _orig_epoch2local is not None: return _orig_epoch2local(t)
    return str(t)

if _orig_epoch2local is not None:
    fplt._epoch2local = _patched_epoch2local

def _indicator_display_name(ind: Dict[str, Any]) -> str:
    return ind.get("display_name") or ind.get("id", "").upper()

def _pg_line_style(style_str: str):
    from PyQt6.QtCore import Qt as _Qt
    return {
        "solid": _Qt.PenStyle.SolidLine, "dashed": _Qt.PenStyle.DashLine,
        "dotted": _Qt.PenStyle.DotLine, "dashdot": _Qt.PenStyle.DashDotLine,
    }.get((style_str or "").lower(), _Qt.PenStyle.SolidLine)

def _extract_finplot_widget() -> Optional[QWidget]:
    if not hasattr(fplt, 'windows') or not fplt.windows: return None
    win = fplt.windows[-1]
    if hasattr(win, 'centralWidget') and callable(win.centralWidget):
        c = win.centralWidget()
        if c is not None: c.setParent(None); win.hide(); return c
    try: win.setWindowFlags(Qt.WindowType.Widget); return win
    except: return None

def _to_naive_utc_dt(series: pd.Series) -> pd.Series:
    return pd.to_datetime(series, utc=True).dt.tz_localize(None)

def _sanitize_price_series(series: pd.Series) -> pd.Series:
    if series.empty: return series
    numeric = pd.to_numeric(series, errors="coerce").replace([0, 0.0], np.nan)
    return numeric[numeric.notna() & np.isfinite(numeric)]


class ChartWidget(QWidget):

    # Signal emitted when mouse hovers near a trade entry marker.
    # String is empty when cursor moves away from any entry.
    hover_entry_changed = pyqtSignal(str)

    def __init__(self, state):
        super().__init__()
        self.state = state

        self._overlay_items: Dict[str, Any] = {}
        self._sep_items: Dict[str, Dict[str, Any]] = {}
        self._level_renderer: Optional[BatchedLevelRenderer] = None
        self._trade_renderer: Optional[TradeOverlayRenderer] = None
        self._zone_renderer: Optional[ZoneOverlayRenderer] = None
        # Stashed zone-event dict from RedisLiveThread so we can re-render when
        # candle data changes (which moves the x-axis index of each timestamp).
        self._last_zones_map: Dict[str, pd.DataFrame] = {}
        # Fib-zigzag signal scatter items — created at _rebuild_plot time like TradeOverlayRenderer
        self._fib_long_scatter:   Optional[pg.ScatterPlotItem] = None
        self._fib_short_scatter:  Optional[pg.ScatterPlotItem] = None
        self._fib_div_scatter:      Optional[pg.ScatterPlotItem] = None
        self._fib_div_edge_scatter: Optional[pg.ScatterPlotItem] = None
        # Standalone divergence scatter — used by profiles that want divergence
        # markers WITHOUT the cctr fib-pattern overlay (e.g. range_sfp). Rendered
        # by _refresh_divergence_only(), decoupled from _do_refresh_fib_zigzag.
        self._divonly_scatter:      Optional[pg.ScatterPlotItem] = None
        self._divonly_text_items:   List[pg.TextItem] = []
        # Standalone zigzag polyline — the range_sfp "zigzag range" line, drawn
        # locally from candles (redis pivot streams don't render via _plot_indicators,
        # which skips idx ≥ len(active_indicators)). Driven by profile `zigzag_dev`.
        self._zigzag_line:          Optional[pg.PlotDataItem] = None
        # Range top/bottom step lines + the redis pivot frames they're built from.
        self._range_top_line:       Optional[pg.PlotDataItem] = None
        self._range_bottom_line:    Optional[pg.PlotDataItem] = None
        # Purple "confirmed" range levels — step only on confirmed zigzag pivots
        # (pivot_kind main_high / main_low), distinct from the range_top/bottom lanes.
        self._conf_top_line:        Optional[pg.PlotDataItem] = None
        self._conf_bottom_line:     Optional[pg.PlotDataItem] = None
        self._last_pivots:          Optional[Dict[str, pd.DataFrame]] = None
        self._fib_div_pts:          List[Tuple[float, float, str]] = []
        self._fib_div_edge_pts:     List[Tuple[float, float, str]] = []  # one per divergence, pre-x-filter
        self._fib_text_items:       List[pg.TextItem] = []
        self._fib_div_text_items:   List[pg.TextItem] = []
        self._fib_hover_items:      List[pg.PlotDataItem] = []
        self._last_fib_sigs:        Optional[pd.DataFrame] = None
        self._fib_sr50_long_scatter:  Optional[pg.ScatterPlotItem] = None
        self._fib_sr50_short_scatter: Optional[pg.ScatterPlotItem] = None
        self._last_fib_sr50_sigs:     Optional[pd.DataFrame] = None
        self._fib_candles_id:         Optional[int] = None
        self._fib_ind_keys:           frozenset = frozenset()
        self._vwap_items:             List[Any] = []
        self._daily_profile_items:    List[Any] = []
        self._daily_profile_fitted:   bool = False
        self._zp_text_items:          List[pg.TextItem] = []
        self._fib_text_xr:            Optional[Tuple[float, float]] = None

        self.ax_price = None; self.ax_vol = None
        self._sep_axes: Dict[str, Any] = {}
        self._current_sep_keys: List[str] = []
        self.plot_widget: Optional[QWidget] = None

        self._lv_candles = None
        self._lv_volume  = None

        self._last_candles: Optional[pd.DataFrame] = None
        self._last_signals  = pd.DataFrame()
        self._last_trades   = pd.DataFrame()
        self._last_ind_data: Dict[int, pd.DataFrame] = {}
        self._candle_item_exists = False

        self._candle_ns: Optional[np.ndarray] = None
        self._n_candles: int = 0

        self._seq_mode: bool = False
        self._candle_count: int = 0
        self._real_epochs_ns: Optional[np.ndarray] = None
        self._idx_to_real_ts: Dict[int, pd.Timestamp] = {}
        self._seq_candles: Optional[pd.DataFrame] = None

        self._is_first_plot      = True
        self._needs_full_refresh = False
        self._new_items_created  = False

        # Change 2: incremental candle prep
        self._prepared_ohlcv: Optional[pd.DataFrame] = None
        self._prepared_n: int = 0

        # Change 3: per-indicator fingerprinting
        self._ind_fingerprints: Dict[int, tuple] = {}

        # Change 1: visibility cache
        self._last_trade_visibility: Optional[tuple] = None
        self._saved_x_range: Optional[Tuple[float, float]] = None
        self._deferred_refresh_timer: Optional[QTimer] = None
        self._sep_pane_debounce_timer: Optional[QTimer] = None
        self._zone_viewport_timer: Optional[QTimer] = None
        self._fib_viewport_timer: Optional[QTimer] = None

        # Track last hover result to avoid redundant signal emissions
        self._last_hover_entry: str = ""
        self._mouse_connected: bool = False
        self._hover_proxy = None  # Keep reference to prevent GC

        self._build_ui()
        self._rebuild_plot(self._compute_sep_keys())

        state.display_changed.connect(self._on_display_changed)
        state.indicators_changed.connect(self._on_indicators_changed)
        for sig in (state.symbol_changed, state.interval_changed,
                    state.candle_source_changed, state.lookback_changed):
            sig.connect(lambda *_: self._request_full_refresh())
        state.date_range_changed.connect(self._request_full_refresh)

    def _on_display_changed(self):
        self._ensure_sep_panes()
        if self._trade_renderer is not None:
            new_vis = (self.state.show_signals, self.state.show_tp_sl, self.state.show_trades)
            if new_vis != self._last_trade_visibility:
                self._last_trade_visibility = new_vis
                self._trade_renderer.set_visibility(
                    show_entries=self.state.show_signals,
                    show_tp_sl=self.state.show_tp_sl,
                    show_trades=self.state.show_trades,
                )
        self._soft_refresh()

    def _on_indicators_changed(self):
        _vprint(f"[ChartWidget] indicators_changed signal received, "
              f"n_indicators={len(self.state.active_indicators)}")
        self._ind_fingerprints.clear()
        if self._sep_pane_debounce_timer is None:
            self._sep_pane_debounce_timer = QTimer(self)
            self._sep_pane_debounce_timer.setSingleShot(True)
            self._sep_pane_debounce_timer.timeout.connect(self._debounced_sep_check)
        self._sep_pane_debounce_timer.start(300)

    def _debounced_sep_check(self):
        self._ensure_sep_panes()
        self._soft_refresh()

    # ── Mouse hover for trade entry context ──────────────

    def _connect_zone_viewport(self):
        """Redraw zones whenever the X-viewport changes (pan / zoom).
        Debounced at 120 ms so rapid scroll doesn't hammer the renderer."""
        if not self.ax_price:
            return
        if self._zone_viewport_timer is None:
            self._zone_viewport_timer = QTimer(self)
            self._zone_viewport_timer.setSingleShot(True)
            self._zone_viewport_timer.timeout.connect(self._refresh_zones)
        if self._fib_viewport_timer is None:
            self._fib_viewport_timer = QTimer(self)
            self._fib_viewport_timer.setSingleShot(True)
            self._fib_viewport_timer.timeout.connect(self._do_refresh_fib_zigzag)
        try:
            self.ax_price.vb.sigXRangeChanged.connect(self._on_zone_viewport_changed)
        except Exception:
            pass

    def _on_zone_viewport_changed(self, *_):
        if self._zone_viewport_timer is not None:
            self._zone_viewport_timer.start(120)
        if self._fib_viewport_timer is not None:
            self._fib_viewport_timer.start(350)

    def _connect_mouse_move(self):
        """Connect to the price axis scene's mouse move signal (rate-limited)."""
        if self._mouse_connected or not self.ax_price:
            return
        try:
            scene = self.ax_price.vb.scene()
            if scene is not None:
                # Rate-limit to 15 Hz — was unlimited, hundreds/sec under VNC
                self._hover_proxy = pg.SignalProxy(
                    scene.sigMouseMoved, rateLimit=15,
                    slot=self._on_mouse_moved_proxied,
                )
                self._mouse_connected = True
        except Exception:
            pass

    def _on_mouse_moved_proxied(self, args):
        """Adapter for SignalProxy which wraps args in a tuple."""
        if args:
            self._on_mouse_moved(args[0])

    def _on_mouse_moved(self, pos):
        """Called on every mouse move over the chart scene."""
        if not self.ax_price or self._trade_renderer is None:
            return

        try:
            mouse_point = self.ax_price.vb.mapSceneToView(pos)
            x = mouse_point.x()
            y = mouse_point.y()
        except Exception:
            return

        entry_info = self._trade_renderer.get_nearest_entry(x, y, x_tolerance=3.0)

        # Only emit when the value changes (avoid flooding the signal)
        if entry_info != self._last_hover_entry:
            self._last_hover_entry = entry_info
            self.hover_entry_changed.emit(entry_info)

    # ── Sequential helpers ───────────────────────────────

    def _to_seq_df(self, df):
        if not self._seq_mode or df.empty or self._real_epochs_ns is None: return df
        if not isinstance(df.index, pd.DatetimeIndex): return df
        idxs = np.clip(np.searchsorted(self._real_epochs_ns, df.index.astype(np.int64), side='right') - 1,
                        0, max(self._candle_count - 1, 0))
        out = df.copy(); out.index = pd.Index(idxs.astype(int))
        return out[~out.index.duplicated(keep='last')]

    def _to_seq_series(self, s):
        if not self._seq_mode or s.empty or self._real_epochs_ns is None: return s
        if not isinstance(s.index, pd.DatetimeIndex): return s
        idxs = np.clip(np.searchsorted(self._real_epochs_ns, s.index.astype(np.int64), side='right') - 1,
                        0, max(self._candle_count - 1, 0))
        out = s.copy(); out.index = pd.Index(idxs.astype(int))
        return out[~out.index.duplicated(keep='last')]

    def _install_seq_x_labels(self):
        m, n = self._idx_to_real_ts, self._candle_count
        if not m or n == 0: return
        _seq_label_state.update(active=True, map=m, count=n)
        def _fmt(x):
            ts = m.get(max(0, min(int(round(x)), n-1)))
            try: return pd.Timestamp(ts).strftime('%m-%d %H:%M') if ts else ''
            except: return ''
        for ax in [self.ax_price] + ([self.ax_vol] if self.ax_vol and self.ax_vol is not self.ax_price else []) + list(self._sep_axes.values()):
            try: ax.getAxis('bottom').tickStrings = lambda vals, *_, fn=_fmt: [fn(v) for v in vals]
            except: pass

    def _clear_seq_x_labels(self):
        _seq_label_state["active"] = False

    # ── View helpers ─────────────────────────────────────

    def _all_axes(self):
        r = [("p", self.ax_price)] if self.ax_price else []
        if self.ax_vol and self.ax_vol is not self.ax_price: r.append(("v", self.ax_vol))
        r.extend(self._sep_axes.items())
        return r

    def _request_full_refresh(self):
        self._needs_full_refresh = True
        self._prepared_ohlcv = None
        self._prepared_n = 0
        # Candle source / interval / symbol changed → invalidate locally-computed
        # overlay caches so they recompute for the new basis instead of reusing
        # the previous strategy's data (stale VWAP / fib-zigzag / divergences).
        self._last_fib_sigs = None
        self._last_fib_sr50_sigs = None
        self._fib_candles_id = None
        self._fib_ind_keys = frozenset()
        # Drop precomputed indicator cache (idx < 10000); redis-live overlays
        # (≥10000) re-emit on their own poll and are handled by clear_live_overlays.
        if isinstance(self._last_ind_data, dict):
            self._last_ind_data = {
                k: v for k, v in self._last_ind_data.items()
                if isinstance(k, int) and k >= 10_000
            }

    def _soft_refresh(self):
        if not self.ax_price:
            return
        if getattr(self, '_refreshing', False):
            return
        self._refreshing = True
        try:
            # Do NOT call fplt._repaint_candles() — it forces synchronous
            # QPicture regeneration on every FinPlotItem. The Live object
            # handles dirty-marking internally via update_data().

            if self._is_first_plot and self._candle_item_exists:
                fplt.refresh()
                self._is_first_plot = False
                return
            if self._saved_x_range is not None:
                x_lo, x_hi = self._saved_x_range
                self._saved_x_range = None
                self.ax_price.vb.setXRange(x_lo, x_hi, padding=0)

            # Only update price axis y-zoom. Linked sub-axes auto-propagate
            # X range via pyqtgraph's LinkView.
            vb = self.ax_price.vb
            if vb.datasrc is not None:
                vb.update_y_zoom()

            self._needs_full_refresh = False
            self._new_items_created = False
        finally:
            self._refreshing = False

    def _schedule_deferred_refresh(self):
        if not self._deferred_refresh_timer:
            self._deferred_refresh_timer = QTimer(self); self._deferred_refresh_timer.setSingleShot(True)
            self._deferred_refresh_timer.timeout.connect(self._do_deferred_refresh)
        self._deferred_refresh_timer.start(150)

    def _do_deferred_refresh(self):
        if self._candle_item_exists:
            _vprint(f"[ChartWidget] deferred refresh firing")
            self._soft_refresh()

    # ── UI ───────────────────────────────────────────────

    def _build_ui(self):
        self._main_layout = QVBoxLayout(self); self._main_layout.setContentsMargins(0,0,0,0)
        tb = QHBoxLayout(); tb.setContentsMargins(4,2,4,2)
        self.lbl_status = QLabel("📊"); tb.addWidget(self.lbl_status); tb.addStretch()
        for lbl, sl in [("⬇ Candles CSV", self._export_candles),
                        ("⬇ Signals CSV", self._export_signals),
                        ("⬇ Trades CSV",  self._export_trades)]:
            b = QPushButton(lbl); b.setFixedHeight(26); b.clicked.connect(sl); tb.addWidget(b)
        self._main_layout.addLayout(tb)
        self._plot_container = QVBoxLayout(); self._main_layout.addLayout(self._plot_container)

    # ── Plot rebuild ─────────────────────────────────────

    def _compute_sep_keys(self):
        keys, seen = [], set()
        for ind in self.state.active_indicators:
            if ind.get("pane") == "separate":
                k = _indicator_display_name(ind)
                if k not in seen: keys.append(k); seen.add(k)
        return keys

    def _rebuild_plot(self, sep_keys):
        _vprint(f"[ChartWidget] _rebuild_plot: sep_keys={sep_keys}, show_vol={self.state.show_volume}")
        if self.plot_widget:
            self._plot_container.removeWidget(self.plot_widget)
            self.plot_widget.setParent(None); self.plot_widget.deleteLater()
            self.plot_widget = None

        self._lv_candles = self._lv_volume = None
        self._candle_item_exists = False
        self._overlay_items.clear()
        self._sep_items.clear(); self._sep_axes.clear()
        self._vwap_items = []
        self._daily_profile_items = []
        self._current_sep_keys = list(sep_keys)
        self._show_vol_at_build = self.state.show_volume
        self._seq_mode = False; self._candle_count = 0
        self._real_epochs_ns = None; self._idx_to_real_ts = {}; self._seq_candles = None
        self._clear_seq_x_labels()
        self._is_first_plot = True
        self._candle_ns = None; self._n_candles = 0
        self._mouse_connected = False
        self._last_hover_entry = ""
        self._hover_proxy = None
        self._prepared_ohlcv = None
        self._prepared_n = 0
        self._ind_fingerprints.clear()
        self._last_trade_visibility = None

        if self._level_renderer is not None:
            self._level_renderer.clear_all()
            self._level_renderer = None

        if self._zone_renderer is not None:
            self._zone_renderer.clear()
            self._zone_renderer = None

        if self._trade_renderer is not None:
            self._trade_renderer.clear_all()
            self._trade_renderer = None

        while hasattr(fplt, 'windows') and fplt.windows:
            try: fplt.close()
            except: fplt.windows.pop()

        has_vol = self.state.show_volume
        n_rows = 1 + (1 if has_vol else 0) + len(sep_keys)
        _vprint(f"[ChartWidget]   creating {n_rows} rows")
        axes = fplt.create_plot(self.state.symbol, rows=n_rows, init_zoom_periods=200)

        # Disable X auto-range on all axes: auto-range causes
        # setData → informViewBoundsChanged → updateAutoRange → setRange
        # → sigXRangeChanged cascade. Financial charts don't need X auto-range.
        for _ax in (axes if isinstance(axes, (list, tuple)) else [axes]):
            try:
                _ax.vb.disableAutoRange(pg.ViewBox.XAxis)
            except Exception:
                pass

        live = fplt.live(2)
        self._lv_candles = live[0]
        self._lv_volume  = live[1]

        if isinstance(axes, (list, tuple)):
            self.ax_price = axes[0]
            if has_vol:
                self.ax_vol = axes[1] if len(axes) > 1 else axes[0]; sep_start = 2
            else:
                self.ax_vol = None; sep_start = 1
            for i, key in enumerate(sep_keys):
                if sep_start + i < len(axes): self._sep_axes[key] = axes[sep_start + i]
        else:
            self.ax_price = axes; self.ax_vol = None

        if self.ax_price:
            self._level_renderer = BatchedLevelRenderer(self.ax_price.vb)
            self._trade_renderer = TradeOverlayRenderer(self.ax_price.vb)
            self._zone_renderer  = ZoneOverlayRenderer(self.ax_price.vb)
            # Fib-zigzag scatters created here (same lifecycle as TradeOverlayRenderer)
            self._fib_long_scatter  = pg.ScatterPlotItem(pxMode=True, hoverable=True)
            self._fib_short_scatter = pg.ScatterPlotItem(pxMode=True, hoverable=True)
            self._fib_long_scatter.sigHovered.connect(self._on_fib_hovered)
            self._fib_short_scatter.sigHovered.connect(self._on_fib_hovered)
            self._fib_long_scatter.setZValue(60)
            self._fib_short_scatter.setZValue(60)
            self.ax_price.vb.addItem(self._fib_long_scatter,  ignoreBounds=True)
            self.ax_price.vb.addItem(self._fib_short_scatter, ignoreBounds=True)
            self._fib_div_scatter = pg.ScatterPlotItem(pxMode=True)
            self._fib_div_scatter.setZValue(59)
            self.ax_price.vb.addItem(self._fib_div_scatter, ignoreBounds=True)
            self._fib_div_edge_scatter = pg.ScatterPlotItem(pxMode=True)
            self._fib_div_edge_scatter.setZValue(61)
            self.ax_price.vb.addItem(self._fib_div_edge_scatter, ignoreBounds=True)
            self._divonly_scatter = pg.ScatterPlotItem(pxMode=True)
            self._divonly_scatter.setZValue(59)
            self.ax_price.vb.addItem(self._divonly_scatter, ignoreBounds=True)
            self._zigzag_line = pg.PlotDataItem(pen=pg.mkPen("#2979ff", width=1.5))
            self._zigzag_line.setZValue(58)
            self.ax_price.vb.addItem(self._zigzag_line, ignoreBounds=True)
            # Range top/bottom step lines (lighter blue) — drawn from the redis
            # pivot stream's range_top/range_bottom pivots by _refresh_range_lines.
            self._range_top_line = pg.PlotDataItem(pen=pg.mkPen("#90caf9", width=1))
            self._range_bottom_line = pg.PlotDataItem(pen=pg.mkPen("#90caf9", width=1))
            for _rl in (self._range_top_line, self._range_bottom_line):
                _rl.setZValue(57)
                self.ax_price.vb.addItem(_rl, ignoreBounds=True)
            # Purple confirmed-pivot range levels (step on main_high / main_low).
            self._conf_top_line = pg.PlotDataItem(pen=pg.mkPen("#ab47bc", width=1.5))
            self._conf_bottom_line = pg.PlotDataItem(pen=pg.mkPen("#ab47bc", width=1.5))
            for _cl in (self._conf_top_line, self._conf_bottom_line):
                _cl.setZValue(57)
                self.ax_price.vb.addItem(_cl, ignoreBounds=True)
            self._fib_sr50_long_scatter  = pg.ScatterPlotItem(pxMode=True, hoverable=True)
            self._fib_sr50_short_scatter = pg.ScatterPlotItem(pxMode=True, hoverable=True)
            self._fib_sr50_long_scatter.sigHovered.connect(self._on_fib_hovered)
            self._fib_sr50_short_scatter.sigHovered.connect(self._on_fib_hovered)
            self._fib_sr50_long_scatter.setZValue(60)
            self._fib_sr50_short_scatter.setZValue(60)
            self.ax_price.vb.addItem(self._fib_sr50_long_scatter,  ignoreBounds=True)
            self.ax_price.vb.addItem(self._fib_sr50_short_scatter, ignoreBounds=True)
            # Zone-arm signal markers: SFP (green star), Absorption (orange sq),
            # Wall (blue diamond), BigDelta (purple triangle).
            self._zp_sfp_scatter      = pg.ScatterPlotItem(pxMode=True)
            self._zp_abs_scatter      = pg.ScatterPlotItem(pxMode=True)
            self._zp_wall_scatter     = pg.ScatterPlotItem(pxMode=True)
            self._zp_bigdelta_scatter = pg.ScatterPlotItem(pxMode=True)
            self._zp_div_scatter      = pg.ScatterPlotItem(pxMode=True)
            for _sc in (self._zp_sfp_scatter, self._zp_abs_scatter,
                        self._zp_wall_scatter, self._zp_bigdelta_scatter,
                        self._zp_div_scatter):
                _sc.setZValue(65)
                self.ax_price.vb.addItem(_sc, ignoreBounds=True)
            self.ax_price.vb.sigRangeChanged.connect(self._on_price_range_changed)
            self._connect_mouse_move()
            self._connect_zone_viewport()

        _vprint(f"[ChartWidget]   ax_price={'OK' if self.ax_price else 'NONE'}, "
              f"ax_vol={'OK' if self.ax_vol else 'NONE'}, sep_axes={list(self._sep_axes.keys())}")

        # Reduce finplot's crosshair SignalProxy from 144 Hz to 20 Hz.
        # Proxies live in fplt.master_data[win][vb]['proxymm'], not as window attrs.
        try:
            for win_data in fplt.master_data.values():
                for vb_data in win_data.values():
                    if isinstance(vb_data, dict) and 'proxymm' in vb_data:
                        vb_data['proxymm'].setDelay(50)  # 50ms = 20 Hz
        except Exception:
            pass

        w = _extract_finplot_widget()
        if w:
            self.plot_widget = w; self._plot_container.addWidget(w)
            # Install row-resize filter so the user can drag pane boundaries.
            self._install_row_resize_filter(w)
            # Apply default / persisted pane heights once the widget is
            # parented and Qt has had a chance to do its initial layout.
            QTimer.singleShot(80, self._apply_initial_pane_heights)
        else:
            fb = QLabel("⚠ Chart init failed"); fb.setAlignment(Qt.AlignmentFlag.AlignCenter)
            self.plot_widget = fb; self._plot_container.addWidget(fb)

    # ──────────────────────────────────────────────────────────────────
    # Pane-height defaults + persistence
    # ──────────────────────────────────────────────────────────────────
    # Default ratios (top-to-bottom): the price pane gets the most space
    # since most chart-reading happens there; volume and indicator panes
    # are deliberately compact so 3-4 of them fit alongside the price
    # without crushing the candles. User can drag any boundary to
    # rearrange, and the new heights persist via AppState.pane_heights.

    _DEFAULT_PRICE_RATIO = 0.55      # 55 % of total widget height
    _DEFAULT_VOL_RATIO   = 0.10
    _DEFAULT_IND_RATIO   = 0.08      # per indicator pane

    def _ordered_axes_for_resize(self):
        """Price first, then volume (if shown), then indicator panes in
        the layout order matching _sep_axes insertion. Mirrors what the
        row-resize event filter uses."""
        axs = []
        if self.ax_price is not None: axs.append(self.ax_price)
        if self.ax_vol   is not None: axs.append(self.ax_vol)
        for ax in self._sep_axes.values():
            if ax is not None: axs.append(ax)
        try:
            axs.sort(key=lambda a: a.sceneBoundingRect().top())
        except Exception:
            pass
        return axs

    def _apply_initial_pane_heights(self):
        """On first show: compute desired pane heights either from saved
        state.pane_heights or from the DEFAULT ratios. Pin via setMinimumSize
        + setMaximumHeight, matching the row-resize filter's mechanism."""
        axs = self._ordered_axes_for_resize()
        if not axs or self.plot_widget is None:
            return
        try:
            total_h = self.plot_widget.viewport().height() if hasattr(self.plot_widget, "viewport") \
                else self.plot_widget.height()
            total_h = max(300, int(total_h))
        except Exception:
            total_h = 800

        saved = self.state.pane_heights
        if saved and len(saved) == len(axs):
            heights = [float(h) for h in saved]
            # Re-scale to current widget height in case the window was
            # resized between sessions, but preserve relative proportions.
            sum_saved = sum(heights) or 1.0
            heights = [h * total_h / sum_saved for h in heights]
        else:
            n_ind = len(self._sep_axes)
            has_vol = self.ax_vol is not None
            # Build ratios in axis order.
            ratios = [self._DEFAULT_PRICE_RATIO]
            if has_vol:
                ratios.append(self._DEFAULT_VOL_RATIO)
            ratios.extend([self._DEFAULT_IND_RATIO] * n_ind)
            # Normalise so they sum to 1.0 even with many indicators.
            s = sum(ratios) or 1.0
            ratios = [r / s for r in ratios]
            heights = [r * total_h for r in ratios]

        for ax, h in zip(axs, heights):
            try:
                w = ax.minimumWidth() or 50
                h_int = max(40, int(round(h)))
                ax.setMinimumSize(int(w), h_int)
                ax.setMaximumHeight(h_int)
            except Exception:
                pass

        # setMaximumHeight can cause pyqtgraph to reset the viewport to its
        # default zoom, which shifts the x-range before zones have been fully
        # rendered. Invalidate the zone fingerprint so zones re-render at the
        # actual current viewport once Qt settles (300 ms after heights apply).
        if self._zone_renderer is not None:
            self._zone_renderer._last_fp = None
            from PyQt6.QtCore import QTimer as _QT
            _QT.singleShot(300, self._refresh_zones)

    def save_pane_heights(self, heights: List[float]) -> None:
        """Called by the row-resize filter on drag-release. Persist to
        AppState so the layout is restored on next launch."""
        try:
            if heights and all(isinstance(h, (int, float)) for h in heights):
                self.state.pane_heights = [float(h) for h in heights]
                self.state.save()
        except Exception as e:
            _vprint(f"[ChartWidget] save_pane_heights err: {e}")

    def resizeEvent(self, event):
        super().resizeEvent(event)
        # Re-distribute pane heights to fill the new window size.
        # Debounce: collapse rapid resize events into one recalc 80 ms after
        # the last one so we don't pin heights mid-drag.
        if self.plot_widget is not None:
            if not hasattr(self, "_resize_timer"):
                from PyQt6.QtCore import QTimer as _QT
                self._resize_timer = _QT(self)
                self._resize_timer.setSingleShot(True)
                self._resize_timer.timeout.connect(self._apply_initial_pane_heights)
            self._resize_timer.start(80)

    # ──────────────────────────────────────────────────────────────────
    # Draggable pane resizing
    # ──────────────────────────────────────────────────────────────────
    #
    # pyqtgraph's GraphicsLayout doesn't ship with row-resize handles.
    # We bolt one on at the QWidget level: an event filter watches mouse
    # motion over the chart container, computes whether the cursor sits
    # near a row boundary (within ±4 px of the gap between two PlotItems),
    # and on drag adjusts the GraphicsLayout's row stretch factors so
    # adjacent rows grow/shrink. Result: user can drag any pane border
    # to resize, just like a QSplitter — but inside the single
    # GraphicsLayoutWidget finplot creates.

    _RESIZE_THRESHOLD_PX = 6   # how close the cursor has to be to a gap

    def _install_row_resize_filter(self, widget):
        from PyQt6.QtCore import QObject, QEvent, Qt as _Qt
        from PyQt6.QtGui import QCursor

        outer = self

        class _RowResizeFilter(QObject):
            def __init__(self_):
                super().__init__()
                self_.active = False               # currently dragging?
                self_.armed_row = -1               # row above the dragged gap
                self_.start_y = 0
                self_.start_factors: List[float] = []
                # widget is the GraphicsLayoutWidget; install on its viewport
                widget.viewport().setMouseTracking(True)
                widget.viewport().installEventFilter(self_)

            # ── helpers ──────────────────────────────────────────────
            def _row_boundaries(self_):
                """Return list of (y_pixel, row_above_index) tuples — one per
                row gap in the GraphicsLayout. y_pixel is in the viewport's
                coordinate system."""
                if not outer.ax_price:
                    return []
                try:
                    scene = outer.ax_price.scene()
                    view = widget
                    # Collect all PlotItem geometries in scene coords, sort by y.
                    plots = []
                    for ax in [outer.ax_price] + list(outer._sep_axes.values()):
                        if outer.ax_vol is not None and ax is outer.ax_vol:
                            continue
                        if ax is None: continue
                        try:
                            r = ax.sceneBoundingRect()
                            plots.append(r)
                        except Exception:
                            pass
                    if outer.ax_vol is not None:
                        try:
                            plots.append(outer.ax_vol.sceneBoundingRect())
                        except Exception:
                            pass
                    plots.sort(key=lambda r: r.top())
                    # For each adjacent pair, the gap y is roughly (bottom_i + top_{i+1}) / 2.
                    out = []
                    for i in range(len(plots) - 1):
                        y_scene = (plots[i].bottom() + plots[i + 1].top()) * 0.5
                        pt_view = view.mapFromScene(0, y_scene)
                        out.append((pt_view.y(), i))
                    return out
                except Exception:
                    return []

            def _gap_under_cursor(self_, y_px):
                for gap_y, row_above in self_._row_boundaries():
                    if abs(gap_y - y_px) <= outer._RESIZE_THRESHOLD_PX:
                        return row_above, gap_y
                return None, None

            def _ordered_axes(self_):
                """Return PlotItems in display order (top to bottom)."""
                axs = []
                if outer.ax_price is not None: axs.append(outer.ax_price)
                if outer.ax_vol   is not None: axs.append(outer.ax_vol)
                for ax in outer._sep_axes.values():
                    if ax is not None: axs.append(ax)
                # Sort by sceneBoundingRect top to be robust against insertion order.
                try:
                    axs.sort(key=lambda a: a.sceneBoundingRect().top())
                except Exception:
                    pass
                return axs

            def _current_heights(self_):
                """Current pixel heights of each pane in display order."""
                try:
                    return [float(ax.size().height()) for ax in self_._ordered_axes()]
                except Exception:
                    return []

            def _apply_heights(self_, heights: List[float]):
                """Pin each pane to the given heights via setMinimumSize +
                setMaximumSize. finplot's author noted that pyqtgraph's row
                stretch factor is broken in Qt and uses size-pinning instead,
                so we follow the same pattern."""
                axs = self_._ordered_axes()
                if len(axs) != len(heights):
                    return
                for ax, h in zip(axs, heights):
                    try:
                        w = ax.minimumWidth() or 50
                        h_int = max(20, int(round(h)))
                        ax.setMinimumSize(int(w), h_int)
                        ax.setMaximumHeight(h_int)
                    except Exception:
                        pass

            # ── event filter ────────────────────────────────────────
            def eventFilter(self_, obj, event):
                etype = event.type()
                if etype == QEvent.Type.MouseMove:
                    y = event.position().y()
                    if self_.active:
                        # Currently dragging — adjust the two panes adjacent
                        # to the dragged gap. Pixel-for-pixel delta: gain on
                        # one side, equal loss on the other.
                        dy = y - self_.start_y
                        heights = list(self_.start_factors)  # storing heights, not factors
                        if self_.armed_row >= 0 and self_.armed_row + 1 < len(heights):
                            new_above = max(40.0, heights[self_.armed_row]     + dy)
                            new_below = max(40.0, heights[self_.armed_row + 1] - dy)
                            heights[self_.armed_row]     = new_above
                            heights[self_.armed_row + 1] = new_below
                            self_._apply_heights(heights)
                        return True
                    else:
                        # Not dragging — set cursor if near a row gap.
                        row, _ = self_._gap_under_cursor(y)
                        if row is not None:
                            widget.viewport().setCursor(_Qt.CursorShape.SizeVerCursor)
                        else:
                            widget.viewport().unsetCursor()
                elif etype == QEvent.Type.MouseButtonPress and event.button() == _Qt.MouseButton.LeftButton:
                    y = event.position().y()
                    row, _ = self_._gap_under_cursor(y)
                    if row is not None:
                        self_.active = True
                        self_.armed_row = row
                        self_.start_y = y
                        # We now stash CURRENT HEIGHTS (px) at drag-start.
                        self_.start_factors = self_._current_heights()
                        return True   # consume — don't let chart pan
                elif etype == QEvent.Type.MouseButtonRelease and self_.active:
                    self_.active = False
                    self_.armed_row = -1
                    # Persist current heights so the layout is restored on
                    # the next launch.
                    try:
                        outer.save_pane_heights(self_._current_heights())
                    except Exception:
                        pass
                    return True
                return False

        try:
            self._row_resize_filter = _RowResizeFilter()
        except Exception as e:
            _vprint(f"[ChartWidget] row-resize filter init failed: {e}")

    def _ensure_sep_panes(self):
        needed = self._compute_sep_keys()
        vol_changed = getattr(self, '_show_vol_at_build', None) != self.state.show_volume
        if needed != self._current_sep_keys or vol_changed:
            _vprint(f"[ChartWidget] 🔄 REBUILD: sep {self._current_sep_keys}→{needed}, vol_changed={vol_changed}")
            if self.ax_price:
                try:
                    xr = self.ax_price.vb.viewRange()[0]
                    self._saved_x_range = (float(xr[0]), float(xr[1]))
                except Exception:
                    pass
            self._rebuild_plot(needed)
            if self._last_candles is not None and not self._last_candles.empty:
                self._plot_candles(self._last_candles)
            if self._last_ind_data: self._plot_indicators(self._last_ind_data)
            self._schedule_deferred_refresh()

    # ── Data entry ───────────────────────────────────────

    def update_data(self, data_map):
        df = data_map.get("candles")
        n_c = len(df) if df is not None and not df.empty else 0
        n_s = len(data_map.get("signals", pd.DataFrame()))
        n_t = len(data_map.get("trades", pd.DataFrame()))
        _vprint(f"[ChartWidget] update_data: c={n_c} s={n_s} t={n_t} ax_price={'OK' if self.ax_price else 'NONE'}")
        if df is None or df.empty: return
        # Only update cached signals/trades if the DataWorker actually emitted
        # non-empty data. RedisLive is the primary source for those streams;
        # DataWorker emits empty placeholders that would otherwise blow away
        # the cache and unset the markers on every 5s poll.
        _new_signals = data_map.get("signals", pd.DataFrame())
        _new_trades  = data_map.get("trades",  pd.DataFrame())
        if _new_signals is not None and not _new_signals.empty:
            self._last_signals = _new_signals
        if _new_trades is not None and not _new_trades.empty:
            self._last_trades = _new_trades
        self._last_candles = df

        candles_changed = data_map.get("candles_changed", True)
        if candles_changed:
            self._plot_candles(df)

        # Trade markers come via RedisLiveThread.update_redis_signals; DataWorker
        # emits empty trades/signals every poll. Only push to the trade renderer
        # if THIS update actually carries trade data, else we clear the markers
        # the Redis path just drew, causing flicker. Keep the cached _last_*
        # for re-renders driven by candle changes.
        new_trades  = data_map.get("trades")
        new_signals = data_map.get("signals")
        new_completed = data_map.get("completed_trades")
        has_trade_data = (
            (new_trades  is not None and not new_trades.empty) or
            (new_signals is not None and not new_signals.empty) or
            (new_completed is not None and not new_completed.empty)
        )
        if has_trade_data and self._trade_renderer is not None and self._candle_ns is not None:
            self._trade_renderer.update(
                trades_df=new_trades,
                completed_trades_df=new_completed,
                signals_df=new_signals,
                candle_ns=self._candle_ns,
                n_candles=self._n_candles,
            )
        elif candles_changed and self._trade_renderer is not None and self._candle_ns is not None \
                and (self._last_signals is not None and not self._last_signals.empty):
            # Candles changed (e.g. new bars arrived) — replay the cached
            # signals so markers stay aligned with the updated x-axis.
            self._trade_renderer.update(
                trades_df=self._last_trades,
                completed_trades_df=pd.DataFrame(),
                signals_df=self._last_signals,
                candle_ns=self._candle_ns,
                n_candles=self._n_candles,
            )

        # Re-render zones when candle indexing shifts.
        self._refresh_zones()
        if candles_changed:
            self._refresh_fib_zigzag()
            self._refresh_vwap_avwap()
            self._refresh_daily_profile()
            self._refresh_range_lines()  # x-coords depend on candle_ns → remap

        _vprint(f"[ChartWidget]   After plot: candle_item={'OK' if self._candle_item_exists else 'NONE'}")
        if candles_changed:
            self._soft_refresh()

    def update_indicators(self, ind_data_map):
        # MERGE incoming indices into the running cache instead of replacing —
        # multiple sources (indicator_thread for pre-computed @ idx 0-N,
        # RedisLiveThread for live streams @ idx 10000+, Redis pivots @ 20000+)
        # all call this method with partial dicts. Replacing would lose items
        # from the other sources and the cleanup pass in _plot_indicators would
        # then wipe them from the chart.
        if not isinstance(self._last_ind_data, dict):
            self._last_ind_data = {}
        first_call = not self._last_ind_data
        changed = False
        for k, v in (ind_data_map or {}).items():
            # Cheap per-indicator fingerprint at MERGE time — if neither row
            # count nor last-timestamp differs from the cached frame, drop
            # the merge entirely. Avoids the all-pane re-plot triggered by
            # the three signal paths (precomputed / Redis live / pivots) all
            # firing within the same 5 s window with identical payloads.
            prev = self._last_ind_data.get(k)
            if _df_fingerprint(prev) != _df_fingerprint(v):
                self._last_ind_data[k] = v
                changed = True
        if not changed and not first_call:
            return  # nothing meaningfully new — skip the expensive re-plot
        self._ensure_sep_panes()
        self._plot_indicators(self._last_ind_data)
        self._soft_refresh()
        # Divergence detection in fib-zigzag depends on CVD/OBV/OI from
        # _last_ind_data. Those arrive async after the first candle render,
        # so re-run the fib pass whenever relevant indicator data updates.
        _DIV_IDS = {"cvd", "obv", "open_interest"}
        _needs_fib_refresh = any(
            (ind_data_map or {}).get(k) is not None
            and self.state.active_indicators[k].get("id") in _DIV_IDS
            for k in (ind_data_map or {})
            if isinstance(k, int) and k < len(self.state.active_indicators)
        )
        if _needs_fib_refresh and self._last_candles is not None:
            self._refresh_fib_zigzag()
        _VWAP_IDS = {"vwap", "avwap"}
        _needs_vwap_refresh = any(
            self.state.active_indicators[k].get("id") in _VWAP_IDS
            for k in (ind_data_map or {})
            if isinstance(k, int) and k < len(self.state.active_indicators)
        )
        if _needs_vwap_refresh and self._last_candles is not None:
            self._refresh_vwap_avwap()
        if self._last_candles is not None:
            self._refresh_daily_profile()

    def clear_live_overlays(self) -> None:
        """Drop all Redis-live overlays (indicators @ idx ≥10000, pivots @ idx
        ≥20000, and zones) so a profile switch starts from a clean slate. The
        merge semantics of update_indicators otherwise leave a prior profile's
        overlays rendered when the next emit is smaller. The following filtered
        fetch from RedisLiveThread repopulates only the active profile's set."""
        if isinstance(self._last_ind_data, dict):
            stale = [k for k in self._last_ind_data if isinstance(k, int) and k >= 10_000]
            for k in stale:
                del self._last_ind_data[k]
            if stale:
                self._ensure_sep_panes()
                self._plot_indicators(self._last_ind_data)
                self._soft_refresh()
        if self._divonly_scatter is not None:
            self._divonly_scatter.setData([], [])
        self._clear_divonly_texts()
        if self._zigzag_line is not None:
            self._zigzag_line.setData([], [])
        for _l in (self._range_top_line, self._range_bottom_line,
                   self._conf_top_line, self._conf_bottom_line):
            if _l is not None:
                _l.setData([], [])
        self._last_zones_map = {}
        self._refresh_zones()

    def update_redis_signals(self, df_sig: pd.DataFrame) -> None:
        """Forward live Redis-signal trades/entries/exits to the trade overlay."""
        n0 = len(df_sig) if df_sig is not None and not df_sig.empty else 0
        _vprint(f"[ChartWidget] update_redis_signals: in={n0} candle_ns={'OK' if self._candle_ns is not None else 'NONE'} "
              f"n_candles={self._n_candles}")
        if df_sig is None or df_sig.empty or self._candle_ns is None or self._n_candles == 0:
            return
        df = df_sig
        active = getattr(self.state, "active_strategy", None)
        if active and "strategy_id" in df.columns:
            target = active.split(":", 1)[-1]
            df = df[df["strategy_id"] == target]
        _vprint(f"[ChartWidget] update_redis_signals: after strategy filter n={len(df)} (target={active!r})")
        try:
            ts_ns = pd.to_datetime(df["ts"], utc=True).astype("int64")
            lo, hi = int(self._candle_ns[0]), int(self._candle_ns[-1])
            df = df[(ts_ns >= lo) & (ts_ns <= hi)]
        except Exception as e:
            _vprint(f"[ChartWidget] update_redis_signals: range filter err {e}")
        _vprint(f"[ChartWidget] update_redis_signals: after range filter n={len(df)} cols={list(df.columns)[:6]} "
              f"candle_ns[0]={int(self._candle_ns[0])} candle_ns[-1]={int(self._candle_ns[-1])}")
        if df.empty:
            return
        # Translate Redis schema → trade_renderer schema. Redis uses a single
        # `side` column like "long_enter" / "short_exit_tp"; the renderer wants
        # separate `reason` ∈ {"enter","exit"}, `side` ∈ {"long","short"}, and
        # `signal` ∈ {"exit_tp","exit_sl",...}.
        sd = df.copy()
        s = sd["side"].astype(str)
        sd["reason"] = s.where(~s.str.contains("enter"), "enter")
        sd.loc[~s.str.contains("enter"), "reason"] = "exit"
        sd["signal"] = ""
        sd.loc[s.str.contains("exit_tp"), "signal"] = "exit_tp"
        sd.loc[s.str.contains("exit_sl"), "signal"] = "exit_sl"
        sd["side"]   = s.str.split("_", n=1).str[0]
        # `price` is already the right column in both schemas.

        self._last_signals = sd
        try:
            from common.stats import completed_trades_from_signals
            completed = completed_trades_from_signals(df)  # this fn needs the ORIGINAL Redis schema
        except Exception:
            completed = pd.DataFrame()
        self._last_trades = sd
        if self._trade_renderer is not None:
            self._trade_renderer.update(
                trades_df=sd,
                completed_trades_df=completed,
                signals_df=sd,
                candle_ns=self._candle_ns,
                n_candles=self._n_candles,
            )

    def update_redis_zones(self, zones_map: Dict[str, pd.DataFrame]) -> None:
        """Called from MainWindow on RedisLiveThread.redis_zones_ready."""
        n_events = sum(len(df) for df in (zones_map or {}).values())
        _vprint(f"[ChartWidget] update_redis_zones: streams={len(zones_map or {})} total_events={n_events} "
              f"candle_ns={'OK' if self._candle_ns is not None else 'NONE'} n_candles={self._n_candles}")
        self._last_zones_map = zones_map or {}
        self._refresh_zones()

    def _refresh_zones(self) -> None:
        if self._zone_renderer is None or self._candle_ns is None or self._n_candles == 0:
            return
        if not self._last_zones_map:
            self._zone_renderer.clear()
            return
        try:
            xr = self.ax_price.vb.viewRange()[0] if self.ax_price else None
        except Exception:
            xr = None
        # Per-profile: end sweep rays at first touch (needs candle highs/lows).
        _ft = False
        _highs = _lows = None
        _pname = getattr(self.state, "active_profile", None)
        _prof = profiles.get_profile(_pname) if _pname else None
        if _prof and _prof.get("sweep_first_touch") and self._last_candles is not None \
                and not self._last_candles.empty:
            try:
                _highs = self._last_candles["high"].values.astype(np.float64)
                _lows  = self._last_candles["low"].values.astype(np.float64)
                _ft = True
            except Exception:
                _ft = False
        _hide = set(_prof.get("hide_sweep", [])) if _prof else set()
        self._zone_renderer.update(
            self._last_zones_map,
            candle_ns=self._candle_ns,
            n_candles=self._n_candles,
            x_view_range=tuple(xr) if xr else None,
            highs=_highs, lows=_lows, first_touch=_ft,
            hide_level_descs=_hide or None,
        )
        self._refresh_zp_markers()

    def _refresh_zp_markers(self) -> None:
        """Populate per-zone-arm scatter markers (SFP/Abs/Wall/BigΔ) with tag labels."""
        scatters = [
            (self._zp_sfp_scatter,      "has_sfp",      "star", "#00ff88", "SFP"),
            (self._zp_abs_scatter,      "has_abs",      "s",    "#ffa500", "Abs"),
            (self._zp_wall_scatter,     "has_wall",     "d",    "#00bfff", "Wall"),
            (self._zp_bigdelta_scatter, "has_bigdelta", "t",    "#cc44ff", "BigΔ"),
            (self._zp_div_scatter,      "has_div",      "o",    "#ffe000", "DIV"),
        ]
        # Zoom gate: hide ZP markers when viewport > _ZP_MARKERS_MAX_VIEWPORT bars.
        try:
            xr = self.ax_price.vb.viewRange()[0] if self.ax_price else None
        except Exception:
            xr = None
        if xr is not None and (xr[1] - xr[0]) > self._ZP_MARKERS_MAX_VIEWPORT:
            for sc, *_ in scatters:
                if sc is not None:
                    sc.setData([], [])
            self._clear_zp_texts()
            return

        markers = getattr(self._zone_renderer, "signal_markers", None)
        if markers is None or markers.empty:
            for sc, *_ in scatters:
                sc.setData([], [])
            self._clear_zp_texts()
            return
        import numpy as _np
        # Pre-compute all subsets once to avoid re-filtering the DataFrame per scatter.
        subsets = {flag: markers[markers[flag]]
                   for _, flag, *_ in scatters}
        self._clear_zp_texts()
        _tag_font = QFont("Helvetica", 7)
        for sc, flag, sym, color, tag in scatters:
            sub = subsets[flag]
            if sub.empty:
                sc.setData([], [])
                continue
            xs = sub["x_armed"].to_numpy(dtype=_np.float64)
            ys = sub["zone_price"].to_numpy(dtype=_np.float64)
            is_long = sub["side"].values == "long"
            offsets = _np.where(is_long, 1.0 - 0.0012, 1.0 + 0.0012)
            sc.setData(x=xs, y=ys * offsets, symbol=sym, size=9,
                       pen=pg.mkPen(None), brush=pg.mkBrush(color))
            # Tag labels (short name next to each marker)
            for i, (xi, yi, lng) in enumerate(zip(xs, ys * offsets, is_long)):
                ti = pg.TextItem(text=tag, color=color,
                                 anchor=(0.5, 0.0) if lng else (0.5, 1.0))
                ti.setFont(_tag_font)
                ti.setPos(float(xi), float(yi))
                ti.setZValue(66)
                self.ax_price.vb.addItem(ti)
                self._zp_text_items.append(ti)

    def _clear_fib_texts(self) -> None:
        for item in self._fib_text_items + self._fib_div_text_items:
            try:
                self.ax_price.vb.removeItem(item)
            except Exception:
                pass
        self._fib_text_items.clear()
        self._fib_div_text_items.clear()

    def _clear_zp_texts(self) -> None:
        for item in self._zp_text_items:
            try:
                self.ax_price.vb.removeItem(item)
            except Exception:
                pass
        self._zp_text_items.clear()

    def _refresh_fib_zigzag(self) -> None:
        """Schedule fib-zigzag render after finplot's viewport init completes."""
        # Defer 1 s so finplot's own setRange / _fit_view sequence finishes first.
        # Without the delay the scatter items are added while vb xRange=0..1 and
        # finplot's subsequent range changes may clip or hide them.
        from PyQt6.QtCore import QTimer as _QT
        _QT.singleShot(1000, self._do_refresh_fib_zigzag)

    # Maximum visible bar span at which fib-zigzag triangles render.
    # TR bars run at ~3500/day; the zigzag generates thousands of signals
    # across a full dataset, making them a solid mass when zoomed out.
    # Only render when the viewport shows ≤ this many bars so zone lines
    # remain visible when viewing more context.
    _FIB_ZIGZAG_MAX_VIEWPORT  = 2000
    _FIB_TEXT_MAX_VIEWPORT    = 500   # text labels hidden when > 500 bars visible
    _ZP_MARKERS_MAX_VIEWPORT  = 500   # ZP scatter + tags hidden when > 500 bars visible
    _FIB_LABEL_MIN_PX         = 70    # min horizontal pixel gap between same-side labels

    def _on_fib_hovered(self, scatter, points, ev):
        """Draw diagonal + two fib level horizontals when hovering a CCTR triangle."""
        for item in self._fib_hover_items:
            try:
                self.ax_price.vb.removeItem(item)
            except Exception:
                pass
        self._fib_hover_items = []
        if len(points) == 0:
            return
        bar_idx = int(round(points[0].pos().x()))
        if scatter in (self._fib_long_scatter, self._fib_short_scatter):
            side = "long" if scatter is self._fib_long_scatter else "short"
        else:
            side = "long" if scatter is self._fib_sr50_long_scatter else "short"

        row = pd.DataFrame()
        if self._last_fib_sigs is not None and not self._last_fib_sigs.empty:
            row = self._last_fib_sigs[
                (self._last_fib_sigs["bar_idx"] == bar_idx) &
                (self._last_fib_sigs["side"] == side)
            ]
        if row.empty and self._last_fib_sr50_sigs is not None and not self._last_fib_sr50_sigs.empty:
            row = self._last_fib_sr50_sigs[
                (self._last_fib_sr50_sigs["bar_idx"] == bar_idx) &
                (self._last_fib_sr50_sigs["side"] == side)
            ]
        if row.empty:
            return
        r = row.iloc[0]
        x0 = float(r["pivot_low_bar"])
        x1 = float(r["pivot_high_bar"])
        dash = pg.mkPen(color="#aaaaaa", width=1, style=Qt.PenStyle.DashLine)
        fib_pen = pg.mkPen(color="#ffdd44", width=1, style=Qt.PenStyle.DashLine)
        # diagonal swing
        diag = pg.PlotDataItem(x=[x0, x1], y=[float(r["pivot_low"]), float(r["pivot_high"])], pen=dash)
        diag.setZValue(65)
        self.ax_price.vb.addItem(diag)
        self._fib_hover_items.append(diag)
        # 61.8% and 71.68% horizontal levels — extend only to the signal bar
        bar_idx_f = float(r["bar_idx"])
        for level in (float(r["fib_lo"]), float(r["fib_hi"])):
            hline = pg.PlotDataItem(x=[x0, bar_idx_f], y=[level, level], pen=fib_pen)
            hline.setZValue(65)
            self.ax_price.vb.addItem(hline)
            self._fib_hover_items.append(hline)
        # HH/LL chain: prior pivots + the signal's own anchor pivot as endpoint
        _prior = list(r.get("hh_ll_prior_pivots") or [])
        _side  = r.get("side", "long")
        if _side == "long":
            _chain = _prior + [(float(r["pivot_low_bar"]),  float(r["pivot_low"]))]
        else:
            _chain = _prior + [(float(r["pivot_high_bar"]), float(r["pivot_high"]))]
        if _chain:
            try:
                xs = [float(p[0]) for p in _chain]
                ys = [float(p[1]) for p in _chain]
                chain_line = pg.PlotDataItem(
                    x=xs, y=ys,
                    pen=pg.mkPen(color="#ffdd44", width=2),
                )
                chain_line.setZValue(66)
                self.ax_price.vb.addItem(chain_line)
                self._fib_hover_items.append(chain_line)
                dots = pg.ScatterPlotItem(
                    x=xs, y=ys,
                    symbol='o', size=12,
                    pen=pg.mkPen(color="#ffdd44", width=2),
                    brush=pg.mkBrush("#ffaa00"),
                )
                dots.setZValue(67)
                self.ax_price.vb.addItem(dots)
                self._fib_hover_items.append(dots)
            except Exception:
                pass

    def _blank_fib_scatters(self) -> None:
        """Empty the fib-zigzag scatter items + texts (NOT the zone-arm zp_*
        scatters, which belong to zone rendering). Used by the per-profile gate
        and the zoomed-out branch of _do_refresh_fib_zigzag."""
        if self._fib_long_scatter is not None:
            self._fib_long_scatter.setData([], [])
        if self._fib_short_scatter is not None:
            self._fib_short_scatter.setData([], [])
        if self._fib_div_scatter is not None:
            self._fib_div_scatter.setData([], [])
        if self._fib_div_edge_scatter is not None:
            self._fib_div_edge_scatter.setData([], [])
        if self._fib_sr50_long_scatter is not None:
            self._fib_sr50_long_scatter.setData([], [])
        if self._fib_sr50_short_scatter is not None:
            self._fib_sr50_short_scatter.setData([], [])
        self._fib_div_pts = []
        self._clear_fib_texts()
        self._fib_text_xr = None

    def _fib_zigzag_enabled(self) -> bool:
        """Fib-zigzag markers are a per-profile (cctr-only) overlay — only shown
        when the active profile declares `fib_zigzag = true`. No profile → off."""
        name = getattr(self.state, "active_profile", None)
        prof = profiles.get_profile(name) if name else None
        return bool(prof and prof.get("fib_zigzag"))

    def _divergence_enabled(self) -> bool:
        """Standalone divergence triangles — shown when the active profile sets
        `divergence = true`. No profile → off. When `fib_zigzag` is also on, the
        cctr fib overlay already renders divergence, so the standalone renderer
        self-suppresses (see _refresh_divergence_only)."""
        name = getattr(self.state, "active_profile", None)
        prof = profiles.get_profile(name) if name else None
        return bool(prof and prof.get("divergence"))

    def _zigzag_dev(self) -> float:
        """Percent-reversal threshold for the standalone zigzag line, from the
        active profile's `zigzag_dev`. 0 / absent → disabled."""
        name = getattr(self.state, "active_profile", None)
        prof = profiles.get_profile(name) if name else None
        try:
            return float(prof.get("zigzag_dev", 0.0)) if prof else 0.0
        except (TypeError, ValueError):
            return 0.0

    def _refresh_zigzag_only(self) -> None:
        """Draw the zigzag polyline locally from candles (the range_sfp "range"
        structure). Decoupled — its own `_zigzag_line` item, gated on the profile's
        `zigzag_dev`. No-op/blank when disabled or zoomed out too far."""
        ln = self._zigzag_line
        if ln is None:
            return
        dev = self._zigzag_dev()
        if dev <= 0.0 or self._last_candles is None or self._last_candles.empty:
            ln.setData([], [])
            return
        # Always visible — no zoom-out guard (a single polyline is cheap).
        try:
            from fib_zigzag import _build_zigzag
            highs = self._last_candles["high"].values.astype(np.float64)
            lows  = self._last_candles["low"].values.astype(np.float64)
            n     = len(self._last_candles)
            zz = _build_zigzag(highs, lows, n, dev)
        except Exception:
            ln.setData([], [])
            return
        if not zz:
            ln.setData([], [])
            return
        xs = [float(p[0]) for p in zz]
        ys = [float(p[1]) for p in zz]
        ln.setData(x=xs, y=ys)

    def update_redis_pivots(self, pivot_map) -> None:
        """Receive redis pivot frames (range_sfp's range_top/range_bottom lanes).
        _plot_indicators skips these (idx ≥ len(active_indicators)), so we render
        the range lines locally from this data."""
        self._last_pivots = pivot_map or {}
        self._refresh_range_lines()

    def _range_lines_enabled(self) -> bool:
        name = getattr(self.state, "active_profile", None)
        prof = profiles.get_profile(name) if name else None
        return bool(prof and prof.get("range_lines"))

    def _confirmed_range_enabled(self) -> bool:
        name = getattr(self.state, "active_profile", None)
        prof = profiles.get_profile(name) if name else None
        return bool(prof and prof.get("confirmed_range_lines"))

    def _refresh_range_lines(self) -> None:
        """Draw range levels from the redis pivot stream, always visible:
          • lighter-blue step lines from range_top/range_bottom lanes (`range_lines`)
          • purple step lines that change only on confirmed zigzag pivots
            (main_high / main_low) (`confirmed_range_lines`)."""
        lines = (self._range_top_line, self._range_bottom_line,
                 self._conf_top_line, self._conf_bottom_line)
        if any(l is None for l in lines):
            return
        want_range = self._range_lines_enabled()
        want_conf  = self._confirmed_range_enabled()
        if ((not want_range and not want_conf) or not self._last_pivots
                or self._candle_ns is None or self._n_candles == 0):
            for l in lines:
                l.setData([], [])
            return
        try:
            frames = [df for df in self._last_pivots.values()
                      if df is not None and not df.empty and "pivot_kind" in df.columns]
            if not frames:
                for l in lines:
                    l.setData([], [])
                return
            piv = pd.concat(frames, ignore_index=True)
        except Exception:
            for l in lines:
                l.setData([], [])
            return

        def _step(kind: str, line: pg.PlotDataItem) -> None:
            sub = piv[piv["pivot_kind"] == kind]
            if sub.empty:
                line.setData([], []); return
            sub = sub.sort_values("ts")
            xs_p = _ts_series_to_x(sub["ts"], self._candle_ns, self._n_candles)
            ys_p = sub["value"].astype(float).values
            step_x: List[float] = []; step_y: List[float] = []
            n = len(xs_p)
            right_edge = float(self._n_candles - 1)
            for i in range(n):
                x0 = float(xs_p[i])
                x1 = float(xs_p[i + 1]) if i + 1 < n else right_edge
                step_x.extend([x0, x1]); step_y.extend([float(ys_p[i]), float(ys_p[i])])
            line.setData(x=step_x, y=step_y, connect="all")

        # Confirmed-pivot timestamps (any main_high/main_low) — the only points at
        # which the purple levels are allowed to change.
        conf_df = (piv[piv["pivot_kind"].isin(("main_high", "main_low"))][["ts"]]
                   .drop_duplicates().sort_values("ts"))

        def _step_decreeped(kind: str, line: pg.PlotDataItem) -> None:
            """Same range boundary as the light-blue lines, but resampled onto the
            confirmed-pivot grid: holds flat between confirmed pivots, never trailing
            the running high/low within a swing."""
            sub = piv[piv["pivot_kind"] == kind][["ts", "value"]].sort_values("ts")
            if sub.empty or conf_df.empty:
                line.setData([], []); return
            samp = pd.merge_asof(conf_df, sub, on="ts", direction="backward").dropna(subset=["value"])
            if samp.empty:
                line.setData([], []); return
            xs_p = _ts_series_to_x(samp["ts"], self._candle_ns, self._n_candles)
            ys_p = samp["value"].astype(float).values
            step_x: List[float] = []; step_y: List[float] = []
            n = len(xs_p); right_edge = float(self._n_candles - 1)
            for i in range(n):
                x0 = float(xs_p[i])
                x1 = float(xs_p[i + 1]) if i + 1 < n else right_edge
                step_x.extend([x0, x1]); step_y.extend([float(ys_p[i]), float(ys_p[i])])
            line.setData(x=step_x, y=step_y, connect="all")

        if want_range:
            _step("range_top", self._range_top_line)
            _step("range_bottom", self._range_bottom_line)
        else:
            self._range_top_line.setData([], []); self._range_bottom_line.setData([], [])
        if want_conf:
            _step_decreeped("range_top", self._conf_top_line)
            _step_decreeped("range_bottom", self._conf_bottom_line)
        else:
            self._conf_top_line.setData([], []); self._conf_bottom_line.setData([], [])

    def _refresh_divergence_only(self) -> None:
        """Render divergence triangles independently of the cctr fib overlay, for
        profiles (e.g. range_sfp) that want divergence WITHOUT the fib-pattern
        markers. Uses its own `_divonly_scatter` and the local CVD/OI computation,
        so it never touches the fragile _do_refresh_fib_zigzag control flow.

        No-op (and blanks) unless `divergence` is on AND `fib_zigzag` is off."""
        sc = self._divonly_scatter
        if sc is None:
            return
        # Clear any prior deviation-% labels up front so every early-return path
        # (disabled / no candles / zoomed out / no divergences) leaves none behind.
        self._clear_divonly_texts()
        if not (self._divergence_enabled() and not self._fib_zigzag_enabled()):
            sc.setData([], [])
            return
        if self._last_candles is None or self._last_candles.empty:
            sc.setData([], [])
            return
        # Hide when zoomed out too far (mirror the fib viewport guard).
        try:
            xr = self.ax_price.vb.viewRange()[0] if self.ax_price else None
        except Exception:
            xr = None
        if xr is not None and (xr[1] - xr[0]) > self._FIB_ZIGZAG_MAX_VIEWPORT:
            sc.setData([], [])
            return

        # Build per-bar CVD/OBV/OI arrays from the indicator panes (same source
        # the fib divergence uses), plus order-flow columns embedded in TR bars.
        indicators: Dict[str, np.ndarray] = {}
        try:
            if "cum_delta" in self._last_candles.columns:
                indicators["CVD"] = self._last_candles["cum_delta"].values.astype(np.float64)
            if "obv" in self._last_candles.columns:
                indicators["OBV"] = self._last_candles["obv"].values.astype(np.float64)
            _ID_TO_KEY = {"cvd": "CVD", "obv": "OBV", "open_interest": "OI"}
            _bar_ts_df: Optional[pd.DataFrame] = None
            for _ind_idx, _ind in enumerate(self.state.active_indicators):
                _ind_id = _ind.get("id", "")
                _key = _ID_TO_KEY.get(_ind_id)
                if _key is None or _key in indicators or _ind_idx not in self._last_ind_data:
                    continue
                _ind_df = self._last_ind_data[_ind_idx]
                if (_ind_df is None or _ind_df.empty
                        or "ts" not in _ind_df.columns or "value" not in _ind_df.columns):
                    continue
                if _bar_ts_df is None:
                    _bar_ts_df = pd.DataFrame({
                        "ts":      _to_naive_utc_dt(self._last_candles["ts"]),
                        "bar_idx": np.arange(len(self._last_candles)),
                    })
                _tol = pd.Timedelta("1h") if _ind_id == "open_interest" else pd.Timedelta("10min")
                _ind_right = pd.DataFrame({"ts": _to_naive_utc_dt(_ind_df["ts"]),
                                           _ind_id: _ind_df["value"].values})
                _aligned = pd.merge_asof(
                    _bar_ts_df.sort_values("ts"), _ind_right.sort_values("ts"),
                    on="ts", direction="nearest", tolerance=_tol,
                )
                _arr = np.full(len(self._last_candles), np.nan)
                _valid = _aligned[_ind_id].notna()
                if _valid.any():
                    _arr[_aligned.loc[_valid, "bar_idx"].values] = _aligned.loc[_valid, _ind_id].values
                    indicators[_key] = _arr
        except Exception:
            indicators = {}

        try:
            div = compute_divergence_pivots_multi(
                self._last_candles, indicators=indicators if indicators else None)
        except Exception:
            div = None
        if div is None or div.empty:
            sc.setData([], [])
            return

        highs  = self._last_candles["high"].values.astype(np.float64)
        lows   = self._last_candles["low"].values.astype(np.float64)
        n_bars = len(self._last_candles)
        if xr is not None:
            div = div[(div["bar_idx"] >= int(xr[0])) & (div["bar_idx"] <= int(xr[1]))]
        xs: List[float] = []; ys: List[float] = []; syms: List[str] = []
        for _, r in div.iterrows():
            idx = int(r["bar_idx"])
            if not (0 <= idx < n_bars):
                continue
            if r["side"] == "long":
                xs.append(float(idx)); ys.append(lows[idx] * (1.0 - 0.0005)); syms.append("t1")
            else:
                xs.append(float(idx)); ys.append(highs[idx] * (1.0 + 0.0005)); syms.append("t")
        if xs:
            sc.setData(x=xs, y=ys, symbol=syms, size=8,
                       pen=pg.mkPen(None), brush=pg.mkBrush("#ffff00"))
        else:
            sc.setData([], [])
            return

        # Deviation-% labels next to each triangle (the zigzag scale the divergence
        # came from). Only when zoomed in enough to be readable.
        if xr is not None and (xr[1] - xr[0]) > self._FIB_TEXT_MAX_VIEWPORT:
            return
        _font = QFont(); _font.setPointSize(7)
        for _, r in div.iterrows():
            idx = int(r["bar_idx"])
            if not (0 <= idx < n_bars):
                continue
            # All zigzag scales the divergence held at (e.g. "1/3/10") + channels.
            devs = str(r.get("deviation_pcts", "") or "") or f"{float(r.get('deviation_pct', 0.0)):g}"
            src = str(r.get("divergence", "") or "").lower()
            txt = f"{devs}% {src}".strip()
            if r["side"] == "long":
                y = lows[idx] * (1.0 - 0.0015); anchor = (0.5, 0)
            else:
                y = highs[idx] * (1.0 + 0.0015); anchor = (0.5, 1)
            ti = pg.TextItem(text=txt, color="#ffff00", anchor=anchor)
            ti.setFont(_font)
            ti.setPos(float(idx), y)
            ti.setZValue(62)
            self.ax_price.vb.addItem(ti)
            self._divonly_text_items.append(ti)

    def _clear_divonly_texts(self) -> None:
        for ti in self._divonly_text_items:
            try: self.ax_price.vb.removeItem(ti)
            except Exception: pass
        self._divonly_text_items = []

    def _do_refresh_fib_zigzag(self) -> None:
        """Update fib-zigzag scatter data. Items were already added to the ViewBox
        at _rebuild_plot time (same lifecycle as TradeOverlayRenderer).
        Only renders when viewport shows ≤ _FIB_ZIGZAG_MAX_VIEWPORT bars."""
        # Standalone divergence + zigzag overlays (decoupled): run on every refresh
        # path, self-gate on profile flags. Kept here so they share the same triggers
        # (candle change, viewport move, indicator update).
        self._refresh_divergence_only()
        self._refresh_zigzag_only()
        if self._last_candles is None or self._last_candles.empty:
            return
        if self._fib_long_scatter is None or self._fib_short_scatter is None:
            return

        # Per-profile gate: fib-zigzag is a cctr-only overlay. Blank + bail when
        # the active profile doesn't enable it (e.g. range_sfp, or no profile).
        if not self._fib_zigzag_enabled():
            self._blank_fib_scatters()
            return

        # Hide when zoomed out too far — signals would form a solid mass.
        try:
            xr = self.ax_price.vb.viewRange()[0] if self.ax_price else None
        except Exception:
            xr = None
        if xr is not None and (xr[1] - xr[0]) > self._FIB_ZIGZAG_MAX_VIEWPORT:
            self._blank_fib_scatters()
            for _sc in (self._zp_sfp_scatter, self._zp_abs_scatter,
                        self._zp_wall_scatter, self._zp_bigdelta_scatter,
                        self._zp_div_scatter):
                if _sc is not None:
                    _sc.setData([], [])
            self._clear_zp_texts()
            return

        # Cache key: skip full recompute when candles + indicators haven't changed.
        _ind_key = frozenset(
            ind.get("id", "") for ind in self.state.active_indicators
            if ind.get("id") in ("cvd", "obv", "open_interest")
        )
        _cache_hit = (
            id(self._last_candles) == self._fib_candles_id
            and _ind_key == self._fib_ind_keys
            and self._last_fib_sigs is not None
        )
        _skip_recompute = _cache_hit  # skip compute_*_multi; use cached DataFrames

        # Build per-bar indicator arrays for divergence detection.
        # CVD/OBV come from _last_ind_data (same data as the sep panels); OI too.
        # Fallback: cum_delta/obv embedded directly in TR bar candle columns.
        _indicators: Dict[str, np.ndarray] = {}
        if not _skip_recompute:
            try:
                if "cum_delta" in self._last_candles.columns:
                    _indicators["CVD"] = self._last_candles["cum_delta"].values.astype(np.float64)
                if "obv" in self._last_candles.columns:
                    _indicators["OBV"] = self._last_candles["obv"].values.astype(np.float64)

                # Read CVD / OBV / OI from indicator panel data if not already populated.
                _ID_TO_KEY = {"cvd": "CVD", "obv": "OBV", "open_interest": "OI"}
                _bar_ts_df: Optional[pd.DataFrame] = None  # lazy build
                for _ind_idx, _ind in enumerate(self.state.active_indicators):
                    _ind_id = _ind.get("id", "")
                    _key = _ID_TO_KEY.get(_ind_id)
                    if _key is None or _key in _indicators:
                        continue
                    if _ind_idx not in self._last_ind_data:
                        continue
                    _ind_df = self._last_ind_data[_ind_idx]
                    if (_ind_df is None or _ind_df.empty
                            or "ts" not in _ind_df.columns or "value" not in _ind_df.columns):
                        continue
                    if _bar_ts_df is None:
                        _bar_ts_df = pd.DataFrame({
                            "ts":      _to_naive_utc_dt(self._last_candles["ts"]),
                            "bar_idx": np.arange(len(self._last_candles)),
                        })
                    _tol = pd.Timedelta("1h") if _ind_id == "open_interest" else pd.Timedelta("10min")
                    # Normalize ind ts to naive UTC so merge_asof types match _bar_ts_df
                    _ind_ts_naive = _to_naive_utc_dt(_ind_df["ts"])
                    _ind_right = pd.DataFrame({"ts": _ind_ts_naive, _ind_id: _ind_df["value"].values})
                    _aligned = pd.merge_asof(
                        _bar_ts_df.sort_values("ts"),
                        _ind_right.sort_values("ts"),
                        on="ts", direction="nearest", tolerance=_tol,
                    )
                    _arr = np.full(len(self._last_candles), np.nan)
                    _valid = _aligned[_ind_id].notna()
                    if _valid.any():
                        _arr[_aligned.loc[_valid, "bar_idx"].values] = \
                            _aligned.loc[_valid, _ind_id].values
                        _indicators[_key] = _arr
            except Exception:
                _indicators = {}

        if not _skip_recompute:
            try:
                sigs = compute_fib_zigzag_signals_multi(
                    self._last_candles,
                    indicators=_indicators if _indicators else None,
                )
            except Exception as _e:
                return
            self._last_fib_sigs = sigs if not sigs.empty else None
            self._fib_candles_id = id(self._last_candles)
            self._fib_ind_keys   = _ind_key
        else:
            sigs = self._last_fib_sigs if self._last_fib_sigs is not None else pd.DataFrame()
        if sigs.empty:
            self._fib_long_scatter.setData([], [])
            self._fib_short_scatter.setData([], [])
            if self._fib_div_scatter is not None:
                self._fib_div_scatter.setData([], [])
            if self._fib_div_edge_scatter is not None:
                self._fib_div_edge_scatter.setData([], [])
            if self._fib_sr50_long_scatter is not None:
                self._fib_sr50_long_scatter.setData([], [])
            if self._fib_sr50_short_scatter is not None:
                self._fib_sr50_short_scatter.setData([], [])
            self._fib_div_pts = []
            self._fib_div_edge_pts = []
            self._clear_fib_texts()
            return

        # Filter to visible viewport
        if xr is not None:
            x_lo, x_hi = int(xr[0]), int(xr[1])
            sigs = sigs[(sigs["bar_idx"] >= x_lo) & (sigs["bar_idx"] <= x_hi)]

        highs  = self._last_candles["high"].values.astype(np.float64)
        lows   = self._last_candles["low"].values.astype(np.float64)
        n_bars = len(self._last_candles)
        long_sigs  = sigs[sigs["side"] == "long"]
        short_sigs = sigs[sigs["side"] == "short"]

        if not long_sigs.empty:
            idxs = long_sigs["bar_idx"].values[long_sigs["bar_idx"].values < n_bars]
            self._fib_long_scatter.setData(x=idxs.astype(np.float64),
                                           y=lows[idxs] * (1.0 - 0.0005),
                                           symbol="t1", size=8,
                                           pen=pg.mkPen(None), brush=pg.mkBrush("#00e5ff"))
        else:
            self._fib_long_scatter.setData([], [])

        if not short_sigs.empty:
            idxs = short_sigs["bar_idx"].values[short_sigs["bar_idx"].values < n_bars]
            self._fib_short_scatter.setData(x=idxs.astype(np.float64),
                                            y=highs[idxs] * (1.0 + 0.0005),
                                            symbol="t", size=8,
                                            pen=pg.mkPen(None), brush=pg.mkBrush("#ff4dff"))
        else:
            self._fib_short_scatter.setData([], [])

        # Pre-compute SR50 signals here so overlap detection is available for CCTR labels.
        if not _skip_recompute:
            try:
                _sr50_all = compute_fib50_sr_signals_multi(
                    self._last_candles,
                    indicators=_indicators if _indicators else None,
                )
            except Exception:
                _sr50_all = None
        else:
            _sr50_all = self._last_fib_sr50_sigs
        # Viewport-filter sr50 (mirrors sigs viewport filter above)
        _sr50_vp = _sr50_all
        if xr is not None and _sr50_all is not None and not _sr50_all.empty:
            _sr50_vp = _sr50_all[
                (_sr50_all["bar_idx"] >= int(xr[0])) &
                (_sr50_all["bar_idx"] <= int(xr[1]))
            ]
        # Overlap: same (bar_idx, side) present in both CCTR and SR50 viewport sets
        _sigs_keys = set(zip(sigs["bar_idx"], sigs["side"])) if not sigs.empty else set()
        _sr50_keys_vp = (
            set(zip(_sr50_vp["bar_idx"], _sr50_vp["side"]))
            if (_sr50_vp is not None and not _sr50_vp.empty)
            else set()
        )
        _overlap_set = _sigs_keys & _sr50_keys_vp

        # Text labels — only shown when ≤ _FIB_TEXT_MAX_VIEWPORT bars visible.
        _show_text = (xr is None or (xr[1] - xr[0]) <= self._FIB_TEXT_MAX_VIEWPORT)
        if not _show_text:
            self._clear_fib_texts()
            self._fib_text_xr = None
        else:
            _text_xr_moved = (
                self._fib_text_xr is None or xr is None
                or abs(xr[0] - self._fib_text_xr[0]) > 0.08 * (xr[1] - xr[0])
                or abs(xr[1] - self._fib_text_xr[1]) > 0.08 * (xr[1] - xr[0])
            )
            if _cache_hit and not _text_xr_moved:
                _show_text = False  # texts still valid — skip rebuild
            else:
                self._fib_text_xr = tuple(xr) if xr else None
                self._clear_fib_texts()

        # CCTR text labels — pixel-aware deduplication, no DIV second line
        try:
            _vb_width_px = self.ax_price.vb.width()
            _xr_span     = (xr[1] - xr[0]) if xr else 200
            _px_per_bar  = _vb_width_px / max(1.0, _xr_span)
            _min_bar_gap = max(1, int(self._FIB_LABEL_MIN_PX / _px_per_bar))
        except Exception:
            _min_bar_gap = 15
        _last_label_bar: Dict[str, int] = {"long": -9999, "short": -9999}
        _font     = QFont("Helvetica", 9)
        _font_div = QFont("Helvetica", 8)
        _sigs_for_text = sigs if _show_text else sigs.iloc[0:0]
        for _, row in _sigs_for_text.iterrows():
            idx  = int(row["bar_idx"])
            side = row["side"]
            if idx >= n_bars:
                continue
            if idx - _last_label_bar[side] < _min_bar_gap:
                continue
            _last_label_bar[side] = idx
            _zone_str    = str(row.get("fib_level_label") or "")
            _level_lines = row.get("level_lines") or []
            _level_block = "\n".join(_level_lines) if _level_lines else f"{row['deviation_pct']:.1f}%"
            if (idx, side) in _overlap_set:
                _sr_rows = (_sr50_vp[
                    (_sr50_vp["bar_idx"] == idx) & (_sr50_vp["side"] == side)
                ] if _sr50_vp is not None and not _sr50_vp.empty else pd.DataFrame())
                if not _sr_rows.empty:
                    _sr_r     = _sr_rows.iloc[0]
                    _sr_str   = str(_sr_r.get("sr_strength") or "SR")
                    _flip_tag = "\nSR Flip" if _sr_r.get("sr_flip") else ""
                else:
                    _sr_str = "SR"; _flip_tag = ""
                label = f"{_sr_str}{_flip_tag}\n{_level_block}"
            else:
                label = f"{_zone_str}\n{_level_block}" if _zone_str else _level_block
            if row.get("eon_sl"):
                label = f"Eon SL\n{label}"
            if side == "long":
                y      = lows[idx]  * (1.0 - 0.0015)
                color  = "#00e5ff"
                anchor = (0.5, 0)
            else:
                y      = highs[idx] * (1.0 + 0.0015)
                color  = "#ff4dff"
                anchor = (0.5, 1)
            ti = pg.TextItem(text=label, color=color, anchor=anchor)
            ti.setFont(_font)
            ti.setPos(float(idx), y)
            ti.setZValue(62)
            self.ax_price.vb.addItem(ti)
            self._fib_text_items.append(ti)

        # ── Standalone DIV pivot triangles ──────────────────────────────
        # Yellow up/down triangles at zigzag pivot bars where CVD/OBV/OI diverges.
        # Independent of CCTR fib pattern — placed directly at the pivot.
        try:
            div_pivots = compute_divergence_pivots_multi(
                self._last_candles,
                indicators=_indicators if _indicators else None,
            )
        except Exception:
            div_pivots = None

        if div_pivots is not None and not div_pivots.empty and self._fib_div_scatter is not None:
            # Build edge-indicator pts from ALL divergences (no x-filter, one per pivot).
            _edge_pts: List[Tuple[float, float, str]] = []
            for _, _er in div_pivots.iterrows():
                _ei = int(_er["bar_idx"])
                if _ei < n_bars:
                    if _er["side"] == "long":
                        _edge_pts.append((float(_ei), lows[_ei] * (1.0 - 0.0005), "t1"))
                    else:
                        _edge_pts.append((float(_ei), highs[_ei] * (1.0 + 0.0005), "t"))
            self._fib_div_edge_pts = _edge_pts

            if xr is not None:
                div_pivots = div_pivots[
                    (div_pivots["bar_idx"] >= int(xr[0])) &
                    (div_pivots["bar_idx"] <= int(xr[1]))
                ]
            all_x: List[float] = []
            all_y: List[float] = []
            all_sym: List[str] = []
            for _, r in div_pivots.iterrows():
                idx      = int(r["bar_idx"])
                confirm  = int(r.get("confirm_bar",    idx))
                prev_bar = int(r.get("prev_pivot_bar", idx))
                if idx >= n_bars:
                    continue
                if r["side"] == "long":
                    y_val = lows[idx]  * (1.0 - 0.0005)
                    sym   = "t1"
                else:
                    y_val = highs[idx] * (1.0 + 0.0005)
                    sym   = "t"
                if 0 <= idx < n_bars:
                    all_x.append(float(idx))
                    all_y.append(y_val)
                    all_sym.append(sym)
            self._fib_div_pts = list(zip(all_x, all_y, all_sym))
            if all_x:
                self._fib_div_scatter.setData(
                    x=all_x, y=all_y, symbol=all_sym, size=8,
                    pen=pg.mkPen(None), brush=pg.mkBrush("#ffff00"),
                )
            else:
                self._fib_div_scatter.setData([], [])
                self._fib_div_edge_pts = []
            self._on_price_range_changed()

            # DIV labels: two-line "N3 0.5%\nDIV CVD", pixel-aware gap
            _last_div_bar: Dict[str, int] = {"long": -9999, "short": -9999}
            _div_for_text = div_pivots if _show_text else div_pivots.iloc[0:0]
            for _, row in _div_for_text.iterrows():
                idx  = int(row["bar_idx"])
                side = row["side"]
                if idx >= n_bars:
                    continue
                if idx - _last_div_bar[side] < _min_bar_gap:
                    continue
                _last_div_bar[side] = idx
                label = f"N{int(row['zigzag_n'])} {row['deviation_pct']:.1f}%\nDIV {row['divergence']}"
                if side == "long":
                    y      = lows[idx]  * (1.0 - 0.0025)
                    color  = "#ffff00"
                    anchor = (0.5, 0)
                else:
                    y      = highs[idx] * (1.0 + 0.0025)
                    color  = "#ffff00"
                    anchor = (0.5, 1)
                ti = pg.TextItem(text=label, color=color, anchor=anchor)
                ti.setFont(_font_div)
                ti.setPos(float(idx), y)
                ti.setZValue(62)
                self.ax_price.vb.addItem(ti)
                self._fib_div_text_items.append(ti)
        elif self._fib_div_scatter is not None:
            self._fib_div_scatter.setData([], [])
            self._fib_div_pts = []
            if self._fib_div_edge_scatter is not None:
                self._fib_div_edge_scatter.setData([], [])

        # ── 50% SR signals ─────────────────────────────────────────────
        if self._fib_sr50_long_scatter is None or self._fib_sr50_short_scatter is None:
            return
        # Use the pre-computed viewport-filtered sr50 from above (avoids double computation).
        sr50_sigs = _sr50_vp
        self._last_fib_sr50_sigs = (
            _sr50_all if (_sr50_all is not None and not _sr50_all.empty) else None
        )

        if sr50_sigs is None or sr50_sigs.empty:
            self._fib_sr50_long_scatter.setData([], [])
            self._fib_sr50_short_scatter.setData([], [])
            return

        # Remove overlapping rows — those bars already show a CCTR triangle with merged label.
        if _overlap_set:
            sr50_sigs = sr50_sigs[
                ~sr50_sigs.apply(lambda r: (r["bar_idx"], r["side"]) in _overlap_set, axis=1)
            ]

        sr50_long  = sr50_sigs[sr50_sigs["side"] == "long"]
        sr50_short = sr50_sigs[sr50_sigs["side"] == "short"]

        if not sr50_long.empty:
            idxs = sr50_long["bar_idx"].values[sr50_long["bar_idx"].values < n_bars]
            self._fib_sr50_long_scatter.setData(
                x=idxs.astype(np.float64),
                y=lows[idxs] * (1.0 - 0.0005),
                symbol="t1", size=8,
                pen=pg.mkPen(None), brush=pg.mkBrush("#00e5ff"),
            )
        else:
            self._fib_sr50_long_scatter.setData([], [])

        if not sr50_short.empty:
            idxs = sr50_short["bar_idx"].values[sr50_short["bar_idx"].values < n_bars]
            self._fib_sr50_short_scatter.setData(
                x=idxs.astype(np.float64),
                y=highs[idxs] * (1.0 + 0.0005),
                symbol="t", size=8,
                pen=pg.mkPen(None), brush=pg.mkBrush("#ff4dff"),
            )
        else:
            self._fib_sr50_short_scatter.setData([], [])

        # SR50 text labels — skip bars whose label was merged into the CCTR label above
        _last_sr50_bar: Dict[str, int] = {"long": -9999, "short": -9999}
        _sr50_for_text = sr50_sigs if _show_text else sr50_sigs.iloc[0:0]
        for _, row in _sr50_for_text.iterrows():
            idx  = int(row["bar_idx"])
            side = row["side"]
            if idx >= n_bars:
                continue
            if (idx, side) in _overlap_set:
                continue  # label already in CCTR entry
            if idx - _last_sr50_bar[side] < _min_bar_gap:
                continue
            _last_sr50_bar[side] = idx
            _sr_strength_tag = str(row.get("sr_strength") or "SR")
            _sr_flip_tag     = "\nSR Flip" if row.get("sr_flip") else ""
            label = f"{_sr_strength_tag}{_sr_flip_tag}\n{row['deviation_pct']:.1f}% {int(row['sr_count'])}T"
            if side == "long":
                y      = lows[idx]  * (1.0 - 0.0015)
                color  = "#00e5ff"
                anchor = (0.5, 0)
            else:
                y      = highs[idx] * (1.0 + 0.0015)
                color  = "#ff4dff"
                anchor = (0.5, 1)
            ti = pg.TextItem(text=label, color=color, anchor=anchor)
            ti.setFont(_font)
            ti.setPos(float(idx), y)
            ti.setZValue(62)
            self.ax_price.vb.addItem(ti)
            self._fib_text_items.append(ti)

    def _refresh_vwap_avwap(self) -> None:
        """Compute and render VWAP / anchored-VWAP overlays from _last_candles."""
        for item in self._vwap_items:
            try:
                self.ax_price.vb.removeItem(item)
            except Exception:
                pass
        self._vwap_items = []

        if self._last_candles is None or self.ax_price is None:
            return

        active_ids = {ind.get("id") for ind in self.state.active_indicators}
        need_vwap  = "vwap"  in active_ids
        need_avwap = "avwap" in active_ids
        if not need_vwap and not need_avwap:
            return

        df     = self._last_candles
        n      = len(df)
        if n < 2:
            return

        try:
            highs  = df["high"].values.astype(np.float64)
            lows   = df["low"].values.astype(np.float64)
            closes = df["close"].values.astype(np.float64)
            vols   = df["volume"].values.astype(np.float64)
        except (KeyError, Exception):
            return

        tp     = (highs + lows + closes) / 3.0
        tp_vol = tp * vols
        xs     = np.arange(n, dtype=np.float64)

        if need_vwap:
            try:
                date_groups = pd.to_datetime(df["ts"]).dt.date
                cum_tpv = pd.Series(tp_vol).groupby(date_groups).cumsum().values
                cum_vol = pd.Series(vols).groupby(date_groups).cumsum().values
                with np.errstate(divide="ignore", invalid="ignore"):
                    vwap_vals = np.where(cum_vol > 0, cum_tpv / cum_vol, np.nan)
                vwap_item = pg.PlotDataItem(
                    x=xs, y=vwap_vals,
                    pen=pg.mkPen("#88bbff", width=1.5),
                    connect="finite", skipFiniteCheck=True,
                )
                vwap_item.setZValue(5)
                self.ax_price.vb.addItem(vwap_item, ignoreBounds=True)
                self._vwap_items.append(vwap_item)
            except Exception:
                pass

        if need_avwap:
            try:
                from fib_zigzag import _build_zigzag
                _AVWAP_DEV = 3.0
                zigzag = _build_zigzag(highs, lows, n, _AVWAP_DEV)

                try:
                    xr = self.ax_price.vb.viewRange()[0]
                    x_lo = max(0, int(xr[0]) - 50)
                    x_hi = int(xr[1])
                except Exception:
                    x_lo, x_hi = 0, n

                pivot_bars = [ev_idx for ev_idx, _, _, _ in zigzag if x_lo <= ev_idx <= x_hi]

                cum_tpv_g = np.cumsum(tp_vol)
                cum_vol_g = np.cumsum(vols)

                for p_bar in pivot_bars:
                    prev_cum_tpv = cum_tpv_g[p_bar - 1] if p_bar > 0 else 0.0
                    prev_cum_vol = cum_vol_g[p_bar - 1] if p_bar > 0 else 0.0
                    seg_tpv = cum_tpv_g - prev_cum_tpv
                    seg_vol = cum_vol_g - prev_cum_vol
                    avwap_vals = np.full(n, np.nan)
                    with np.errstate(divide="ignore", invalid="ignore"):
                        avwap_vals[p_bar:] = np.where(
                            seg_vol[p_bar:] > 0,
                            seg_tpv[p_bar:] / seg_vol[p_bar:],
                            np.nan,
                        )
                    avwap_item = pg.PlotDataItem(
                        x=xs, y=avwap_vals,
                        pen=pg.mkPen("#ffaa44", width=1, style=Qt.PenStyle.DotLine),
                        connect="finite", skipFiniteCheck=True,
                    )
                    avwap_item.setZValue(4)
                    self.ax_price.vb.addItem(avwap_item, ignoreBounds=True)
                    self._vwap_items.append(avwap_item)
            except Exception:
                pass

    def _refresh_daily_profile(self) -> None:
        """Render the daily-profile context scorecard for the most-recent day.

        The VAH/VAL/POC + single-print rays are drawn by the descriptor-based
        BatchedLevelRenderer (see _plot_indicators). This adds only the context
        text box (label / score / shape + reasons), colored by bias sign.
        """
        for item in self._daily_profile_items:
            try:
                self.ax_price.vb.removeItem(item)
            except Exception:
                pass
        self._daily_profile_items = []

        if self.ax_price is None:
            return

        # Locate the active daily_profile indicator and its loaded frame.
        idx = next(
            (k for k, ind in enumerate(self.state.active_indicators)
             if ind.get("id") == "daily_profile" and ind.get("visible", True)),
            None,
        )
        if idx is None:
            return
        df = (self._last_ind_data or {}).get(idx)
        if df is None or getattr(df, "empty", True) or "context_label" not in df.columns:
            return

        try:
            latest_ts = df["ts"].max()
            row = df[df["ts"] == latest_ts].iloc[0]
            score = int(row.get("context_score") or 0)
            label = str(row.get("context_label") or "")
            shape = str(row.get("profile_shape") or "")
            reasons = str(row.get("context_reasons") or "")
        except Exception:
            return

        color = "#26a69a" if score > 0 else "#ef5350" if score < 0 else "#aaaaaa"
        day_str = pd.Timestamp(latest_ts).strftime("%Y-%m-%d")
        text = (f"Daily Profile {day_str}\n"
                f"{label}  ({score:+d})   shape={shape}")
        if reasons:
            text += "\n" + "\n".join(reasons.split("; "))

        try:
            vr = self.ax_price.vb.viewRange()
            x_right, y_top = vr[0][1], vr[1][1]
            ti = pg.TextItem(text=text, color=color, anchor=(1, 0),
                             fill=pg.mkBrush(0, 0, 0, 160))
            ti.setZValue(20)
            ti.setPos(x_right, y_top)
            self.ax_price.vb.addItem(ti, ignoreBounds=True)
            self._daily_profile_items.append(ti)
        except Exception:
            pass

    def _on_price_range_changed(self, *_):
        """Update edge-indicator scatter for DIV triangles that fall outside the viewport."""
        if self._fib_div_edge_scatter is None:
            return
        if not self._fib_div_edge_pts:
            self._fib_div_edge_scatter.setData([], [])
            return
        try:
            vr  = self.ax_price.vb.viewRange()
            x_min, x_max = vr[0][0], vr[0][1]
            y_min, y_max = vr[1][0], vr[1][1]
        except Exception:
            return
        if y_max <= y_min or x_max <= x_min:
            return
        y_margin = (y_max - y_min) * 0.003
        x_margin = (x_max - x_min) * 0.015
        ex: List[float] = []
        ey: List[float] = []
        esym: List[str] = []
        for x, y, _sym in self._fib_div_edge_pts:
            if y_min <= y <= y_max:
                continue  # in y range — shown by main scatter
            # Clamp x to visible x range so the edge marker is always on-screen
            cx = max(x_min + x_margin, min(x_max - x_margin, x))
            if y > y_max:
                ex.append(cx); ey.append(y_max - y_margin)
                esym.append("t")    # downward — signal is above
            else:
                ex.append(cx); ey.append(y_min + y_margin)
                esym.append("t1")   # upward — signal is below
        if ex:
            self._fib_div_edge_scatter.setData(
                x=ex, y=ey, symbol=esym, size=7,
                pen=pg.mkPen("#ffff00", width=1),
                brush=pg.mkBrush(None),
            )
        else:
            self._fib_div_edge_scatter.setData([], [])

    # ── Candle plotting ──────────────────────────────────

    def _plot_candles(self, df):
        if not self.ax_price or not self._lv_candles: return
        self._seq_mode = False; self._candle_count = 0
        self._real_epochs_ns = None; self._idx_to_real_ts = {}; self._seq_candles = None

        n_new = len(df)
        needs_full = (
            self._prepared_ohlcv is None
            or n_new < self._prepared_n
            or self._needs_full_refresh
        )

        if needs_full:
            ohlcv = df.copy()
            if "ts" in ohlcv.columns:
                ohlcv["ts"] = _to_naive_utc_dt(ohlcv["ts"])
                ohlcv = ohlcv.rename(columns={"ts": "time"}).reset_index(drop=True)
            self._prepared_ohlcv = ohlcv
            self._prepared_n = n_new
        elif n_new > self._prepared_n:
            tail = df.iloc[self._prepared_n:].copy()
            if "ts" in tail.columns:
                tail["ts"] = _to_naive_utc_dt(tail["ts"])
                tail = tail.rename(columns={"ts": "time"})
            self._prepared_ohlcv = pd.concat(
                [self._prepared_ohlcv, tail], ignore_index=True
            )
            self._prepared_n = n_new
        elif n_new > 0 and self._prepared_ohlcv is not None:
            # Same count — last candle may have updated OHLC (live candle)
            last = df.iloc[-1:].copy()
            if "ts" in last.columns:
                last["ts"] = _to_naive_utc_dt(last["ts"])
                last = last.rename(columns={"ts": "time"})
            self._prepared_ohlcv.iloc[-1] = last.iloc[0]

        ohlcv = self._prepared_ohlcv
        if ohlcv is None or ohlcv.empty:
            return

        if "time" in ohlcv.columns:
            new_n = len(ohlcv)
            if self._n_candles != new_n or self._candle_ns is None:
                self._candle_ns = ohlcv["time"].values.astype("datetime64[ns]").astype(np.int64)
                self._n_candles = new_n
        else:
            self._candle_ns = np.array([], dtype=np.int64)
            self._n_candles = 0

        try:
            ochl = ohlcv[['time','open','close','high','low']]
            _vprint(f"[ChartWidget] _plot_candles: {len(ochl)} bars, "
                  f"price [{ochl['low'].min():.0f}–{ochl['high'].max():.0f}]")

            self._lv_candles.candlestick_ochl(ochl, ax=self.ax_price)
            if not self._candle_item_exists:
                self._candle_item_exists = True
                self._new_items_created = True
                _vprint(f"[ChartWidget]   ✅ Candle item created ({len(ochl)} bars)")
                # Defer a full-range auto-fit so the chart's default view shows
                # all candles, not just the most recent ~200. Runs after the
                # current update cycle so finplot's internal range setup is done.
                try:
                    from PyQt6.QtCore import QTimer
                    def _fit_view():
                        if not self.ax_price:
                            return
                        # Use explicit X range over the candle index span — robust
                        # against finplot's internal time-mode coord quirks.
                        try:
                            self.ax_price.vb.setXRange(0, max(1, self._n_candles - 1), padding=0.02)
                        except Exception:
                            pass
                        # Y auto-fit so candles use the full price range.
                        try:
                            self.ax_price.vb.enableAutoRange(pg.ViewBox.YAxis, True)
                        except Exception:
                            pass
                        # Force trade markers to repush against the new viewport
                        # (their viewport-filter caches the prior range).
                        if self._trade_renderer is not None:
                            try:
                                self._trade_renderer._last_pushed_range = None
                                self._trade_renderer._push_visible_markers()
                            except Exception:
                                pass
                    QTimer.singleShot(200, _fit_view)
                except Exception:
                    pass

            if self.state.show_volume and 'volume' in ohlcv.columns and self.ax_vol and self._lv_volume:
                ocv = ohlcv[['time','open','close','volume']]
                self._lv_volume.volume_ocv(ocv, ax=self.ax_vol)
        except RuntimeError as e:
            _vprint(f"[ChartWidget] ❌ RuntimeError: {e}, rebuilding")
            self._prepared_ohlcv = None
            self._prepared_n = 0
            self._rebuild_plot(self._current_sep_keys)
            self._plot_candles(df); return

        if self.ax_price.vb.datasrc is not None:
            sc = self.ax_price.vb.datasrc.scale_cols
            _vprint(f"[ChartWidget]   scale_cols={sc} (should be OHLC indices only)")

        try:
            for item in list(self.ax_price.items):
                if isinstance(item, fplt.FinPlotItem) and hasattr(item, 'datasrc') and item.datasrc is not None:
                    if item.datasrc.is_sparse:
                        _vprint(f"[ChartWidget] PERF: forcing is_sparse=False on {type(item).__name__}")
                        item.datasrc.is_sparse = False
            if self.ax_vol:
                for item in list(self.ax_vol.items):
                    if isinstance(item, fplt.FinPlotItem) and hasattr(item, 'datasrc') and item.datasrc is not None:
                        if item.datasrc.is_sparse:
                            item.datasrc.is_sparse = False
        except Exception as e:
            _vprint(f"[ChartWidget] is_sparse patch error: {e}")

        if not ohlcv.empty and 'time' in ohlcv.columns:
            try:
                n = len(ohlcv)
                right_pad = max(n * 0.10, 50)
                x_max = float(n) + right_pad
                for _, ax in self._all_axes():
                    try: ax.vb.setLimits(xMax=x_max)
                    except: pass
            except Exception:
                pass

        self.lbl_status.setText(f"📊 {self.state.symbol} @ {self.state.interval} — {len(df)} candles")

    def _redraw_markers(self):
        pass

    # ── Indicator overlays ───────────────────────────────

    def _plot_indicators(self, ind_data_map):
        if not self.ax_price: return
        ao: Set[str] = set(); asep: Dict[str,Set[str]] = {}
        inds = self.state.active_indicators

        _vprint(f"[ChartWidget] _plot_indicators: {len(ind_data_map)} data frames, "
              f"{len(inds)} active indicators, "
              f"sep_axes={list(self._sep_axes.keys())}")

        latest_x = None
        if self._last_candles is not None and not self._last_candles.empty:
            latest_x = (self._candle_count - 1) if self._seq_mode \
                        else _to_naive_utc_dt(self._last_candles["ts"]).max()

        all_level_data: List[Dict[str, Any]] = []
        price_vb = self.ax_price.vb

        for idx, df in ind_data_map.items():
            if idx >= len(inds): continue
            ind = inds[idx]
            if not ind.get("visible", True): continue
            iid = ind["id"]; pane = ind.get("pane","overlay")
            nm = _indicator_display_name(ind); clr = PALETTE[idx % len(PALETTE)]

            n_rows = len(df) if df is not None else 0
            _vprint(f"[ChartWidget]   [{idx}] {iid} nm='{nm}' pane={pane} rows={n_rows} "
                  f"cols={list(df.columns) if df is not None else []}")

            # Change 3: skip if data unchanged (fingerprint check)
            last_ts = None
            if n_rows > 0 and df is not None and "ts" in df.columns:
                try: last_ts = df["ts"].iloc[-1]
                except Exception: pass
            fp = (n_rows, str(last_ts))
            if fp == self._ind_fingerprints.get(idx):
                # Mark items as active so they aren't cleaned up.
                # Must produce the SAME keys the rendering path uses.
                ik_base = f"i{idx}_{nm}"

                if pane == "separate":
                    asep.setdefault(nm, set()).add(ik_base)
                elif df is not None and "pivot_kind" in df.columns:
                    # Pivot indicator: enumerate catalog line descriptors
                    # to reconstruct the per-descriptor keys.
                    desc_check = get_indicator_descriptor(iid)
                    lines_check = desc_check.get("output", {}).get("lines", []) if desc_check else []
                    if lines_check:
                        for li_c, ld_c in enumerate(lines_check):
                            ld_name_c = ld_c.get("name", f"sub{li_c}")
                            ao.add(f"{ik_base}_{ld_name_c}")
                    else:
                        # No catalog — legacy scatter naming
                        ao.add(f"{ik_base}_H")
                        ao.add(f"{ik_base}_L")
                else:
                    ao.add(ik_base)
                continue
            self._ind_fingerprints[idx] = fp

            ls = get_level_render_spec(iid)
            if ls is not None:
                level_entries = self._prepare_level_data(idx, iid, df, ind.get("params",{}), ls)
                all_level_data.extend(level_entries)
                _vprint(f"[ChartWidget]     → level path: {len(level_entries)} entries "
                      f"(total={len(all_level_data)})")
                continue

            desc = get_indicator_descriptor(iid)
            if desc:
                ll = desc.get("output",{}).get("lines",[])
                if ll and ll[0].get("color"): clr = ll[0]["color"]

            if pane == "separate":
                ax = self._sep_axes.get(nm)
                if ax is None:
                    _vprint(f"[ChartWidget]   ⚠️  No sep axis for '{nm}'! "
                          f"Available: {list(self._sep_axes.keys())} — SKIPPING")
                    continue
            else:
                ax = self.ax_price

            if not ax:
                _vprint(f"[ChartWidget]   ⚠️  ax is None for [{idx}] {iid} — SKIPPING")
                continue

            if "pivot_kind" in df.columns and "is_high" in df.columns and "value" in df.columns:
                p = self._prepare_indexed(df)
                if p.empty or "value" not in p.columns:
                    continue

                # Read catalog line descriptors for this indicator
                desc = get_indicator_descriptor(iid)
                lines_desc = desc.get("output", {}).get("lines", []) if desc else []

                if not lines_desc:
                    # No catalog entry — legacy scatter fallback
                    lines_desc = [
                        {"name": "H", "line_type": "scatter", "color": "#FF5252",
                         "pivot_kinds": None, "line_width": 1},
                        {"name": "L", "line_type": "scatter", "color": "#69F0AE",
                         "pivot_kinds": None, "line_width": 1},
                    ]

                for li, ld in enumerate(lines_desc):
                    lt = (ld.get("line_type") or "scatter").lower()
                    ld_name = ld.get("name", f"sub{li}")
                    ld_color = ld.get("color") or clr
                    ld_width = ld.get("line_width") or 1.5
                    ld_pivot_kinds = ld.get("pivot_kinds")  # e.g. ["high","low"] or ["range_top"]
                    ld_step = ld.get("step_mode")  # e.g. "end" for step overlays

                    ik = f"i{idx}_{nm}_{ld_name}"

                    # Filter pivots to this line's allowed kinds
                    if ld_pivot_kinds and "pivot_kind" in p.columns:
                        allowed = set(ld_pivot_kinds)
                        sub = p[p["pivot_kind"].isin(allowed)]
                    else:
                        sub = p

                    if sub.empty:
                        continue

                    sub = sub.sort_index()  # time-sorted
                    val_series = sub["value"].dropna()
                    if val_series.empty:
                        continue

                    ts_index = val_series.index
                    x = self._ts_to_candle_x(ts_index)
                    y = val_series.values.astype(np.float64)

                    if lt == "line":
                        # ── Connected polyline (zigzag main line) ──
                        # Use PlotCurveItem: lighter than PlotDataItem,
                        # no scatter/downsample overhead, connect='all'
                        # skips the NaN-on-Qt bug (pyqtgraph #1057).
                        ao.add(ik)
                        pen = pg.mkPen(color=ld_color, width=ld_width,
                                       style=Qt.PenStyle.SolidLine)

                        if ik in self._overlay_items:
                            item = self._overlay_items[ik]
                            if isinstance(item, pg.PlotCurveItem):
                                item.setData(x=x, y=y, pen=pen)
                            else:
                                try: price_vb.removeItem(item)
                                except Exception: pass
                                new_item = pg.PlotCurveItem(
                                    x=x, y=y, pen=pen,
                                    connect='all', skipFiniteCheck=True,
                                )
                                new_item.setZValue(Z_OVERLAY_PG)
                                price_vb.addItem(new_item, ignoreBounds=True)
                                self._overlay_items[ik] = new_item
                        else:
                            new_item = pg.PlotCurveItem(
                                x=x, y=y, pen=pen,
                                connect='all', skipFiniteCheck=True,
                            )
                            new_item.setZValue(Z_OVERLAY_PG)
                            price_vb.addItem(new_item, ignoreBounds=True)
                            self._overlay_items[ik] = new_item
                            self._new_items_created = True
                            self._ensure_legend(self.ax_price)
                            try:
                                self.ax_price.legend.addItem(new_item, name=nm)
                            except Exception:
                                pass

                        _vprint(f"[ChartWidget]     ✅ polyline '{ik}' "
                              f"({len(x)} pivots, color={ld_color})")

                    elif lt == "step":
                        # ── Step curve (zigzag_range top/bottom) ──
                        ao.add(ik)

                        # Extend to current candle so the step doesn't
                        # stop short at the last pivot
                        last_x = self._last_candle_x()
                        if len(x) > 0 and last_x > x[-1]:
                            x = np.append(x, last_x)
                            y = np.append(y, y[-1])

                        step_mode = ld_step or 'right'
                        pen = pg.mkPen(color=ld_color, width=ld_width,
                                       style=_pg_line_style(
                                           ld.get("line_style", "dashed")))

                        if ik in self._overlay_items:
                            item = self._overlay_items[ik]
                            if isinstance(item, pg.PlotCurveItem):
                                item.setData(x=x, y=y, pen=pen,
                                             stepMode=step_mode)
                            else:
                                try: price_vb.removeItem(item)
                                except Exception: pass
                                new_item = pg.PlotCurveItem(
                                    x=x, y=y, pen=pen, stepMode=step_mode,
                                )
                                new_item.setZValue(Z_OVERLAY_PG)
                                price_vb.addItem(new_item, ignoreBounds=True)
                                self._overlay_items[ik] = new_item
                        else:
                            new_item = pg.PlotCurveItem(
                                x=x, y=y, pen=pen, stepMode=step_mode,
                            )
                            new_item.setZValue(Z_OVERLAY_PG)
                            price_vb.addItem(new_item, ignoreBounds=True)
                            self._overlay_items[ik] = new_item
                            self._new_items_created = True

                        _vprint(f"[ChartWidget]     ✅ step '{ik}' "
                              f"({len(x)} pts, color={ld_color})")

                    else:
                        # ── Scatter markers (divergence, or fallback) ──
                        ao.add(ik)
                        if ld_pivot_kinds:
                            # Use catalog color; determine symbol from
                            # whether these are highs or lows
                            has_high = any(k in (ld_pivot_kinds or [])
                                          for k in ("high","main_high",
                                                    "bear_div_cvd","bear_div_obv",
                                                    "bear_div_delta","bear_div_vol",
                                                    "bear_div_oi"))
                            scatter_style = "v" if has_high else "^"
                        else:
                            scatter_style = "o"

                        if ik in self._overlay_items:
                            self._overlay_items[ik].update_data(val_series)
                        else:
                            self._overlay_items[ik] = fplt.plot(
                                val_series, ax=ax, color=ld_color,
                                style=scatter_style, width=1,
                                legend=f"{nm} {ld_name}", zoomscale=False,
                            )
                            self._new_items_created = True

                        _vprint(f"[ChartWidget]     ✅ scatter '{ik}' "
                              f"({len(val_series)} pts)")

            elif "value" in df.columns:
                p = self._prepare_indexed(df); ik = f"i{idx}_{nm}"
                val_series = p["value"].dropna()
                _vprint(f"[ChartWidget]     plotting {len(val_series)} points as "
                      f"{'sep' if pane == 'separate' else 'overlay'}, "
                      f"range=[{val_series.min():.2f}–{val_series.max():.2f}]"
                      if not val_series.empty else
                      f"[ChartWidget]     ⚠️  all NaN after prepare!")
                if val_series.empty:
                    continue

                if pane == "separate":
                    asep.setdefault(nm,set()).add(ik); d = self._sep_items.setdefault(nm,{})
                    if ik in d:
                        d[ik].update_data(p["value"])
                    else:
                        d[ik] = fplt.plot(p["value"], ax=ax, color=clr, width=1, legend=nm)
                        self._new_items_created = True
                        _vprint(f"[ChartWidget]     ✅ created sep plot item '{ik}'")
                        # PERF: auto-downsample at paint time. With 49k+ points
                        # per indicator and 4 panes, painting all points each
                        # frame is the dominant pan-lag source. Peak-mode
                        # downsampling preserves spike preservation while
                        # cutting per-frame work ~25x at our zoom levels.
                        try:
                            inner = getattr(d[ik], "item", None) or d[ik]
                            # pyqtgraph API differs across versions — try peak
                            # mode then fall back to auto-only.
                            if hasattr(inner, "setDownsampling"):
                                try:
                                    inner.setDownsampling(auto=True, method="peak")
                                except TypeError:
                                    try:
                                        inner.setDownsampling(ds=True, auto=True)
                                    except TypeError:
                                        inner.setDownsampling(True)
                            if hasattr(inner, "setClipToView"):
                                inner.setClipToView(True)
                        except Exception as e:
                            _vprint(f"[ChartWidget]     ⚠️ downsample setup failed: {e}")
                    try:
                        ymin, ymax = float(val_series.min()), float(val_series.max())
                        if ymax > ymin:
                            pad = (ymax - ymin) * 0.05
                            ax.vb.setYRange(ymin - pad, ymax + pad, padding=0)
                    except Exception:
                        pass
                else:
                    ao.add(ik)
                    n_points = len(val_series)
                    is_step = iid in STEP_OVERLAY_IDS
                    ts_index = p.index
                    x = self._ts_to_candle_x(ts_index)
                    y = val_series.reindex(ts_index).values.astype(np.float64)

                    if is_step and len(x) > 0:
                        last_x = self._last_candle_x()
                        if last_x > x[-1]:
                            x = np.append(x, last_x)
                            y = np.append(y, y[-1])

                    pen = pg.mkPen(color=clr, width=1, style=Qt.PenStyle.SolidLine)

                    if ik in self._overlay_items:
                        item = self._overlay_items[ik]
                        if is_step and isinstance(item, pg.PlotCurveItem):
                            item.setData(x=x, y=y, pen=pen, stepMode='right')
                        elif not is_step and isinstance(item, pg.PlotDataItem):
                            item.setData(x=x, y=y, pen=pen)
                        else:
                            # Type mismatch — replace
                            try: price_vb.removeItem(item)
                            except Exception: pass
                            if is_step:
                                new_item = pg.PlotCurveItem(x=x, y=y, pen=pen, stepMode='right')
                            else:
                                new_item = pg.PlotDataItem(x=x, y=y, pen=pen, connect='finite', skipFiniteCheck=True)
                                new_item.setClipToView(True)
                                new_item.setDownsampling(auto=True, method='subsample')
                            new_item.setZValue(Z_OVERLAY_PG)
                            price_vb.addItem(new_item, ignoreBounds=True)
                            self._overlay_items[ik] = new_item
                    else:
                        if is_step:
                            new_item = pg.PlotCurveItem(x=x, y=y, pen=pen, stepMode='right')
                            _vprint(f"[ChartWidget]     ✅ created STEP overlay '{ik}' "
                                  f"({n_points} pts → {len(x)} with extension, "
                                  f"x=[{x[0]:.0f}–{x[-1]:.0f}])")
                        else:
                            # Change 4: PlotDataItem + clipToView = 240x less path work
                            new_item = pg.PlotDataItem(x=x, y=y, pen=pen, connect='finite', skipFiniteCheck=True)
                            new_item.setClipToView(True)
                            new_item.setDownsampling(auto=True, method='subsample')
                            _vprint(f"[ChartWidget]     ✅ created pg overlay '{ik}' "
                                  f"({n_points} pts, x=[{x[0]:.0f}–{x[-1]:.0f}])")
                        new_item.setZValue(Z_OVERLAY_PG)
                        price_vb.addItem(new_item, ignoreBounds=True)
                        self._overlay_items[ik] = new_item
                        self._new_items_created = True
                        self._ensure_legend(self.ax_price)
                        try:
                            self.ax_price.legend.addItem(new_item, name=nm)
                        except Exception:
                            pass

            else:
                _vprint(f"[ChartWidget]     ⚠️  no 'value' or 'pivot_kind' column — "
                      f"cols={list(df.columns)}")

        if self._level_renderer is not None:
            if all_level_data:
                candle_ts = _to_naive_utc_dt(self._last_candles["ts"]) if self._last_candles is not None and not self._last_candles.empty else pd.Series(dtype='datetime64[ns]')
                n_candles = len(candle_ts)
                candle_ns = candle_ts.values.astype("datetime64[ns]").astype(np.int64) if n_candles > 0 else np.array([], dtype=np.int64)
                self._level_renderer.update_levels(all_level_data, candle_ns, n_candles)
                self._new_items_created = True
                _vprint(f"[ChartWidget]   📐 rendered {len(all_level_data)} level lines "
                      f"in {len(self._level_renderer._curves)} batched groups")
            self._level_renderer.cleanup_stale()

        for k in list(self._overlay_items):
            if k not in ao:
                it = self._overlay_items.pop(k)
                if isinstance(it, (pg.PlotCurveItem, pg.PlotDataItem)):
                    try: price_vb.removeItem(it)
                    except Exception: pass
                else:
                    try: it.ax.removeItem(it)
                    except Exception: pass
        for pn, d in list(self._sep_items.items()):
            keep = asep.get(pn, set())
            for k in list(d):
                if k not in keep:
                    it = d.pop(k)
                    try: it.ax.removeItem(it)
                    except: pass

        price_vb.update()

        n_overlays = len(self._overlay_items)
        n_sep = sum(len(d) for d in self._sep_items.values())
        n_levels = len(self._level_renderer._curves) if self._level_renderer else 0
        _vprint(f"[ChartWidget]   summary: {n_overlays} overlays, {n_sep} sep items, "
              f"{n_levels} level groups, new_items={self._new_items_created}")

    # ── Level data preparation ───────────────────────────

    def _prepare_level_data(self, idx, iid, df, params, lspec) -> List[Dict[str, Any]]:
        if df is None or df.empty or not self.ax_price:
            return []
        if self._last_candles is None or self._last_candles.empty:
            return []
        candle_ts = _to_naive_utc_dt(self._last_candles["ts"]).reset_index(drop=True)
        n_candles = len(candle_ts)
        if n_candles == 0:
            return []
        candle_ns = candle_ts.values.astype("datetime64[ns]").astype(np.int64)
        return prepare_level_data(df, lspec, params, candle_ns, n_candles)

    # ── Helpers ──────────────────────────────────────────

    def _ts_to_candle_x(self, ts_index) -> np.ndarray:
        if self._last_candles is None or self._last_candles.empty:
            return np.arange(len(ts_index), dtype=np.float64)
        candle_ts = _to_naive_utc_dt(self._last_candles["ts"])
        candle_ns = candle_ts.values.astype('datetime64[ns]').astype(np.int64)
        try:
            ind_ns = ts_index.values.astype('datetime64[ns]').astype(np.int64)
        except (TypeError, ValueError):
            return np.arange(len(ts_index), dtype=np.float64)
        indices = np.searchsorted(candle_ns, ind_ns, side='right') - 1
        indices = np.clip(indices, 0, max(len(candle_ns) - 1, 0))
        return indices.astype(np.float64)

    def _last_candle_x(self) -> float:
        if self._last_candles is None or self._last_candles.empty:
            return 0.0
        return float(len(self._last_candles) - 1)

    @staticmethod
    def _ensure_legend(ax):
        if ax is not None and (not hasattr(ax, 'legend') or ax.legend is None):
            fplt._create_legend(ax)

    def _prepare_indexed(self, df):
        out = df.copy()
        if "ts" in out.columns: out["ts"] = _to_naive_utc_dt(out["ts"]); out = out.set_index("ts")
        out = out[~out.index.duplicated(keep='last')]
        return self._to_seq_df(out) if self._seq_mode else out

    def _export_candles(self):  self._export_df(self._last_candles, f"candles_{self.state.symbol}")
    def _export_signals(self):  self._export_df(self._last_signals, f"signals_{self.state.symbol}")
    def _export_trades(self):   self._export_df(self._last_trades,  f"trades_{self.state.symbol}")
    def _export_df(self, df, name):
        if df is None or df.empty: return
        p, _ = QFileDialog.getSaveFileName(self, "Export CSV", f"{name}.csv", "CSV (*.csv)")
        if p: df.to_csv(p, index=False)