"""
Enhanced finplot trading application — main window with tabbed panels.

THREAD ARCHITECTURE (v2):
  ┌─────────────┐     ┌──────────────────┐     ┌──────────────────┐
  │ DataWorker   │     │ IndicatorWorker  │     │ AnalyticsWorker  │
  │ (price data) │     │ (indicator data) │     │ (strategy stats) │
  │  2-8s cycle  │     │  8-30s cycle     │     │  on-demand       │
  └──────┬───────┘     └────────┬─────────┘     └────────┬─────────┘
         │ data_ready           │ indicator_*_ready       │ results_ready
         ▼                      ▼                         ▼
  ┌─────────────────────────────────────────────────────────────────┐
  │                    Qt Main Thread (UI)                          │
  │  ChartWidget  │  IndicatorPanel  │  StrategyPanel  │  Accounts │
  └─────────────────────────────────────────────────────────────────┘

Benefits:
  - Slow indicator queries don't delay candle updates
  - Heavy stats computation doesn't block the UI
  - Each thread has its own adaptive polling cycle
"""
import sys
import os
from pathlib import Path
from datetime import datetime

sys.path.insert(0, str(Path(__file__).parent.parent))

import pandas as pd

from PyQt6.QtWidgets import (
    QApplication, QMainWindow, QWidget, QVBoxLayout, QHBoxLayout,
    QTabWidget, QComboBox, QCheckBox, QLabel, QPushButton,
    QGroupBox, QFormLayout, QDateEdit, QStatusBar, QDockWidget,
    QDoubleSpinBox,
)
from PyQt6.QtCore import Qt, QDate, QTimer, pyqtSignal
from PyQt6.QtGui import QFont

import finplot as fplt
import pyqtgraph as _pg

# PERF: disable antialiasing globally (VNC framebuffer is already 8-bit
# downsampled, so AA buys nothing visible but costs significantly in
# software rendering). Enable foreground antialiasing only on important
# lines if needed via per-item pen settings.
_pg.setConfigOptions(
    antialias=False,
    # Use background fill via numpy instead of Qt's paint-each-pixel path.
    useNumba=True,
    # Skip finite-checks on plot data — we already sanitise upstream.
    crashWarning=False,
)

from state import AppState
import profiles
from layout import ChartWidget
from data_thread import DataWorker
from indicator_thread import IndicatorWorker
from redis_live_thread import RedisLiveThread
from analytics_thread import AnalyticsWorker
from panels.indicator_panel import IndicatorPanel
from panels.strategy_panel import StrategyPanel
from panels.accounts_panel import AccountsPanel


class Sidebar(QWidget):
    """Left sidebar — market selection, time range, display options."""

    # Emitted when the user picks a strategy view profile. MainWindow applies
    # it (sets candle source + interval + signal stream atomically) and refreshes.
    profile_selected = pyqtSignal(str)

    def __init__(self, state: AppState):
        super().__init__()
        self.state = state
        self.setFixedWidth(260)
        self._build()
        self._connect()
        self._update_intervals(self.state.candle_source)

    def _build(self):
        layout = QVBoxLayout(self)
        layout.setContentsMargins(8, 8, 8, 8)

        # ── Strategy Profile (one-click switch) ──────────
        # Sets candle source + interval + signal stream together so switching
        # e.g. cctr ↔ range_trading is a single selection. See strategy_profiles.toml.
        _profile_names = profiles.list_profiles()
        if _profile_names:
            grp_profile = QGroupBox("Strategy Profile")
            pform = QFormLayout()
            self.cb_profile = QComboBox()
            self.cb_profile.addItems(_profile_names)
            if self.state.active_profile in _profile_names:
                self.cb_profile.setCurrentText(self.state.active_profile)
            pform.addRow("Profile:", self.cb_profile)
            grp_profile.setLayout(pform)
            layout.addWidget(grp_profile)
        else:
            self.cb_profile = None

        # ── Market Selection ─────────────────────────────
        grp_market = QGroupBox("Market Selection")
        form = QFormLayout()

        self.cb_symbol = QComboBox()
        self.cb_symbol.addItems(AppState.SYMBOLS)
        self.cb_symbol.setCurrentText(self.state.symbol)
        form.addRow("Symbol:", self.cb_symbol)

        self.cb_source = QComboBox()
        self.cb_source.addItems(AppState.SOURCES)
        self.cb_source.setCurrentText(self.state.candle_source)
        form.addRow("Source:", self.cb_source)

        self.cb_interval = QComboBox()
        self.cb_interval.addItems(self.state.available_intervals)
        self.cb_interval.setCurrentText(self.state.interval)
        form.addRow("Interval:", self.cb_interval)

        grp_market.setLayout(form)
        layout.addWidget(grp_market)

        # ── Time Range ───────────────────────────────────
        grp_time = QGroupBox("Time Range")
        form2 = QFormLayout()

        self.cb_lookback = QComboBox()
        self.cb_lookback.addItems(AppState.LOOKBACKS)
        self.cb_lookback.setCurrentText(self.state.lookback)
        form2.addRow("Lookback:", self.cb_lookback)

        # If state has persisted date_from/date_to (e.g. from preset), default
        # "Use custom dates" to ON and seed the QDateEdits from them.
        _has_custom_dates = (self.state._date_from is not None
                             and self.state._date_to is not None)
        self.chk_custom_dates = QCheckBox("Use custom dates")
        self.chk_custom_dates.setChecked(_has_custom_dates)
        form2.addRow(self.chk_custom_dates)

        _df = self.state._date_from
        _dt = self.state._date_to
        self.de_from = QDateEdit()
        self.de_from.setCalendarPopup(True)
        self.de_from.setDate(QDate(_df.year, _df.month, _df.day) if _df else QDate.currentDate().addDays(-7))
        self.de_from.setEnabled(_has_custom_dates)
        self.de_from.setDisplayFormat("yyyy-MM-dd")
        form2.addRow("From:", self.de_from)

        self.de_to = QDateEdit()
        self.de_to.setCalendarPopup(True)
        self.de_to.setDate(QDate(_dt.year, _dt.month, _dt.day) if _dt else QDate.currentDate())
        self.de_to.setEnabled(_has_custom_dates)
        self.de_to.setDisplayFormat("yyyy-MM-dd")
        form2.addRow("To:", self.de_to)

        self.btn_apply_dates = QPushButton("📅 Apply Dates")
        self.btn_apply_dates.setEnabled(_has_custom_dates)
        form2.addRow(self.btn_apply_dates)

        self.btn_clear_dates = QPushButton("❌ Clear Dates")
        self.btn_clear_dates.setEnabled(False)
        form2.addRow(self.btn_clear_dates)

        grp_time.setLayout(form2)
        layout.addWidget(grp_time)

        # ── Display Options ──────────────────────────────
        grp_display = QGroupBox("Display")
        vbox = QVBoxLayout()
        self.chk_signals = QCheckBox("Show Signals")
        self.chk_signals.setChecked(self.state.show_signals)
        self.chk_trades = QCheckBox("Show Trades")
        self.chk_trades.setChecked(self.state.show_trades)
        self.chk_tp_sl = QCheckBox("Show TP/SL")
        self.chk_tp_sl.setChecked(self.state.show_tp_sl)
        for w in (self.chk_signals, self.chk_trades, self.chk_tp_sl):
            vbox.addWidget(w)
        grp_display.setLayout(vbox)
        layout.addWidget(grp_display)

        # ── Live Controls ────────────────────────────────
        grp_live = QGroupBox("Live Data")
        hbox = QHBoxLayout()
        self.chk_live = QCheckBox("Auto-Refresh")
        self.chk_live.setChecked(self.state.auto_refresh)
        hbox.addWidget(self.chk_live)
        self.btn_refresh = QPushButton("🔄 Refresh")
        hbox.addWidget(self.btn_refresh)
        grp_live.setLayout(hbox)
        layout.addWidget(grp_live)

        layout.addStretch()

    def _connect(self):
        if self.cb_profile is not None:
            self.cb_profile.currentTextChanged.connect(self.profile_selected.emit)
        self.cb_symbol.currentTextChanged.connect(lambda v: setattr(self.state, "symbol", v))
        self.cb_source.currentTextChanged.connect(lambda v: setattr(self.state, "candle_source", v))
        self.cb_interval.currentTextChanged.connect(lambda v: setattr(self.state, "interval", v))
        self.cb_lookback.currentTextChanged.connect(lambda v: setattr(self.state, "lookback", v))

        self.chk_signals.toggled.connect(lambda v: self._set_disp("show_signals", v))
        self.chk_trades.toggled.connect(lambda v: self._set_disp("show_trades", v))
        self.chk_tp_sl.toggled.connect(lambda v: self._set_disp("show_tp_sl", v))

        self.chk_live.toggled.connect(self._toggle_live)
        self.state.candle_source_changed.connect(self._update_intervals)

        self.chk_custom_dates.toggled.connect(self._toggle_custom_dates)
        self.btn_apply_dates.clicked.connect(self._apply_dates)
        self.btn_clear_dates.clicked.connect(self._clear_dates)

    def _set_disp(self, attr, val):
        setattr(self.state, attr, val)
        self.state.display_changed.emit()

    def _toggle_live(self, on):
        self.state.auto_refresh = on
        self.state.refresh_toggled.emit(on)

    def _toggle_custom_dates(self, on):
        self.de_from.setEnabled(on)
        self.de_to.setEnabled(on)
        self.btn_apply_dates.setEnabled(on)
        self.btn_clear_dates.setEnabled(on)
        if not on:
            self._clear_dates()

    def _apply_dates(self):
        d_from = self.de_from.date().toPyDate()
        d_to = self.de_to.date().toPyDate()
        self.state.set_date_range(
            datetime.combine(d_from, datetime.min.time()),
            datetime.combine(d_to, datetime.max.time()),
        )

    def _clear_dates(self):
        self.state.set_date_range(None, None)

    def _update_intervals(self, source):
        from common import redis_streams as rs
        sym = self.state.symbol
        try:
            found = rs.available_nautilus_intervals(sym)
            if found:
                self.state.available_intervals = found
                # Block signals during the clear/addItems churn so the connected
                # `currentTextChanged → state.interval` lambda doesn't fire with
                # transient empty / wrong values and overwrite the loaded preset.
                blocked = self.cb_interval.signalsBlocked()
                self.cb_interval.blockSignals(True)
                try:
                    self.cb_interval.clear()
                    self.cb_interval.addItems(found)
                    if self.state.interval not in found:
                        self.state.interval = found[0]
                    self.cb_interval.setCurrentText(self.state.interval)
                finally:
                    self.cb_interval.blockSignals(blocked)
        except Exception as e:
            print(f"Interval update error: {e}")


class MainWindow(QMainWindow):
    def __init__(self):
        super().__init__()
        self.setWindowTitle("Finplot Trading Dashboard")
        self.resize(1600, 1000)
        self._apply_dark_theme()

        self.state = AppState()
        self._last_screen_geo = None

        # ── Sidebar ──────────────────────────────────────
        self.sidebar = Sidebar(self.state)
        dock = QDockWidget("Controls", self)
        dock.setWidget(self.sidebar)
        dock.setFeatures(QDockWidget.DockWidgetFeature.DockWidgetMovable)
        self.addDockWidget(Qt.DockWidgetArea.LeftDockWidgetArea, dock)

        # ── Central tabs ─────────────────────────────────
        self.tabs = QTabWidget()
        self.tabs.setTabPosition(QTabWidget.TabPosition.North)

        self.chart_widget = ChartWidget(self.state)
        self.chart_widget.hover_entry_changed.connect(self._on_hover_entry)
        self.tabs.addTab(self.chart_widget, "📊 Charts")

        self.indicator_panel = IndicatorPanel(self.state)
        self.tabs.addTab(self.indicator_panel, "🧩 Indicators")

        # ── Create AnalyticsWorker BEFORE StrategyPanel ──
        self.analytics_worker = AnalyticsWorker()
        self.analytics_worker.start()

        self.strategy_panel = StrategyPanel(self.state, self.analytics_worker)
        self.tabs.addTab(self.strategy_panel, "🎯 Strategies")

        self.accounts_panel = AccountsPanel(self.state)
        self.tabs.addTab(self.accounts_panel, "👤 Accounts")

        self.setCentralWidget(self.tabs)
        # Land on Charts tab by default (index 0) so the audit view is the first thing visible.
        self.tabs.setCurrentIndex(0)

        # ── Data Worker (candles, signals, trades) ───────
        self.data_worker = DataWorker(self.state)
        self.data_worker.data_ready.connect(self._on_data)
        self.data_worker.start()

        # ── Indicator Worker (separate thread) ───────────
        self.indicator_worker = IndicatorWorker(self.state)
        self.indicator_worker.indicator_data_ready.connect(self._on_indicator_data)
        self.indicator_worker.indicator_status_ready.connect(self._on_indicator_status)
        self.indicator_worker.start()

        # ── Redis Live Worker (nautilus_service streams) ─
        self.redis_worker = RedisLiveThread(self.state)
        self.redis_worker.redis_indicators_ready.connect(self._on_redis_indicators)
        self.redis_worker.redis_pivots_ready.connect(self._on_redis_pivots)
        self.redis_worker.redis_signals_ready.connect(self._on_redis_signals)
        self.redis_worker.redis_zones_ready.connect(self._on_redis_zones)
        self.redis_worker.redis_portfolio_ready.connect(self.strategy_panel.update_live_portfolio_stats)
        self.redis_worker.start()

        # ── Start backfill notification listener ─────────
        from notify_listener import start_listener
        self._notify_server = start_listener()

        # ── Start HTTP download server for CSV exports ───
        from download_server import start_download_server
        self._download_server = start_download_server()

        # ── Status bar ───────────────────────────────────
        self.status = QStatusBar()
        self.setStatusBar(self.status)
        self.status.showMessage("Ready — Redis live feed active")

        # ── Wiring ───────────────────────────────────────
        self.sidebar.btn_refresh.clicked.connect(self._refresh_all)
        self.sidebar.profile_selected.connect(self._on_profile_selected)
        self.strategy_panel.strategy_started.connect(self._on_strategy_started)
        self.strategy_panel.strategy_stopped.connect(self._on_strategy_stopped)
        self.tabs.currentChanged.connect(self._on_tab_changed)

        # ── Screen geometry tracking ─────────────────────
        self._setup_screen_tracking()

        # ── Restore last-used strategy profile ───────────
        # Re-apply on startup so finplot opens on the right candles/signals and
        # scripts/bt/view.sh only has to write `active_profile` to the state file.
        if self.state.active_profile and profiles.get_profile(self.state.active_profile):
            self._on_profile_selected(self.state.active_profile)

    def _refresh_all(self):
        """Force-refresh all workers."""
        self.data_worker.force_refresh()
        self.indicator_worker.force_refresh()
        self.redis_worker.force_refresh()

    def _on_tab_changed(self, index: int):
        self.state.charts_active = (index == 0)
        if index == 0:
            self._refresh_all()
        elif index == 2 and self.strategy_panel.cb_strategy.count() == 0:
            self.strategy_panel._load_streams()

    def _setup_screen_tracking(self):
        screen = QApplication.primaryScreen()
        if screen:
            self._last_screen_geo = screen.availableGeometry()
            screen.geometryChanged.connect(self._on_screen_geometry_changed)
            screen.availableGeometryChanged.connect(self._on_screen_geometry_changed)

        QApplication.instance().primaryScreenChanged.connect(self._on_primary_screen_changed)

        self._screen_poll_timer = QTimer(self)
        self._screen_poll_timer.timeout.connect(self._poll_screen_geometry)
        self._screen_poll_timer.start(10000)

    def _on_primary_screen_changed(self, screen):
        if screen:
            screen.geometryChanged.connect(self._on_screen_geometry_changed)
            screen.availableGeometryChanged.connect(self._on_screen_geometry_changed)
            self._on_screen_geometry_changed(screen.availableGeometry())

    def _on_screen_geometry_changed(self, geo):
        if self._last_screen_geo and geo == self._last_screen_geo:
            return
        self._last_screen_geo = geo
        QTimer.singleShot(300, self._re_maximize)

    def _poll_screen_geometry(self):
        screen = QApplication.primaryScreen()
        if not screen:
            return
        geo = screen.availableGeometry()
        if self._last_screen_geo and geo != self._last_screen_geo:
            self._on_screen_geometry_changed(geo)

    def _re_maximize(self):
        self.showNormal()
        QTimer.singleShot(50, self.showMaximized)
        QTimer.singleShot(500, self._after_resize_refresh)

    def _after_resize_refresh(self):
        if self.chart_widget._candle_item_exists:
            fplt.refresh()

    # ── Data callbacks ───────────────────────────────────

    def _on_data(self, data_map):
        n_c = len(data_map.get("candles", []))

        # Only do chart rendering work when Charts tab is active
        if self.state.charts_active:
            self.chart_widget.update_data(data_map)

        # Strategy panel always gets data (for stats tables)
        self.strategy_panel.update_data(data_map)

        # Status-bar counts: DataWorker now only ships candles (signals/trades
        # arrive via RedisLiveThread). Split the merged signal frame into
        # entries / exits so the readout reflects strategy structure (not
        # just total markers). `reason` ∈ {"enter","exit"} is set in
        # ChartWidget.update_redis_signals when it translates the Redis
        # schema into the trade-renderer schema.
        sig_df = getattr(self.chart_widget, "_last_signals", None)
        if sig_df is not None and not sig_df.empty and "reason" in sig_df.columns:
            n_total   = len(sig_df)
            n_entries = int((sig_df["reason"] == "enter").sum())
            n_exits   = int((sig_df["reason"] == "exit").sum())
            sig_str   = f"{n_total} signals ({n_entries} entries / {n_exits} exits)"
        else:
            sig_str = "0 signals"

        self.status.showMessage(
            f"{self.state.symbol} @ {self.state.interval}  ·  "
            f"{n_c} candles  ·  {sig_str}"
        )

    def _on_hover_entry(self, entry_info: str):
        """Update status bar with trade entry context on hover. Matches the
        format used by _on_data so the bar doesn't reflow on hover."""
        candles = self.chart_widget._last_candles
        n_c = len(candles) if candles is not None and not candles.empty else 0

        sig_df = self.chart_widget._last_signals
        if sig_df is not None and not sig_df.empty and "reason" in sig_df.columns:
            n_total   = len(sig_df)
            n_entries = int((sig_df["reason"] == "enter").sum())
            n_exits   = int((sig_df["reason"] == "exit").sum())
            sig_str   = f"{n_total} signals ({n_entries} entries / {n_exits} exits)"
        else:
            sig_str = "0 signals"

        base = (f"{self.state.symbol} @ {self.state.interval}  ·  "
                f"{n_c} candles  ·  {sig_str}")
        if entry_info:
            base += f"  |  {entry_info}"
        self.status.showMessage(base)

    def _on_indicator_data(self, ind_data_map):
        if self.state.charts_active:
            self.chart_widget.update_indicators(ind_data_map)

    def _on_indicator_status(self, status_map):
        self.indicator_panel.update_indicator_statuses(status_map)

    # ── Redis live callbacks ─────────────────────────────

    def _on_redis_indicators(self, ind_map):
        """
        ind_map: {display_label: DataFrame[ts, value]}
        Route to chart as live overlay using high-offset indices
        (10_000 + i) to avoid collision with MySQL indicator indices.
        """
        if not self.state.charts_active:
            return
        indexed = {10_000 + i: df for i, df in enumerate(ind_map.values())}
        self.chart_widget.update_indicators(indexed)

    def _on_redis_pivots(self, pivot_map):
        """
        pivot_map: {display_label: DataFrame}
        Pivots use indices 20_000 + i.
        """
        if not self.state.charts_active:
            return
        indexed = {20_000 + i: df for i, df in enumerate(pivot_map.values())}
        self.chart_widget.update_indicators(indexed)
        # Local range-line renderer (the idx-20000 path above is a no-op since
        # _plot_indicators skips idx ≥ len(active_indicators)).
        if hasattr(self.chart_widget, "update_redis_pivots"):
            self.chart_widget.update_redis_pivots(pivot_map)

    def _on_redis_signals(self, df_sig):
        """Forward Redis signals to chart overlay and strategy panel."""
        if self.state.charts_active:
            if hasattr(self.chart_widget, "update_redis_signals"):
                self.chart_widget.update_redis_signals(df_sig)
        self.strategy_panel.update_redis_signals(df_sig)

    def _on_redis_zones(self, zones_map):
        """Forward cctr_zone_fib zone-machine events to the chart overlay.

        zones_map: {display_label: DataFrame} — long-format event rows.
        """
        if not self.state.charts_active:
            return
        if hasattr(self.chart_widget, "update_redis_zones"):
            self.chart_widget.update_redis_zones(zones_map)

    # ── Strategy lifecycle ───────────────────────────────

    def _on_profile_selected(self, name):
        """User picked a strategy view profile — set candle source + interval +
        signal stream in one shot, sync the sidebar source combo, then refresh."""
        prof = profiles.get_profile(name)
        if not prof:
            return
        print(f"[MainWindow] profile_selected: '{name}' → {prof}")
        self.state.apply_profile(name, prof)
        # Clear manually-added indicators (idx 0..N) so the previous profile's
        # panes / VWAP-AVWAP don't linger on the new basis (clear-on-switch).
        self.state.clear_indicators()
        # Drop the previous profile's live overlays (indicators/pivots/zones)
        # before refetching — update_indicators merges, so stale overlays would
        # otherwise persist. The next filtered fetch repopulates the new set.
        if hasattr(self.chart_widget, "clear_live_overlays"):
            self.chart_widget.clear_live_overlays()
        # Auto-load the profile's declared user indicators (the strategy's real
        # inputs, e.g. CVD + OI for range_sfp) so they display without manual add.
        self.indicator_panel.add_profile_indicators(prof.get("user_indicators"))
        # cb_interval re-syncs via candle_source_changed → _update_intervals;
        # cb_source has no state→combo link, so sync it explicitly.
        self.sidebar.cb_source.blockSignals(True)
        self.sidebar.cb_source.setCurrentText(self.state.candle_source)
        self.sidebar.cb_source.blockSignals(False)
        self._refresh_all()

    def _on_strategy_started(self, name):
        print(f"[MainWindow] strategy_started: '{name}'")
        self.state.active_strategy = name
        self.state.auto_refresh = True
        self.sidebar.chk_live.setChecked(True)
        self._refresh_all()

    def _on_strategy_stopped(self, name):
        print(f"[MainWindow] strategy_stopped: '{name}'")
        self.state.active_strategy = None
        self._refresh_all()

    def closeEvent(self, event):
        self._screen_poll_timer.stop()
        self.data_worker.stop()
        self.indicator_worker.stop()
        self.analytics_worker.stop()
        self.redis_worker.stop()
        # Save window geometry so next launch restores position/size.
        try:
            geo = self.normalGeometry()  # use normal (non-maximized) rect
            self.state.window_geometry = {
                "x": geo.x(), "y": geo.y(),
                "w": geo.width(), "h": geo.height(),
                "maximized": self.isMaximized(),
            }
            self.state.save()
        except Exception:
            pass
        event.accept()

    def _apply_dark_theme(self):
        self.setStyleSheet("""
            QMainWindow, QWidget { background-color: #0E1117; color: #D9D9D9; }
            QGroupBox { border: 1px solid #2A2A2A; border-radius: 4px; margin-top: 8px;
                         padding-top: 14px; font-weight: bold; }
            QGroupBox::title { subcontrol-origin: margin; left: 8px; padding: 0 4px; }
            QComboBox, QSpinBox, QDoubleSpinBox, QDateEdit, QLineEdit {
                background: #1e293b; border: 1px solid #334155; border-radius: 3px;
                padding: 4px; color: #D9D9D9; }
            QComboBox::drop-down { border: none; }
            QPushButton { background: #1e293b; border: 1px solid #334155; border-radius: 4px;
                          padding: 6px 12px; color: #D9D9D9; }
            QPushButton:hover { background: #334155; }
            QPushButton:pressed { background: #475569; }
            QCheckBox { spacing: 6px; }
            QTabWidget::pane { border: 1px solid #2A2A2A; }
            QTabBar::tab { background: #1e293b; border: 1px solid #2A2A2A;
                           padding: 8px 16px; margin-right: 2px; color: #9ca3af; }
            QTabBar::tab:selected { background: #0E1117; color: #D9D9D9;
                                     border-bottom: 2px solid #2AAE67; }
            QTableWidget { background: #0E1117; gridline-color: #2A2A2A;
                           alternate-background-color: #1e293b; }
            QHeaderView::section { background: #1e293b; color: #9ca3af;
                                    border: 1px solid #2A2A2A; padding: 4px; }
            QScrollBar:vertical { background: #1e293b; width: 10px; }
            QScrollBar::handle:vertical { background: #475569; border-radius: 4px; min-height: 20px; }
            QDockWidget::title { background: #1e293b; padding: 6px; }
            QStatusBar { background: #1e293b; color: #9ca3af; }
            QListWidget { background: #0E1117; alternate-background-color: #1e293b; }
            QListWidget::item:selected { background: #334155; }
            QTextEdit { background: #0E1117; border: 1px solid #2A2A2A; color: #D9D9D9; }
        """)


def main():
    # Headless snapshot export — bypass the normal UI. Detected by argv so
    # the launcher script doesn't need to know about it.
    if "--export-snapshots" in sys.argv:
        from export_snapshots import run as _run_export
        argv = [a for a in sys.argv[1:] if a != "--export-snapshots"]
        sys.exit(_run_export(argv))

    app = QApplication(sys.argv)
    app.setFont(QFont("Segoe UI", 10))
    window = MainWindow()
    # Restore saved window geometry, or fall back to maximized.
    wg = window.state.window_geometry
    if wg and all(k in wg for k in ("x", "y", "w", "h")):
        window.setGeometry(int(wg["x"]), int(wg["y"]), int(wg["w"]), int(wg["h"]))
        if wg.get("maximized"):
            window.showMaximized()
        else:
            window.show()
    else:
        window.showMaximized()
    sys.exit(app.exec())


if __name__ == "__main__":
    main()