"""
Unified Strategy Panel — Strategy control + comprehensive performance analytics.

FIX (2025-04-15): _copy_for_ai now produces a structured text summary with
10 sections including 4 NEW stats: market context, profile breakdown,
R-multiple distribution, and exit efficiency analysis. All labels are included.

REFACTOR (2025-04-16): Stores pre-computed summary + equity_curve from the
backtester DB and passes them to the analytics subprocess. KPIs and equity
chart use DB data directly when available instead of recomputing.

POLARS MIGRATION: stats.py now uses polars internally for 5-30x faster
groupby/aggregation. This file still uses pandas for Qt table rendering.
"""
import sys, os, json, time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent.parent.parent))

import pandas as pd
import numpy as np
from datetime import datetime
from typing import Any, Dict, List, Optional

from PyQt6.QtWidgets import (
    QWidget, QVBoxLayout, QHBoxLayout, QLabel, QPushButton, QComboBox,
    QGroupBox, QFormLayout, QDoubleSpinBox,
    QLineEdit, QSplitter,
    QTabWidget, QTableWidget, QTableWidgetItem, QHeaderView,
    QFrame, QApplication,
)
from PyQt6.QtCore import Qt, QTimer, pyqtSignal
from PyQt6.QtGui import QColor, QFont

from common.stats import (
    trade_level_stats, per_label_stats, compute_loss_streaks,
    time_of_day_stats, holding_time_stats, mfe_mae_percentiles,
    zone_reentry_stats, per_label_loss_streaks, tp_decomposition,
    # NEW
    price_range_stats, profile_win_rates, r_multiple_stats,
    entry_to_mfe_timing,
    completed_trades_from_signals,
)
from download_server import save_for_download, save_text_for_download

try:
    from common import redis_streams as _rs
    _HAS_RS = _rs.available()
except Exception:
    _rs = None  # type: ignore[assignment]
    _HAS_RS = False
from analytics_thread import AnalyticsWorker

try:
    import pyqtgraph as pg
    pg.setConfigOptions(background="#0E1117", foreground="#D9D9D9", antialias=True)
    HAS_PG = True
except ImportError:
    HAS_PG = False

UP = "#2AAE67"; DOWN = "#D64B4B"; MUTED = "#9ca3af"


# ═══════════════════════════════════════════════════════════════════
# Reusable widgets
# ═══════════════════════════════════════════════════════════════════

class NumericTableWidgetItem(QTableWidgetItem):
    def __lt__(self, other):
        try:
            a = self.data(Qt.ItemDataRole.UserRole)
            b = other.data(Qt.ItemDataRole.UserRole)
            if a is not None and b is not None: return float(a) < float(b)
        except (TypeError, ValueError): pass
        return super().__lt__(other)

class StatCard(QWidget):
    def __init__(self, label, value="—", parent=None):
        super().__init__(parent)
        lay = QVBoxLayout(self); lay.setContentsMargins(6,4,6,4); lay.setSpacing(0)
        self.lbl_val = QLabel(value); self.lbl_val.setFont(QFont("Segoe UI",14,QFont.Weight.Bold))
        self.lbl_val.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.lbl_name = QLabel(label); self.lbl_name.setStyleSheet(f"color:{MUTED};font-size:10px;")
        self.lbl_name.setAlignment(Qt.AlignmentFlag.AlignCenter)
        lay.addWidget(self.lbl_val); lay.addWidget(self.lbl_name)
        self.setStyleSheet("background:#1e293b;border-radius:5px;"); self.setMinimumWidth(90)
    def set(self, val, color="#D9D9D9"):
        self.lbl_val.setText(val); self.lbl_val.setStyleSheet(f"color:{color};")
    def set_subtitle(self, text): self.lbl_name.setText(text)

def _make_table():
    t = QTableWidget(); t.setAlternatingRowColors(True)
    t.horizontalHeader().setSectionResizeMode(QHeaderView.ResizeMode.Stretch)
    t.setEditTriggers(QTableWidget.EditTrigger.NoEditTriggers)
    t.setSelectionBehavior(QTableWidget.SelectionBehavior.SelectRows)
    return t

def _fill_table(table, df, color_cols=None):
    color_cols = color_cols or {}
    if df is None or df.empty: table.setRowCount(0); table.setColumnCount(0); return
    cols = list(df.columns); table.setColumnCount(len(cols))
    table.setHorizontalHeaderLabels(cols); table.setRowCount(len(df))
    for r, (_, row) in enumerate(df.iterrows()):
        for c, col in enumerate(cols):
            val = row[col]; txt = f"{val:,.4f}" if isinstance(val, float) else str(val)
            item = QTableWidgetItem(txt)
            if col in color_cols and isinstance(val,(int,float)): item.setForeground(QColor(UP if val>=0 else DOWN))
            if col=="side":
                s=str(val).lower()
                if "long" in s or "buy" in s: item.setForeground(QColor(UP))
                elif "short" in s or "sell" in s: item.setForeground(QColor(DOWN))
            table.setItem(r,c,item)

def _fill_numeric_table(table, df, pnl_cols=None, pct_cols=None, pct_fmt_cols=None):
    pnl_cols = pnl_cols or set(); pct_cols = pct_cols or set(); pct_fmt_cols = pct_fmt_cols or set()
    if df is None or df.empty: table.setRowCount(0); table.setColumnCount(0); return
    table.setSortingEnabled(False)
    cols = list(df.columns); table.setColumnCount(len(cols)); table.setHorizontalHeaderLabels(cols); table.setRowCount(len(df))
    for r, (_, row) in enumerate(df.iterrows()):
        for c, col in enumerate(cols):
            val = row[col]; is_num = isinstance(val, (int, float, np.integer, np.floating))
            if is_num:
                if col in pct_fmt_cols: txt = f"{val:+.2f}%"
                elif col in pct_cols: txt = f"{val:.1f}%"
                elif col in pnl_cols: txt = f"${val:+,.2f}"
                elif isinstance(val, (int, np.integer)): txt = str(val)
                else: txt = f"{val:.2f}"
                item = NumericTableWidgetItem(); item.setData(Qt.ItemDataRole.DisplayRole, txt); item.setData(Qt.ItemDataRole.UserRole, float(val))
            else: item = QTableWidgetItem(); item.setData(Qt.ItemDataRole.DisplayRole, str(val))
            item.setFlags(item.flags() & ~Qt.ItemFlag.ItemIsEditable)
            if col in pnl_cols and is_num: item.setForeground(QColor(UP if float(val)>=0 else DOWN))
            table.setItem(r, c, item)
    table.setSortingEnabled(True)

# ═══════════════════════════════════════════════════════════════════
# Synced equity charts
# ═══════════════════════════════════════════════════════════════════

class SyncedEquityCharts(QWidget):
    def __init__(self, parent=None):
        super().__init__(parent)
        if not HAS_PG: QVBoxLayout(self).addWidget(QLabel("pyqtgraph not available")); return
        lay = QVBoxLayout(self); lay.setContentsMargins(0,0,0,0); lay.setSpacing(2)
        self.equity_plot = pg.PlotWidget(axisItems={'bottom': pg.DateAxisItem(orientation='bottom')})
        self.equity_plot.showGrid(x=True,y=True,alpha=0.2); self.equity_plot.setLabel("left","Equity ($)")
        self.equity_plot.setMinimumHeight(150); lay.addWidget(self.equity_plot, stretch=3)
        self.dd_plot = pg.PlotWidget(axisItems={'bottom': pg.DateAxisItem(orientation='bottom')})
        self.dd_plot.showGrid(x=True,y=True,alpha=0.2); self.dd_plot.setLabel("left","Drawdown ($)")
        self.dd_plot.setMinimumHeight(65); lay.addWidget(self.dd_plot, stretch=1)
        self.streak_plot = pg.PlotWidget(axisItems={'bottom': pg.DateAxisItem(orientation='bottom')})
        self.streak_plot.showGrid(x=False,y=True,alpha=0.2); self.streak_plot.setLabel("left","Loss Streak")
        self.streak_plot.setMinimumHeight(65); lay.addWidget(self.streak_plot, stretch=1)
        self._eq_x=None; self._eq_y=None; self._dd_x=None; self._dd_y=None
        for pw in (self.equity_plot, self.dd_plot, self.streak_plot):
            vb = pw.getViewBox(); vb.enableAutoRange(enable=False); vb.setMouseEnabled(x=True,y=False)
        self.dd_plot.setXLink(self.equity_plot); self.streak_plot.setXLink(self.equity_plot)
        self.equity_plot.getViewBox().sigXRangeChanged.connect(self._on_x_changed)
        self._fit_timer = QTimer(self); self._fit_timer.setSingleShot(True)
        self._fit_timer.setInterval(200); self._fit_timer.timeout.connect(self._fit_y_to_visible)

    def update_data(self, eq_x, eq_y, dd_x, dd_y):
        if not HAS_PG or len(eq_x)==0: return
        self._eq_x=eq_x; self._eq_y=eq_y; self._dd_x=dd_x; self._dd_y=dd_y
        for pw in (self.equity_plot, self.dd_plot, self.streak_plot):
            pw.getViewBox().setLimits(xMin=float(eq_x[0]), xMax=float(eq_x[-1]))
        self.equity_plot.clear(); self.equity_plot.plot(eq_x, eq_y, pen=pg.mkPen(UP, width=2))
        self.dd_plot.clear(); self.dd_plot.plot(dd_x, dd_y, pen=pg.mkPen(DOWN, width=1), fillLevel=0, brush=pg.mkBrush("#D64B4B40"))
        self.equity_plot.getViewBox().setXRange(float(eq_x[0]), float(eq_x[-1]), padding=0.02)
        self._fit_y_to_visible()

    def update_loss_streaks(self, streaks):
        if not HAS_PG: return
        self.streak_plot.clear()
        if not streaks: return
        for s in streaks:
            mid = (s["start_epoch"]+s["end_epoch"])/2; dur = max(s["end_epoch"]-s["start_epoch"], 3600)
            bar = pg.BarGraphItem(x=[mid], height=[s["length"]], width=dur*0.8, brush=pg.mkBrush("#D64B4B"), pen=pg.mkPen("#FF5252", width=1))
            self.streak_plot.addItem(bar)
            txt = pg.TextItem(text=f'{s["length"]}L\n${s["cum_loss"]:,.0f}', color="#FF8A80", anchor=(0.5,1))
            txt.setPos(mid, s["length"]); txt.setFont(QFont("Segoe UI",7)); self.streak_plot.addItem(txt)
        self.streak_plot.setYRange(0, max(s["length"] for s in streaks)*1.4, padding=0)

    def _on_x_changed(self, vb, x_range): self._fit_timer.start()
    def _fit_y_to_visible(self):
        if self._eq_x is None or len(self._eq_x)==0: return
        xr = self.equity_plot.getViewBox().viewRange()[0]; x_lo, x_hi = xr
        m = (self._eq_x>=x_lo)&(self._eq_x<=x_hi); vy = self._eq_y[m]
        if len(vy)>0:
            lo,hi=float(vy.min()),float(vy.max()); p=max((hi-lo)*0.08,1.0)
            self.equity_plot.getViewBox().setYRange(lo-p,hi+p,padding=0)
        if self._dd_x is not None:
            md=(self._dd_x>=x_lo)&(self._dd_x<=x_hi); vd=self._dd_y[md]
            if len(vd)>0:
                lo,hi=float(vd.min()),float(vd.max()); p=max((hi-lo)*0.08,1.0)
                self.dd_plot.getViewBox().setYRange(lo-p,hi+p,padding=0)
    def clear(self):
        if HAS_PG:
            self.equity_plot.clear(); self.dd_plot.clear(); self.streak_plot.clear()
            self._eq_x=self._eq_y=self._dd_x=self._dd_y=None

# ═══════════════════════════════════════════════════════════════════
# Main Strategy Panel
# ═══════════════════════════════════════════════════════════════════

class StrategyPanel(QWidget):
    strategy_started = pyqtSignal(str)
    strategy_stopped = pyqtSignal(str)
    _streams_ready  = pyqtSignal(object)  # list[str] of Redis signal stream keys
    _signals_ready  = pyqtSignal(object, str)  # (DataFrame, raw_key)

    def __init__(self, state, analytics_worker: AnalyticsWorker):
        super().__init__()
        self.state = state
        self._analytics = analytics_worker
        self._trades = pd.DataFrame(); self._signals = pd.DataFrame()
        self._completed_trades = pd.DataFrame(); self._candles = pd.DataFrame()
        self._summary = pd.DataFrame(); self._equity_curve_db = pd.DataFrame()
        self._last_trades_fingerprint: Optional[tuple] = None
        self._last_stats: Dict[str,Any] = {}
        self._label_stats_df: Optional[pd.DataFrame] = None
        self._mfe_mae_df: Optional[pd.DataFrame] = None
        self._tp_df: Optional[pd.DataFrame] = None
        self._last_analytics_tab: int = -1
        self._price_range: Dict[str, Any] = {}
        self._profile_wr: Optional[pd.DataFrame] = None
        self._r_multiple: Dict[str, Any] = {}
        self._mfe_timing: Dict[str, Any] = {}
        self._streams_loading = False

        self._build()
        self._streams_ready.connect(self._apply_streams)
        self._signals_ready.connect(self._apply_signal_data)
        self._load_streams()
        self._analytics.results_ready.connect(self._on_analytics_results)
        self.tabs.currentChanged.connect(self._on_tab_changed)

    # ══════════════════════════════════════════════════════════════
    # Data ingestion
    # ══════════════════════════════════════════════════════════════

    def _trades_fingerprint(self, trades): return (0,) if trades.empty else (len(trades), str(trades["ts"].max()) if "ts" in trades.columns else "", float(trades["realized_pnl"].iloc[-1]) if "realized_pnl" in trades.columns else 0.0)

    def update_data(self, data_map):
        # Keep candles for stats context; signals/trades come from Redis streams now.
        candles = data_map.get("candles", pd.DataFrame())
        if not candles.empty:
            self._candles = candles

    def update_redis_signals(self, df_all: pd.DataFrame):
        """Called by MainWindow when RedisLiveThread emits a new merged signal DataFrame."""
        if df_all.empty:
            return
        key = self.cb_strategy.currentData()
        if not key:
            return
        # Filter to the currently selected stream
        parts = key.split(":")
        label = parts[3] if len(parts) >= 4 else ""
        if label and "strategy_id" in df_all.columns:
            df = df_all[df_all["strategy_id"] == label].copy()
        else:
            df = df_all.copy()
        self._apply_signal_data(df, key)

    def update_live_portfolio_stats(self, stats: dict):
        """Update KPI cards from live PortfolioStatsActor snapshot (portfolio:stats Redis stream)."""
        if not stats:
            return
        mapped = {
            "n_trades":      stats.get("n_trades", 0),
            "win_rate":      stats.get("win_rate", 0.0),
            "pnl_total":     stats.get("total_pnl", 0.0),
            "profit_factor": stats.get("profit_factor", 0.0),
            "max_dd":        stats.get("max_dd", 0.0),
            "avg_win":       stats.get("avg_win", 0.0),
            "avg_win_pct":   0.0,
            "avg_loss":      stats.get("avg_loss", 0.0),
            "avg_loss_pct":  0.0,
            "sortino":       stats.get("sortino", 0.0),
            "r_squared":     stats.get("r_squared", 0.0),
        }
        self._apply_kpi_cards(mapped)

    # ══════════════════════════════════════════════════════════════
    # Analytics results from background
    # ══════════════════════════════════════════════════════════════

    def _on_analytics_results(self, request_id, results):
        tab = results.get("_tab", -1)
        st = results.get("stats")
        if st: self._last_stats = st; self._apply_kpi_cards(st)

        if tab == 0:
            eq = results.get("equity")
            if eq is not None and not eq.empty and HAS_PG:
                eq["ts"] = pd.to_datetime(eq["ts"])
                x = (eq["ts"].astype(np.int64).astype(np.float64) / 1e9).values
                self.charts.update_data(eq_x=x, eq_y=eq["equity"].values, dd_x=x, dd_y=eq["drawdown"].values)
            streaks = results.get("streaks")
            if streaks is not None: self.charts.update_loss_streaks(streaks)

            pr = results.get("price_range")
            if pr is not None: self._price_range = pr
            pwr = results.get("profile_wr")
            if pwr is not None: self._profile_wr = pwr
            rm = results.get("r_multiple")
            if rm is not None: self._r_multiple = rm
            mt = results.get("mfe_timing")
            if mt is not None: self._mfe_timing = mt

        elif tab == 2:
            label_df = results.get("label_stats")
            if label_df is not None: self._label_stats_df = label_df; self._render_label_table(label_df)
        elif tab == 3:
            tod = results.get("time_of_day")
            if tod is not None: self._apply_tod_table(tod)
        elif tab == 4:
            mfe = results.get("mfe_mae")
            if mfe is not None: self._mfe_mae_df = mfe; _fill_numeric_table(self.tbl_mfe, mfe, pct_fmt_cols={"mfe_p25","mfe_p50","mfe_p75","mfe_p95","mae_p25","mae_p50","mae_p75","mae_p95"})
            hold = results.get("holding_time")
            if hold is not None and not hold.empty:
                for col in ["p25_s","p50_s","p75_s","p95_s","mean_s"]:
                    if col in hold.columns:
                        hold[col] = hold[col].apply(lambda s: f"{s/60:.1f}m" if isinstance(s,(int,float)) and s<3600 else f"{s/3600:.1f}h" if isinstance(s,(int,float)) else str(s))
                _fill_table(self.tbl_hold, hold)
        elif tab == 5:
            zone = results.get("zone_reentry")
            if zone is not None: _fill_numeric_table(self.tbl_zone, zone, pnl_cols={"avg_pnl","total_pnl"}, pct_cols={"win_pct"})
        elif tab == 6:
            tp = results.get("tp_decomposition")
            if tp is not None: self._tp_df = tp; _fill_numeric_table(self.tbl_tp, tp, pnl_cols={"tp1_pnl","tp2_pnl","sl_pnl","other_pnl","total_pnl"})
            streaks = results.get("label_streaks")
            if streaks is not None: _fill_numeric_table(self.tbl_streaks, streaks)
        self._last_analytics_tab = tab

    def _on_tab_changed(self, new_tab_idx):
        if new_tab_idx == self._last_analytics_tab or self._trades.empty: return
        self._analytics.submit(
            trades=self._trades,
            completed_trades=self._completed_trades,
            candles=self._candles,
            signals=self._signals,
            initial_equity=self.state.initial_equity,
            visible_tab=new_tab_idx,
            summary=self._summary,
            equity_curve=self._equity_curve_db,
        )

    # ── UI apply helpers ──
    def _apply_kpi_cards(self, st):
        wr = st.get("win_rate",0)*100; pnl = st.get("pnl_total",0)
        self.c_trades.set(str(st.get("n_trades",0))); self.c_wr.set(f"{wr:.1f}%", UP if wr>50 else DOWN)
        self.c_pf.set(f"{st.get('profit_factor',0):.2f}"); self.c_pnl.set(f"${pnl:,.0f}", UP if pnl>=0 else DOWN)
        self.c_dd.set(f"${st.get('max_dd',0):,.0f}", DOWN)
        self.c_avgw.set(f"${st.get('avg_win',0):,.2f}", UP); self.c_avgw.set_subtitle(f"Avg Win ({st.get('avg_win_pct',0):+.2f}%)")
        self.c_avgl.set(f"${st.get('avg_loss',0):,.2f}", DOWN); self.c_avgl.set_subtitle(f"Avg Loss ({st.get('avg_loss_pct',0):+.2f}%)")
        rsq = st.get("r_squared", 0.0)
        sortino = st.get("sortino", 0.0)
        self.c_rsq.set(f"{rsq:.3f}", "#6ee7b7" if rsq >= 0.80 else ("#f59e0b" if rsq >= 0.60 else "#D9D9D9"))
        self.c_sortino.set(f"{sortino:.2f}", "#6ee7b7" if sortino >= 1.0 else ("#f59e0b" if sortino >= 0.5 else DOWN))

    def _apply_tod_table(self, tod):
        _fill_numeric_table(self.tbl_tod, tod, pnl_cols={"avg_pnl","total_pnl"}, pct_cols={"win_pct"})
        if not tod.empty:
            best = tod.loc[tod["total_pnl"].idxmax()]; worst = tod.loc[tod["total_pnl"].idxmin()]
            self.lbl_tod_summary.setText(f"Best: {int(best['hour']):02d}:00 UTC (${best['total_pnl']:+,.0f}, {best['win_pct']:.0f}% WR) | Worst: {int(worst['hour']):02d}:00 UTC (${worst['total_pnl']:+,.0f})")

    def _update_trades_table(self):
        df = self._trades.tail(200)
        cols = [c for c in ["ts","side","price","qty","entry_price","realized_pnl","reason","signal_label"] if c in df.columns]
        if cols: _fill_table(self.tbl_trades, df[cols], color_cols={"realized_pnl"})

    def _render_label_table(self, stats_df):
        filt = self.le_label_filter.text().strip().lower()
        display = (stats_df[stats_df["label"].str.lower().str.contains(filt, na=False)].copy() if filt else stats_df.copy())
        display = display.rename(columns={"label":"Entry Reason","trades":"Trades","wins":"Wins","win_pct":"Win %","tp1_pct":"TP1 Hit %","avg_tp1_pct":"Avg TP1 %","pf":"PF","avg_win_pct":"Avg Win %","avg_runup_pct":"Avg Run-Up %","avg_loss_pct":"Avg Loss %","total_pnl_pct":"Total PnL %","total_pnl_usd":"Total PnL $"})
        _fill_numeric_table(self.tbl_label_stats, display, pnl_cols={"Total PnL $"}, pct_cols={"Win %","TP1 Hit %"}, pct_fmt_cols={"Avg TP1 %","Avg Win %","Avg Loss %","Avg Run-Up %","Total PnL %"})
        n = len(stats_df); np_ = int((stats_df["total_pnl_pct"]>0).sum())
        shown = f" (showing {len(display)})" if filt else ""
        rsq = self._last_stats.get("r_squared", 0.0)
        sortino = self._last_stats.get("sortino", 0.0)
        self.lbl_label_summary.setText(
            f"{n} labels: {np_} profitable, {n-np_} losing{shown}"
            f"  |  R² {rsq:.3f}  |  Sortino {sortino:.2f}"
        )

    def _apply_label_filter(self, text):
        if self._label_stats_df is not None and not self._label_stats_df.empty:
            self._render_label_table(self._label_stats_df)

    # ══════════════════════════════════════════════════════════════
    # UI Build
    # ══════════════════════════════════════════════════════════════

    def _build(self):
        root = QVBoxLayout(self); root.setContentsMargins(4,4,4,4); root.setSpacing(4)
        root.addWidget(self._build_status_bar())
        body = QSplitter(Qt.Orientation.Horizontal)
        body.addWidget(self._build_sidebar()); body.addWidget(self._build_content())
        body.setSizes([280,700]); body.setStretchFactor(0,0); body.setStretchFactor(1,1)
        root.addWidget(body, stretch=1)

    def _build_status_bar(self):
        bar = QFrame(); bar.setStyleSheet("QFrame{background:#1e293b;border-radius:6px;padding:4px 8px;}"); bar.setFixedHeight(42)
        h = QHBoxLayout(bar); h.setContentsMargins(8,0,8,0)
        self.lbl_status_dot = QLabel("⚪"); self.lbl_status_dot.setFont(QFont("Segoe UI",14)); h.addWidget(self.lbl_status_dot)
        self.lbl_status_name = QLabel("Scanning signal streams…"); self.lbl_status_name.setFont(QFont("Segoe UI",11,QFont.Weight.Bold)); h.addWidget(self.lbl_status_name)
        self.lbl_status_detail = QLabel(""); self.lbl_status_detail.setStyleSheet(f"color:{MUTED};font-size:11px;"); h.addWidget(self.lbl_status_detail); h.addStretch()
        self.btn_refresh = QPushButton("🔄"); self.btn_refresh.setFixedSize(28,28); self.btn_refresh.setToolTip("Reload strategy streams from Redis"); self.btn_refresh.clicked.connect(self._load_streams); h.addWidget(self.btn_refresh)
        return bar

    def _build_sidebar(self):
        w = QWidget(); w.setFixedWidth(280); lay = QVBoxLayout(w); lay.setContentsMargins(0,0,4,0)

        grp_eq = QGroupBox("💰 Simulation"); eq_form = QFormLayout()
        self.sp_equity = QDoubleSpinBox(); self.sp_equity.setRange(100,10_000_000); self.sp_equity.setDecimals(0); self.sp_equity.setValue(self.state.initial_equity); self.sp_equity.setPrefix("$")
        self.sp_equity.valueChanged.connect(lambda v: setattr(self.state, "initial_equity", v))
        eq_form.addRow("Initial Equity:", self.sp_equity)
        grp_eq.setLayout(eq_form); lay.addWidget(grp_eq)

        grp = QGroupBox("📡 Signal Streams"); form = QFormLayout()
        self.cb_strategy = QComboBox()
        self.cb_strategy.currentIndexChanged.connect(self._on_stream_selected)
        btn_reload = QPushButton("↺"); btn_reload.setFixedSize(24, 24); btn_reload.setToolTip("Rescan Redis for signal streams"); btn_reload.clicked.connect(self._load_streams)
        strat_row = QWidget(); strat_hbox = QHBoxLayout(strat_row); strat_hbox.setContentsMargins(0,0,0,0); strat_hbox.setSpacing(4)
        strat_hbox.addWidget(self.cb_strategy, stretch=1); strat_hbox.addWidget(btn_reload)
        form.addRow("Stream:", strat_row)
        grp.setLayout(form); lay.addWidget(grp)

        info = QLabel("Strategies are managed in\nnautilus_service/config/node.toml")
        info.setStyleSheet(f"color:{MUTED};font-size:10px;padding:6px 2px;")
        lay.addWidget(info)
        lay.addStretch(); return w

    def _build_content(self):
        self.tabs = QTabWidget()
        self.tabs.addTab(self._build_overview_tab(), "📊 Overview")
        self.tabs.addTab(self._build_trades_tab(), "📋 Trades")
        self.tabs.addTab(self._build_label_stats_tab(), "🏷️ Labels")
        self.tabs.addTab(self._build_time_of_day_tab(), "🕐 Time-of-Day")
        self.tabs.addTab(self._build_mfe_mae_tab(), "📈 MFE/MAE")
        self.tabs.addTab(self._build_zone_reentry_tab(), "🔄 Re-Entry")
        self.tabs.addTab(self._build_tp_decomp_tab(), "🎯 TP/SL Split")
        return self.tabs

    def _build_overview_tab(self):
        w = QWidget(); lay = QVBoxLayout(w); lay.setContentsMargins(0,0,0,0)
        kpi = QHBoxLayout(); kpi.setSpacing(6)
        self.c_trades=StatCard("Trades","0"); self.c_wr=StatCard("Win Rate","—"); self.c_pf=StatCard("Profit Factor","—")
        self.c_pnl=StatCard("Total PnL","—"); self.c_dd=StatCard("Max DD","—"); self.c_avgw=StatCard("Avg Win","—"); self.c_avgl=StatCard("Avg Loss","—")
        self.c_rsq=StatCard("R²","—"); self.c_sortino=StatCard("Sortino","—")
        for c in (self.c_trades,self.c_wr,self.c_pf,self.c_pnl,self.c_dd,self.c_avgw,self.c_avgl,self.c_rsq,self.c_sortino): kpi.addWidget(c)
        lay.addLayout(kpi)
        ai_row = QHBoxLayout(); ai_row.addStretch()
        self.btn_copy_ai = QPushButton("📋 Copy Stats for AI"); self.btn_copy_ai.setFixedHeight(28); self.btn_copy_ai.clicked.connect(self._copy_for_ai); ai_row.addWidget(self.btn_copy_ai)
        self.btn_export_all = QPushButton("⬇ Export All Analytics"); self.btn_export_all.setFixedHeight(28); self.btn_export_all.clicked.connect(self._export_all_analytics); ai_row.addWidget(self.btn_export_all)
        lay.addLayout(ai_row)
        self.charts = SyncedEquityCharts(); lay.addWidget(self.charts, stretch=1)
        return w

    def _build_trades_tab(self):
        w = QWidget(); lay = QVBoxLayout(w); lay.setContentsMargins(0,0,0,0)
        hdr = QHBoxLayout(); hdr.addWidget(QLabel("Signal & Trade Log")); hdr.addStretch()
        btn = QPushButton("⬇ Save Trades CSV"); btn.setFixedHeight(26); btn.clicked.connect(self._export_trades); hdr.addWidget(btn)
        lay.addLayout(hdr); self.tbl_trades = _make_table(); lay.addWidget(self.tbl_trades); return w

    def _build_label_stats_tab(self):
        w = QWidget(); lay = QVBoxLayout(w); lay.setContentsMargins(0,0,0,0)
        hdr = QHBoxLayout(); hdr.addWidget(QLabel("📊 Per-Label Attribution")); hdr.addStretch()
        btn = QPushButton("⬇ Save Label Stats"); btn.setFixedHeight(26); btn.clicked.connect(self._export_label_stats); hdr.addWidget(btn)
        lay.addLayout(hdr)
        frow = QHBoxLayout(); frow.addWidget(QLabel("🔍"))
        self.le_label_filter = QLineEdit(); self.le_label_filter.setPlaceholderText("Filter labels…"); self.le_label_filter.setFixedHeight(28)
        self.le_label_filter.textChanged.connect(self._apply_label_filter); frow.addWidget(self.le_label_filter); lay.addLayout(frow)
        self.tbl_label_stats = QTableWidget(); self.tbl_label_stats.setAlternatingRowColors(True)
        self.tbl_label_stats.setEditTriggers(QTableWidget.EditTrigger.NoEditTriggers); self.tbl_label_stats.setSelectionBehavior(QTableWidget.SelectionBehavior.SelectRows)
        self.tbl_label_stats.setSortingEnabled(True); self.tbl_label_stats.horizontalHeader().setSectionResizeMode(QHeaderView.ResizeMode.Stretch)
        lay.addWidget(self.tbl_label_stats)
        self.lbl_label_summary = QLabel(""); self.lbl_label_summary.setStyleSheet(f"color:#9ca3af;font-size:11px;padding:4px;"); lay.addWidget(self.lbl_label_summary); return w

    def _build_time_of_day_tab(self):
        w = QWidget(); lay = QVBoxLayout(w); lay.setContentsMargins(0,0,0,0)
        lay.addWidget(QLabel("🕐 Performance by UTC Hour"))
        self.tbl_tod = QTableWidget(); self.tbl_tod.setAlternatingRowColors(True); self.tbl_tod.setEditTriggers(QTableWidget.EditTrigger.NoEditTriggers)
        self.tbl_tod.setSortingEnabled(True); self.tbl_tod.horizontalHeader().setSectionResizeMode(QHeaderView.ResizeMode.Stretch)
        lay.addWidget(self.tbl_tod)
        self.lbl_tod_summary = QLabel(""); self.lbl_tod_summary.setStyleSheet(f"color:{MUTED};font-size:11px;padding:4px;"); lay.addWidget(self.lbl_tod_summary); return w

    def _build_mfe_mae_tab(self):
        w = QWidget(); lay = QVBoxLayout(w); lay.setContentsMargins(0,0,0,0)
        hdr = QHBoxLayout(); hdr.addWidget(QLabel("📈 MFE/MAE Percentiles + Holding Time")); hdr.addStretch()
        btn = QPushButton("⬇ Save MFE/MAE CSV"); btn.setFixedHeight(26); btn.clicked.connect(self._export_mfe_mae); hdr.addWidget(btn)
        lay.addLayout(hdr)
        self.tbl_mfe = QTableWidget(); self.tbl_mfe.setAlternatingRowColors(True); self.tbl_mfe.setEditTriggers(QTableWidget.EditTrigger.NoEditTriggers)
        self.tbl_mfe.setSortingEnabled(True); self.tbl_mfe.horizontalHeader().setSectionResizeMode(QHeaderView.ResizeMode.Stretch)
        lay.addWidget(QLabel("MFE/MAE Distribution (%):")); lay.addWidget(self.tbl_mfe)
        self.tbl_hold = QTableWidget(); self.tbl_hold.setAlternatingRowColors(True); self.tbl_hold.setEditTriggers(QTableWidget.EditTrigger.NoEditTriggers)
        self.tbl_hold.setSortingEnabled(True); self.tbl_hold.horizontalHeader().setSectionResizeMode(QHeaderView.ResizeMode.Stretch)
        lay.addWidget(QLabel("Holding Time Distribution:")); lay.addWidget(self.tbl_hold); return w

    def _build_zone_reentry_tab(self):
        w = QWidget(); lay = QVBoxLayout(w); lay.setContentsMargins(0,0,0,0)
        lay.addWidget(QLabel("🔄 Re-Entry Analysis"))
        self.tbl_zone = QTableWidget(); self.tbl_zone.setAlternatingRowColors(True); self.tbl_zone.setEditTriggers(QTableWidget.EditTrigger.NoEditTriggers)
        self.tbl_zone.setSortingEnabled(True); self.tbl_zone.horizontalHeader().setSectionResizeMode(QHeaderView.ResizeMode.Stretch)
        lay.addWidget(self.tbl_zone); return w

    def _build_tp_decomp_tab(self):
        w = QWidget(); lay = QVBoxLayout(w); lay.setContentsMargins(0,0,0,0)
        hdr = QHBoxLayout(); hdr.addWidget(QLabel("🎯 TP1 vs TP2 vs SL Decomposition")); hdr.addStretch()
        btn = QPushButton("⬇ Save TP/SL Split CSV"); btn.setFixedHeight(26); btn.clicked.connect(self._export_tp_decomp); hdr.addWidget(btn)
        lay.addLayout(hdr)
        self.tbl_tp = QTableWidget(); self.tbl_tp.setAlternatingRowColors(True); self.tbl_tp.setEditTriggers(QTableWidget.EditTrigger.NoEditTriggers)
        self.tbl_tp.setSortingEnabled(True); self.tbl_tp.horizontalHeader().setSectionResizeMode(QHeaderView.ResizeMode.Stretch)
        lay.addWidget(self.tbl_tp)
        lay.addWidget(QLabel("📉 Consecutive Loss Streaks per Label:"))
        self.tbl_streaks = QTableWidget(); self.tbl_streaks.setAlternatingRowColors(True); self.tbl_streaks.setEditTriggers(QTableWidget.EditTrigger.NoEditTriggers)
        self.tbl_streaks.setSortingEnabled(True); self.tbl_streaks.horizontalHeader().setSectionResizeMode(QHeaderView.ResizeMode.Stretch)
        lay.addWidget(self.tbl_streaks); return w

    # ══════════════════════════════════════════════════════════════
    # Strategy stream discovery (Redis-native)
    # ══════════════════════════════════════════════════════════════

    def _load_streams(self):
        if self._streams_loading or not _HAS_RS:
            if not _HAS_RS:
                self.lbl_status_dot.setText("⚪")
                self.lbl_status_name.setText("Redis not available")
            return
        self._streams_loading = True
        import threading as _t
        _t.Thread(target=self._load_streams_bg, daemon=True).start()

    def _load_streams_bg(self):
        try:
            keys = _rs.list_signal_streams(self.state.symbol)
            self._streams_ready.emit(keys)
        except Exception as e:
            print(f"[StrategyPanel] stream discovery error: {e}")
            self._streams_ready.emit([])
        finally:
            self._streams_loading = False

    def _apply_streams(self, keys: list):
        self.cb_strategy.blockSignals(True)
        self.cb_strategy.clear()
        for key in keys:
            parts = key.split(":")
            suffix = parts[2] if len(parts) >= 3 else ""
            label  = parts[3] if len(parts) >= 4 else ""
            display = f"{suffix}:{label}" if label else suffix
            self.cb_strategy.addItem(display, userData=key)
        self.cb_strategy.blockSignals(False)

        n = self.cb_strategy.count()
        if n > 0:
            self.lbl_status_dot.setText("🟢")
            self.lbl_status_name.setText(f"{n} strategy stream{'s' if n > 1 else ''} active")
            self.lbl_status_detail.setText(self.state.symbol)
            if self.state.active_strategy is None:
                self.state.active_strategy = self.cb_strategy.itemText(0)
                self.strategy_started.emit(self.state.active_strategy)
            else:
                # Try to select the persisted active_strategy in the combo.
                # The combo stores items as "{suffix}:{label}" (e.g. "44x26:cctr_zone_fib_tr44x26"),
                # but the preset state may hold either form.
                idx = self.cb_strategy.findText(self.state.active_strategy)
                if idx < 0:
                    target = self.state.active_strategy
                    for i in range(self.cb_strategy.count()):
                        txt = self.cb_strategy.itemText(i)
                        if txt == target or txt.endswith(":" + target) or txt.split(":", 1)[-1] == target:
                            idx = i
                            break
                if idx >= 0:
                    self.cb_strategy.blockSignals(True)
                    self.cb_strategy.setCurrentIndex(idx)
                    self.cb_strategy.blockSignals(False)
                    # Normalise stored value to the display form so downstream
                    # uses (CSV-export filenames, status label) are consistent.
                    self.state.active_strategy = self.cb_strategy.itemText(idx)
            self._on_stream_selected()
        else:
            self.lbl_status_dot.setText("⚪")
            self.lbl_status_name.setText("No signal streams in Redis")
            self.lbl_status_detail.setText("")
            self._clear_performance_ui()

    def _on_stream_selected(self):
        key = self.cb_strategy.currentData()
        if not key or not _HAS_RS:
            return
        import threading as _t
        _t.Thread(target=self._load_stream_signals_bg, args=(key,), daemon=True).start()

    def _load_stream_signals_bg(self, key: str):
        try:
            df = _rs.signal_df_by_key(key, self.state.symbol)
            self._signals_ready.emit(df, key)
        except Exception as e:
            print(f"[StrategyPanel] signal load error for {key}: {e}")

    def _apply_signal_data(self, df: pd.DataFrame, key: str = ""):
        if df.empty:
            return
        new_fp = self._trades_fingerprint(df)
        if new_fp == self._last_trades_fingerprint:
            return
        self._last_trades_fingerprint = new_fp
        self._trades = df
        self._signals = df
        self._completed_trades = completed_trades_from_signals(df)
        self._update_trades_table()
        self._analytics.submit(
            trades=df,
            completed_trades=self._completed_trades,
            candles=self._candles,
            signals=df,
            initial_equity=self.state.initial_equity,
            visible_tab=self.tabs.currentIndex(),
            summary=pd.DataFrame(),
            equity_curve=pd.DataFrame(),
        )

    def _clear_performance_ui(self):
        self._trades = pd.DataFrame(); self._signals = pd.DataFrame()
        self._completed_trades = pd.DataFrame()
        self._last_stats = {}; self._label_stats_df = None
        self._last_trades_fingerprint = None; self._last_analytics_tab = -1
        self._price_range = {}; self._profile_wr = None
        self._r_multiple = {}; self._mfe_timing = {}
        for c in (self.c_trades, self.c_wr, self.c_pf, self.c_pnl, self.c_dd, self.c_avgw, self.c_avgl):
            c.set("—", "#D9D9D9")
        self.c_avgw.set_subtitle("Avg Win"); self.c_avgl.set_subtitle("Avg Loss")
        self.charts.clear()
        for tbl in (self.tbl_trades, self.tbl_label_stats, self.tbl_tod,
                    self.tbl_mfe, self.tbl_hold, self.tbl_zone, self.tbl_tp, self.tbl_streaks):
            tbl.setRowCount(0); tbl.setColumnCount(0)
        self.lbl_label_summary.setText("")

    # ══════════════════════════════════════════════════════════════
    # Export — compact AI summary + full CSV download
    # ══════════════════════════════════════════════════════════════

    def _flash_button(self, btn, original_text, msg="✅ Saved!", ms=2500):
        btn.setText(msg); btn.setStyleSheet("QPushButton{background:#2AAE67;}")
        def _revert(): btn.setText(original_text); btn.setStyleSheet("")
        QTimer.singleShot(ms, _revert)

    def _export_df(self, df, filename, btn, btn_label):
        if df is None or df.empty: self._flash_button(btn, btn_label, "⚠ No data", 2000); return
        save_for_download(df, filename); self._flash_button(btn, btn_label, f"✅ {len(df):,} rows saved!")

    def _export_trades(self):
        name = self.state.active_strategy or "strategy"; ts = datetime.now().strftime("%Y%m%d_%H%M%S")
        btn = self.sender()
        if not isinstance(btn, QPushButton): btn = QPushButton()
        self._export_df(self._trades, f"trades_{name}_{ts}.csv", btn, "⬇ Save Trades CSV")

    def _export_label_stats(self):
        name = self.state.active_strategy or "strategy"; ts = datetime.now().strftime("%Y%m%d_%H%M%S")
        btn = self.sender()
        if not isinstance(btn, QPushButton): btn = QPushButton()
        self._export_df(self._label_stats_df, f"label_stats_{name}_{ts}.csv", btn, "⬇ Save Label Stats")

    def _export_mfe_mae(self):
        name = self.state.active_strategy or "strategy"; ts = datetime.now().strftime("%Y%m%d_%H%M%S")
        btn = self.sender()
        if not isinstance(btn, QPushButton): btn = QPushButton()
        self._export_df(self._mfe_mae_df, f"mfe_mae_{name}_{ts}.csv", btn, "⬇ Save MFE/MAE CSV")

    def _export_tp_decomp(self):
        name = self.state.active_strategy or "strategy"; ts = datetime.now().strftime("%Y%m%d_%H%M%S")
        btn = self.sender()
        if not isinstance(btn, QPushButton): btn = QPushButton()
        self._export_df(self._tp_df, f"tp_sl_split_{name}_{ts}.csv", btn, "⬇ Save TP/SL Split CSV")

    def _export_all_analytics(self):
        """Full CSV export — download only, not for clipboard."""
        name = self.state.active_strategy or "strategy"; ts = datetime.now().strftime("%Y%m%d_%H%M%S")
        dfs = {}
        if self._last_stats:
            dfs["summary"] = pd.DataFrame([self._last_stats])
        if self._label_stats_df is not None and not self._label_stats_df.empty: dfs["label_stats"] = self._label_stats_df
        if self._trades is not None and not self._trades.empty:
            for fn, key in [(time_of_day_stats,"time_of_day"),(zone_reentry_stats,"zone_reentry"),(per_label_loss_streaks,"loss_streaks")]:
                try:
                    r = fn(self._trades)
                    if not r.empty: dfs[key] = r
                except: pass
            # tp_decomposition: pass completed_trades for fast path
            try:
                r = tp_decomposition(self._trades, completed_trades=self._completed_trades)
                if not r.empty: dfs["tp_decomposition"] = r
            except: pass
        if self._completed_trades is not None and not self._completed_trades.empty:
            for fn, key in [(mfe_mae_percentiles,"mfe_mae"),(holding_time_stats,"holding_time"),(profile_win_rates,"profile_win_rates")]:
                try:
                    r = fn(self._completed_trades)
                    if not r.empty: dfs[key] = r
                except: pass
        if not dfs: self._flash_button(self.btn_export_all, "⬇ Export All Analytics", "⚠ No data", 2000); return
        lines = []
        for section, df in dfs.items(): lines.append(f"### {section}"); lines.append(df.to_csv(index=False)); lines.append("")
        save_text_for_download("\n".join(lines), f"all_analytics_{name}_{ts}.csv")
        self._flash_button(self.btn_export_all, "⬇ Export All Analytics", f"✅ {len(dfs)} sections saved!")

    def _copy_for_ai(self):
        name = self.state.active_strategy or "(none)"
        st = self._last_stats
        lines = []
        lines.append(f"=== STRATEGY: {name} | {self.state.symbol} @ {self.state.interval} ===")
        lines.append("")

        # ── 1. KPI Summary ──
        if st:
            lines.append("--- KPI SUMMARY ---")
            lines.append(f"  Trades: {st.get('n_trades',0)}  |  Win Rate: {st.get('win_rate',0)*100:.1f}%  |  PF: {st.get('profit_factor',0):.2f}")
            lines.append(f"  Total PnL: ${st.get('pnl_total',0):+,.2f}  |  Max DD: ${st.get('max_dd',0):,.2f}")
            lines.append(f"  Avg Win: ${st.get('avg_win',0):,.2f} ({st.get('avg_win_pct',0):+.2f}%)  |  Avg Loss: ${st.get('avg_loss',0):,.2f} ({st.get('avg_loss_pct',0):+.2f}%)")
            lines.append(f"  R²: {st.get('r_squared',0.0):.3f}  |  Sortino: {st.get('sortino',0.0):.2f}")
            lines.append("")

        # ── 2. Market Context ──
        pr = self._price_range
        if not pr:
            try: pr = price_range_stats(self._candles) if not self._candles.empty else {}
            except: pr = {}
        if pr and pr.get("high", 0) > 0:
            lines.append("--- MARKET CONTEXT ---")
            lines.append(f"  Period High: ${pr['high']:,.0f}  |  Low: ${pr['low']:,.0f}  |  Range: {pr.get('range_pct',0):.1f}%")
            lines.append(f"  Open→Close: ${pr.get('open_price',0):,.0f} → ${pr.get('close_price',0):,.0f} ({pr.get('move_pct',0):+.1f}%)  |  Direction: {pr.get('direction','?')}")
            lines.append(f"  Avg Bar Range: {pr.get('avg_bar_range_pct',0):.3f}%  |  Max Bar Range: {pr.get('max_bar_range_pct',0):.3f}%")
            lines.append("")

        # ── 3. Profile Breakdown ──
        pwr = self._profile_wr
        if pwr is None and self._completed_trades is not None and not self._completed_trades.empty:
            try: pwr = profile_win_rates(self._completed_trades)
            except: pwr = None
        if pwr is not None and not pwr.empty:
            lines.append("--- WIN RATE BY PROFILE ---")
            lines.append(f"  {'Profile':<12} {'N':>5} {'Win%':>6} {'PF':>6} {'PnL$':>10} {'AvgBars':>8}")
            lines.append("  " + "-" * 52)
            for _, r in pwr.iterrows():
                lines.append(
                    f"  {str(r.get('profile','')):<12} {int(r.get('trades',0)):>5} "
                    f"{r.get('win_pct',0):>5.1f}% {r.get('pf',0):>6.2f} "
                    f"{r.get('total_pnl',0):>+9,.1f} {r.get('avg_bars_held',0):>7.0f}"
                )
            lines.append("")

        # ── 4. R-Multiple Distribution ──
        rm = self._r_multiple
        if not rm and self._completed_trades is not None and not self._completed_trades.empty:
            try: rm = r_multiple_stats(self._completed_trades)
            except: rm = {}
        if rm and rm.get("avg_r", 0) != 0:
            lines.append("--- R-MULTIPLE (reward vs risk) ---")
            lines.append(f"  Avg R: {rm.get('avg_r',0):+.2f}  |  Median R: {rm.get('median_r',0):+.2f}")
            lines.append(f"  Best R: {rm.get('best_r',0):+.2f}  |  Worst R: {rm.get('worst_r',0):+.2f}")
            lines.append(f"  Winners avg R: {rm.get('avg_r_winners',0):+.2f}  |  Losers avg R: {rm.get('avg_r_losers',0):+.2f}")
            lines.append(f"  Trades > 1R: {rm.get('pct_above_1r',0):.1f}%  |  Trades > 2R: {rm.get('pct_above_2r',0):.1f}%")
            lines.append("")

        # ── 5. Exit Efficiency ──
        mt = self._mfe_timing
        if not mt and self._completed_trades is not None and not self._completed_trades.empty:
            try: mt = entry_to_mfe_timing(self._completed_trades)
            except: mt = {}
        if mt and mt.get("avg_bars_held", 0) > 0:
            lines.append("--- EXIT EFFICIENCY ---")
            lines.append(f"  Avg Bars Held: {mt.get('avg_bars_held',0):.0f}  |  Median: {mt.get('median_bars_held',0):.0f}")
            lines.append(f"  Avg MFE/bar: {mt.get('avg_mfe_per_bar_pct',0):.4f}%  |  MFE > MAE: {mt.get('pct_mfe_gt_mae',0):.1f}% of trades")
            lines.append(f"  Avg MFE: {mt.get('avg_mfe_pct',0):.3f}%  |  Avg MAE: {mt.get('avg_mae_pct',0):.3f}%")
            lines.append(f"  Exit Efficiency: {mt.get('exit_efficiency_pct',0):.1f}% (realized / available MFE)")
            lines.append("")

        # ── 6. ALL Per-Label Stats ──
        if self._label_stats_df is not None and not self._label_stats_df.empty:
            ls = self._label_stats_df
            lines.append(f"--- PER-LABEL STATS ({len(ls)} labels, sorted by PnL%) ---")
            lines.append(f"  {'Label':<35} {'N':>4} {'Win%':>6} {'TP1%':>6} {'PF':>6} {'AvgW%':>7} {'AvgL%':>7} {'RunUp%':>7} {'PnL$':>10} {'PnL%':>8}")
            lines.append("  " + "-" * 105)
            for _, r in ls.iterrows():
                lbl = str(r.get("label", ""))[:34]
                lines.append(
                    f"  {lbl:<35} {int(r.get('trades',0)):>4} "
                    f"{r.get('win_pct',0):>5.1f}% {r.get('tp1_pct',0):>5.1f}% "
                    f"{r.get('pf',0):>6.2f} "
                    f"{r.get('avg_win_pct',0):>+6.2f}% "
                    f"{r.get('avg_loss_pct',0):>+6.2f}% "
                    f"{r.get('avg_runup_pct',0):>+6.2f}% "
                    f"{r.get('total_pnl_usd',0):>+9,.1f} "
                    f"{r.get('total_pnl_pct',0):>+7.2f}%"
                )
            n_total = int(ls["trades"].sum())
            n_profitable = int((ls["total_pnl_pct"] > 0).sum())
            total_pnl = float(ls["total_pnl_usd"].sum())
            lines.append(f"  --- {len(ls)} labels: {n_profitable} profitable, {len(ls)-n_profitable} losing | Combined PnL: ${total_pnl:+,.1f}")
            lines.append("")

        # ── 7. Time-of-Day ──
        try:
            tod = time_of_day_stats(self._trades) if not self._trades.empty else pd.DataFrame()
            if not tod.empty:
                active = tod[tod["trades"] > 0].copy()
                if not active.empty:
                    lines.append("--- TIME-OF-DAY (best/worst UTC hours) ---")
                    best3 = active.nlargest(3, "total_pnl")
                    worst3 = active.nsmallest(3, "total_pnl")
                    for _, r in best3.iterrows():
                        lines.append(f"  BEST  {int(r['hour']):02d}:00  {int(r['trades'])} trades  WR={r['win_pct']:.0f}%  PnL=${r['total_pnl']:+,.1f}")
                    for _, r in worst3.iterrows():
                        lines.append(f"  WORST {int(r['hour']):02d}:00  {int(r['trades'])} trades  WR={r['win_pct']:.0f}%  PnL=${r['total_pnl']:+,.1f}")
                    lines.append("")
        except: pass

        # ── 8. TP Decomposition ──
        try:
            tp = tp_decomposition(self._trades, completed_trades=self._completed_trades) if not self._trades.empty else pd.DataFrame()
            if not tp.empty:
                all_row = tp[tp["label"] == "(all)"]
                if not all_row.empty:
                    r = all_row.iloc[0]
                    lines.append("--- TP/SL DECOMPOSITION ---")
                    lines.append(f"  TP1: ${r.get('tp1_pnl',0):+,.1f} ({int(r.get('tp1_count',0))} fills)")
                    lines.append(f"  TP2: ${r.get('tp2_pnl',0):+,.1f} ({int(r.get('tp2_count',0))} fills)")
                    lines.append(f"  SL:  ${r.get('sl_pnl',0):+,.1f} ({int(r.get('sl_count',0))} fills)")
                    lines.append(f"  Other: ${r.get('other_pnl',0):+,.1f} ({int(r.get('other_count',0))} fills)")
                    lines.append("")
        except: pass

        # ── 9. Loss Streaks ──
        try:
            streaks = compute_loss_streaks(self._trades) if not self._trades.empty else []
            if streaks:
                worst = max(streaks, key=lambda s: s["length"])
                lines.append("--- LOSS STREAKS ---")
                lines.append(f"  {len(streaks)} streak(s) total | Worst: {worst['length']} consecutive losses (${worst['cum_loss']:+,.1f})")
                lines.append("")
        except: pass

        # ── 10. MFE/MAE Percentiles ──
        try:
            if self._completed_trades is not None and not self._completed_trades.empty:
                mfe = mfe_mae_percentiles(self._completed_trades)
                if not mfe.empty:
                    all_row = mfe[mfe["label"] == "(all)"]
                    if not all_row.empty:
                        r = all_row.iloc[0]
                        lines.append("--- MFE/MAE PERCENTILES ---")
                        lines.append(f"  MFE: p25={r.get('mfe_p25',0):+.2f}%  p50={r.get('mfe_p50',0):+.2f}%  p75={r.get('mfe_p75',0):+.2f}%  p95={r.get('mfe_p95',0):+.2f}%")
                        lines.append(f"  MAE: p25={r.get('mae_p25',0):+.2f}%  p50={r.get('mae_p50',0):+.2f}%  p75={r.get('mae_p75',0):+.2f}%  p95={r.get('mae_p95',0):+.2f}%")
                        lines.append("")
        except: pass

        text = "\n".join(lines)

        cb = QApplication.clipboard()
        if cb: cb.setText(text)

        ts_str = datetime.now().strftime("%Y%m%d_%H%M%S")
        save_text_for_download(text, f"ai_{name}_{ts_str}.txt")

        n_chars = len(text)
        self._flash_button(self.btn_copy_ai, "📋 Copy Stats for AI", f"✅ Copied ({n_chars:,} chars)")