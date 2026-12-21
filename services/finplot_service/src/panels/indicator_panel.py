"""
Indicator management panel — browse catalog, add/remove/toggle indicators.
FIX: Shows per-indicator status (ok, backfilling, timeout, error) in the
     active list so the user knows *why* an indicator is empty.
"""
import sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).parent.parent.parent))

from PyQt6.QtWidgets import (
    QWidget, QVBoxLayout, QHBoxLayout, QLabel, QPushButton,
    QComboBox, QListWidget, QListWidgetItem, QGroupBox,
    QFormLayout, QSpinBox, QDoubleSpinBox, QCheckBox,
    QLineEdit, QScrollArea, QMessageBox, QSplitter,
)
from PyQt6.QtCore import Qt, QTimer
from PyQt6.QtGui import QColor, QFont
from typing import Dict, Any, List, Optional

from common.indicators import (
    load_catalog,
    get_indicator_descriptor,
    schema_defaults_for_indicator,
)
from common.config import load_convert_trades_config, get_intervals, get_mp_intervals
from common.candles_jobs import enqueue_indicator, remove_indicator
from common.keys import build_key

# Pre-computed indicators that bypass the analytics service
PRECOMPUTED_INDICATORS = frozenset({
    "obv", "cvd", "delta", "volume", "open_interest",
    "market_profile", "naked_poc", "daily_profile",
    "vwap", "avwap",
})

PIVOT_INDICATORS = frozenset({
    "zigzag", "zigzag_range", "untouched_open", "divergence",
})

# ── Status display config ────────────────────────────────────────────
STATUS_DISPLAY = {
    "ok":           ("✅", "#2AAE67", ""),
    "loading":      ("⏳", "#FFEB3B", "Loading…"),
    "backfilling":  ("🔄", "#FF9800", ""),       # detail from data_thread
    "empty":        ("◻️",  "#9ca3af", "No data"),
    "timeout":      ("⏰", "#FF5722", "Timed out"),
    "error":        ("❌", "#D64B4B", ""),
    "hidden":       ("🚫", "#666666", "Hidden"),
}


class IndicatorPanel(QWidget):
    """Qt-based indicator manager: catalog browser + active list with status."""

    def __init__(self, state):
        super().__init__()
        self.state = state
        self.catalog_data: Dict[str, Any] = {}
        self.param_widgets: Dict[str, QWidget] = {}
        self.cfg = load_convert_trades_config()
        self.available_intervals = get_intervals(self.cfg)
        self.mp_intervals = get_mp_intervals(self.cfg)

        # Per-indicator status from DataWorker
        self._indicator_statuses: Dict[int, Dict[str, Any]] = {}

        self._build()
        self._load_catalog()
        self._refresh_active_list()

        # React to external indicator changes (e.g. strategy auto-adds)
        state.indicators_changed.connect(self._refresh_active_list)

    # ──────────────────────────────────────────────────────────────
    # PUBLIC: called by MainWindow when DataWorker emits status
    # ──────────────────────────────────────────────────────────────

    def update_indicator_statuses(self, status_map: Dict[int, Dict[str, Any]]):
        """
        Receive per-indicator status from DataWorker.
        status_map: {idx: {"status": str, "detail": str, "rows": int}}
        """
        changed = False
        for idx, info in status_map.items():
            old = self._indicator_statuses.get(idx)
            if old != info:
                self._indicator_statuses[idx] = info
                changed = True
        if changed:
            self._refresh_active_list()

    # ──────────────────────────────────────────────────────────────
    # UI construction
    # ──────────────────────────────────────────────────────────────

    def _build(self):
        layout = QVBoxLayout(self)

        splitter = QSplitter(Qt.Orientation.Horizontal)

        # ── LEFT: Active indicators ──────────────────────
        left = QWidget()
        left_layout = QVBoxLayout(left)
        left_layout.setContentsMargins(0, 0, 0, 0)

        left_layout.addWidget(QLabel("Active Indicators"))

        self.active_list = QListWidget()
        self.active_list.setAlternatingRowColors(True)
        self.active_list.currentItemChanged.connect(self._on_active_selected)
        left_layout.addWidget(self.active_list)

        btn_row = QHBoxLayout()
        self.btn_toggle = QPushButton("👁 Toggle")
        self.btn_toggle.clicked.connect(self._toggle_selected)
        self.btn_toggle.setEnabled(False)
        btn_row.addWidget(self.btn_toggle)

        self.btn_remove = QPushButton("✖ Remove")
        self.btn_remove.setStyleSheet("QPushButton { color: #D64B4B; }")
        self.btn_remove.clicked.connect(self._remove_selected)
        self.btn_remove.setEnabled(False)
        btn_row.addWidget(self.btn_remove)

        left_layout.addLayout(btn_row)

        # Detail + status area
        self.lbl_detail = QLabel("")
        self.lbl_detail.setWordWrap(True)
        self.lbl_detail.setStyleSheet("color: #9ca3af; font-size: 11px; padding: 4px;")
        left_layout.addWidget(self.lbl_detail)

        self.lbl_status_detail = QLabel("")
        self.lbl_status_detail.setWordWrap(True)
        self.lbl_status_detail.setStyleSheet("font-size: 12px; padding: 4px 4px 0 4px;")
        left_layout.addWidget(self.lbl_status_detail)

        splitter.addWidget(left)

        # ── RIGHT: Add new indicator ─────────────────────
        right = QWidget()
        right_layout = QVBoxLayout(right)
        right_layout.setContentsMargins(0, 0, 0, 0)

        grp_add = QGroupBox("Add Indicator")
        add_layout = QVBoxLayout()

        form = QFormLayout()

        self.cb_indicator = QComboBox()
        self.cb_indicator.addItems(sorted(PRECOMPUTED_INDICATORS))
        self.cb_indicator.currentTextChanged.connect(self._on_indicator_selected)
        form.addRow("Indicator:", self.cb_indicator)

        self.cb_source = QComboBox()
        self.cb_source.addItems(["candles", "raw_candles", "renko", "trendreversal"])
        self.lbl_source = QLabel("Source:")
        form.addRow(self.lbl_source, self.cb_source)

        self.cb_pane = QComboBox()
        self.cb_pane.addItems(["overlay", "separate"])
        self.lbl_pane = QLabel("Display:")
        form.addRow(self.lbl_pane, self.cb_pane)

        add_layout.addLayout(form)

        # Dynamic params
        add_layout.addWidget(QLabel("Parameters:"))
        scroll = QScrollArea()
        scroll.setWidgetResizable(True)
        scroll.setMaximumHeight(280)
        self.params_container = QWidget()
        self.params_layout = QVBoxLayout(self.params_container)
        scroll.setWidget(self.params_container)
        add_layout.addWidget(scroll)

        self.btn_add = QPushButton("➕ Add Indicator")
        self.btn_add.setStyleSheet(
            "QPushButton { background: #2AAE67; font-weight: bold; padding: 8px; }"
        )
        self.btn_add.clicked.connect(self._add_indicator)
        add_layout.addWidget(self.btn_add)

        grp_add.setLayout(add_layout)
        right_layout.addWidget(grp_add)
        right_layout.addStretch()

        splitter.addWidget(right)
        splitter.setSizes([350, 400])
        layout.addWidget(splitter)

    # ──────────────────────────────────────────────────────────────
    # Catalog loading
    # ──────────────────────────────────────────────────────────────

    def _load_catalog(self):
        try:
            raw = load_catalog()
            indicators = raw.get("indicators", {})
            if isinstance(indicators, dict):
                self.catalog_data = indicators
                ids = sorted(indicators.keys())
            elif isinstance(indicators, list):
                self.catalog_data = {i["id"]: i for i in indicators if "id" in i}
                ids = sorted(self.catalog_data.keys())
            else:
                ids = []

            # Always include PRECOMPUTED_INDICATORS even when the catalog is empty
            # (catalog service may not be running in local dev/backtest mode).
            for pid in sorted(PRECOMPUTED_INDICATORS):
                if pid not in ids:
                    ids.append(pid)
            ids = sorted(ids)

            self.cb_indicator.clear()
            self.cb_indicator.addItems(ids)
        except Exception as e:
            print(f"[IndicatorPanel] catalog load error: {e}")

    # ──────────────────────────────────────────────────────────────
    # Indicator selection → dynamic param editor
    # ──────────────────────────────────────────────────────────────

    def _on_indicator_selected(self, ind_id: str):
        while self.params_layout.count():
            item = self.params_layout.takeAt(0)
            if item.widget():
                item.widget().deleteLater()
        self.param_widgets.clear()

        if not ind_id:
            return

        # Hide source/display combos for indicators that manage their own config
        hide_source_pane = ind_id in ("untouched_open", "naked_poc")
        for w in (self.cb_source, self.lbl_source, self.cb_pane, self.lbl_pane):
            w.setVisible(not hide_source_pane)

        if ind_id in ("rsi", "obv", "cvd", "delta", "volume", "open_interest"):
            self.cb_pane.setCurrentText("separate")
        else:
            desc = get_indicator_descriptor(ind_id)
            if desc:
                pref = desc.get("output", {}).get("preferred_pane", "overlay")
                self.cb_pane.setCurrentText("separate" if pref == "separate" else "overlay")

        if ind_id == "untouched_open":
            self._build_untouched_open_params()
            return

        if ind_id in PRECOMPUTED_INDICATORS:
            if ind_id == "naked_poc":
                self._build_npoc_params()
            elif ind_id == "market_profile":
                self._build_mp_params()
            else:
                self._build_interval_only()
            return

        defaults = schema_defaults_for_indicator(ind_id, self.state.interval)
        desc = get_indicator_descriptor(ind_id) or {}
        schema = desc.get("params_schema", {})
        props = schema.get("properties", {})

        if not props:
            lbl = QLabel(f"{ind_id} has no parameters")
            self.params_layout.addWidget(lbl)
            return

        for pname, pspec in props.items():
            ptype = pspec.get("type", "string")
            default = defaults.get(pname)

            if pname == "interval":
                w = QComboBox()
                w.addItems(self.available_intervals)
                w.setCurrentText(str(default or self.state.interval))
            elif ptype == "integer":
                w = QSpinBox()
                w.setRange(int(pspec.get("minimum", 1)), int(pspec.get("maximum", 10000)))
                w.setValue(int(default or 10))
            elif ptype == "number":
                w = QDoubleSpinBox()
                w.setRange(0, 100000)
                w.setDecimals(3)
                w.setValue(float(default or 0.0))
            elif ptype == "boolean":
                w = QCheckBox()
                w.setChecked(bool(default))
            elif "enum" in pspec:
                w = QComboBox()
                w.addItems(pspec["enum"])
                if default in pspec["enum"]:
                    w.setCurrentText(str(default))
            else:
                w = QLineEdit(str(default or ""))

            self.params_layout.addWidget(QLabel(pname))
            self.params_layout.addWidget(w)
            self.param_widgets[pname] = w

    def _build_interval_only(self):
        lbl = QLabel("Pre-computed — select interval:")
        self.params_layout.addWidget(lbl)
        w = QComboBox()
        w.addItems(self.available_intervals)
        w.setCurrentText(self.state.interval)
        self.params_layout.addWidget(w)
        self.param_widgets["interval"] = w

    def _build_mp_params(self):
        lbl = QLabel("Market Profile interval:")
        self.params_layout.addWidget(lbl)
        w = QComboBox()
        w.addItems(self.mp_intervals)
        w.setCurrentText(self.mp_intervals[0] if self.mp_intervals else "1d")
        self.params_layout.addWidget(w)
        self.param_widgets["interval"] = w

    def _build_npoc_params(self):
        self.params_layout.addWidget(QLabel("Naked POC timeframes:"))
        cb_d = QCheckBox("Daily (1d)"); cb_d.setChecked(True)
        cb_w = QCheckBox("Weekly (1W)"); cb_w.setChecked(False)
        cb_m = QCheckBox("Monthly (1M)"); cb_m.setChecked(False)
        cb_t = QCheckBox("Show touched levels"); cb_t.setChecked(False)
        for w in (cb_d, cb_w, cb_m, cb_t):
            self.params_layout.addWidget(w)
        self.param_widgets["show_daily"] = cb_d
        self.param_widgets["show_weekly"] = cb_w
        self.param_widgets["show_monthly"] = cb_m
        self.param_widgets["show_touched"] = cb_t

    def _build_untouched_open_params(self):
        self.params_layout.addWidget(QLabel("Naked Levels timeframes:"))
        tfs = [
            ("show_2h", "2-Hour (2h)", True),
            ("show_4h", "4-Hour (4h)", True),
            ("show_daily", "Daily (D)", True),
            ("show_weekly", "Weekly (W)", True),
            ("show_monthly", "Monthly (M)", True),
            ("show_3m", "Quarterly (3M)", True),
            ("show_12m", "Yearly (12M)", True),
        ]
        for key, label, default in tfs:
            cb = QCheckBox(label)
            cb.setChecked(default)
            self.params_layout.addWidget(cb)
            self.param_widgets[key] = cb

        self.params_layout.addWidget(QLabel(""))
        self.params_layout.addWidget(QLabel("Touch behavior:"))

        cb_t = QCheckBox("Show touched levels (dashed)")
        cb_t.setChecked(False)
        cb_t.setToolTip(
            "When checked, levels that have been touched are shown as dashed gray lines "
            "ending at the touch point. When unchecked, only truly untouched levels are shown."
        )
        self.params_layout.addWidget(cb_t)
        self.param_widgets["show_touched"] = cb_t

        cb_toc = QCheckBox("Touch on candle close only")
        cb_toc.setChecked(False)
        cb_toc.setToolTip(
            "When checked, a level is only invalidated when its timeframe period closes.\n"
            "Example: a Daily level touched by a wick at 14:00 stays active until the daily close.\n"
            "When unchecked (default), any wick touch immediately invalidates the level."
        )
        self.params_layout.addWidget(cb_toc)
        self.param_widgets["touch_on_close"] = cb_toc

    # ──────────────────────────────────────────────────────────────
    # Collect params from widgets
    # ──────────────────────────────────────────────────────────────

    def _collect_params(self) -> Dict[str, Any]:
        params: Dict[str, Any] = {}
        for name, widget in self.param_widgets.items():
            if isinstance(widget, QSpinBox):
                params[name] = widget.value()
            elif isinstance(widget, QDoubleSpinBox):
                params[name] = widget.value()
            elif isinstance(widget, QCheckBox):
                params[name] = widget.isChecked()
            elif isinstance(widget, QComboBox):
                params[name] = widget.currentText()
            elif isinstance(widget, QLineEdit):
                params[name] = widget.text()
        return params

    # ──────────────────────────────────────────────────────────────
    # Add indicator
    # ──────────────────────────────────────────────────────────────

    def add_profile_indicators(self, specs) -> None:
        """Auto-add a strategy profile's declared user indicators (called on
        profile switch, after the manual set is cleared). `specs` is a list of
        {id, pane?, params?, source?, display_name?} dicts from strategy_profiles.toml.

        We do NO network here — the IndicatorWorker builds the analytics key and
        enqueues on its OWN thread when `indicator_key` is missing (see
        indicator_thread.py), and retries each cycle, so a down key-server only
        shows an error badge that self-heals when the stack comes back up. Doing
        build_key/enqueue here would freeze the UI thread on retries."""
        batch = []
        for spec in (specs or []):
            ind_id = spec.get("id")
            if not ind_id:
                continue
            params = dict(spec.get("params") or {})
            interval_val = params.pop("interval", self.state.interval)
            source_full = spec.get("source") or "candles.close"
            display_name = spec.get("display_name") or ind_id.upper()
            pane = spec.get("pane") or (
                "separate" if ind_id in ("rsi", "obv", "cvd", "delta", "volume", "open_interest")
                else "overlay"
            )
            # Precomputed ids carry only the interval; analytics ids keep their
            # schema params (dev/depth/source/…) so the worker can build the key.
            ind_params = ({"interval": interval_val}
                          if ind_id in PRECOMPUTED_INDICATORS
                          else {**params, "interval": interval_val})
            batch.append({
                "id": ind_id, "params": ind_params, "pane": pane,
                "source": source_full, "visible": True, "strategy_source": None,
                "indicator_key": None, "display_name": display_name,
            })
        if batch:
            self.state.add_indicators_batch(batch)
            self._refresh_active_list()

    def _add_indicator(self):
        ind_id = self.cb_indicator.currentText()
        if not ind_id:
            QMessageBox.warning(self, "Error", "Select an indicator first")
            return

        params = self._collect_params()
        interval_val = params.pop("interval", self.state.interval)
        source_base = self.cb_source.currentText()
        source_full = f"{source_base}.close"
        pane = self.cb_pane.currentText()

        if ind_id == "naked_poc":
            self.state.add_indicator(
                ind_id=ind_id, params=params, pane=pane, source=source_full,
            )
            intervals = []
            if params.get("show_daily", True): intervals.append("1d")
            if params.get("show_weekly", False): intervals.append("1W")
            if params.get("show_monthly", False): intervals.append("1M")
            QMessageBox.information(self, "Added", f"Naked POC ({', '.join(intervals or ['1d'])})")
            self._refresh_active_list()
            return

        if ind_id == "untouched_open":
            params_cleaned = {k: v for k, v in params.items() if k != "interval"}
            source_full = "candles.close"
            pane = "overlay"
            try:
                key = build_key(id=ind_id, params=params_cleaned, timeframe="1m", source=source_full)
            except Exception as e:
                QMessageBox.warning(self, "Error", f"Key build failed: {e}")
                return
            enqueue_indicator(self.state.symbol, key)
            self.state.add_indicator(ind_id=ind_id, params=params, pane=pane, source=source_full, indicator_key=key)
            self._refresh_active_list()
            return

        if ind_id in PRECOMPUTED_INDICATORS:
            self.state.add_indicator(ind_id=ind_id, params={"interval": interval_val}, pane=pane, source=source_full)
            self._refresh_active_list()
            return

        params_cleaned = {k: v for k, v in params.items() if k != "interval"}
        try:
            key = build_key(id=ind_id, params=params_cleaned, timeframe=interval_val, source=source_full)
        except Exception as e:
            QMessageBox.warning(self, "Error", f"Key build failed: {e}")
            return

        result = enqueue_indicator(self.state.symbol, key)
        if result.get("status") in ("enqueued", "exists", "ok"):
            self.state.add_indicator(
                ind_id=ind_id,
                params={**params_cleaned, "interval": interval_val},
                pane=pane, source=source_full, indicator_key=key,
            )
            self._refresh_active_list()
        else:
            QMessageBox.warning(self, "Error", f"Enqueue failed: {result.get('error')}")

    # ──────────────────────────────────────────────────────────────
    # Active indicator list — now with status badges
    # ──────────────────────────────────────────────────────────────

    def _refresh_active_list(self):
        # Remember selection
        current_idx = None
        current_item = self.active_list.currentItem()
        if current_item:
            current_idx = current_item.data(Qt.ItemDataRole.UserRole)

        self.active_list.clear()
        for i, ind in enumerate(self.state.active_indicators):
            vis = ind.get("visible", True)
            name = ind.get("display_name") or ind["id"].upper()
            pane = ind.get("pane", "overlay")
            strategy = ind.get("strategy_source")

            # ── Status badge ─────────────────────────────────
            status_info = self._indicator_statuses.get(i, {})
            status_key = status_info.get("status", "")
            status_detail = status_info.get("detail", "")
            rows = status_info.get("rows", 0)

            icon, color, default_detail = STATUS_DISPLAY.get(
                status_key, ("❓", "#9ca3af", "")
            )

            if not vis:
                icon, color = "🚫", "#666666"

            # Build display text
            parts = [f"{icon} {name}"]
            parts.append(f"[{pane}]")
            if strategy:
                parts.append(f"← {strategy}")

            # Status hint on the right
            if status_key == "ok" and rows > 0:
                parts.append(f"({rows:,})")
            elif status_key in ("backfilling", "timeout", "error", "loading"):
                hint = status_detail or default_detail
                if hint:
                    parts.append(f"— {hint}")

            text = " ".join(parts)

            item = QListWidgetItem(text)
            item.setData(Qt.ItemDataRole.UserRole, i)
            item.setForeground(QColor(color))

            if strategy and vis:
                item.setForeground(QColor("#60a5fa"))

            self.active_list.addItem(item)

        # Restore selection
        if current_idx is not None:
            for row in range(self.active_list.count()):
                item = self.active_list.item(row)
                if item and item.data(Qt.ItemDataRole.UserRole) == current_idx:
                    self.active_list.setCurrentItem(item)
                    break

    def _on_active_selected(self, current, previous):
        has_sel = current is not None
        self.btn_toggle.setEnabled(has_sel)

        if has_sel:
            idx = current.data(Qt.ItemDataRole.UserRole)
            ind = self.state.active_indicators[idx]
            strategy_src = ind.get("strategy_source")
            self.btn_remove.setEnabled(not bool(strategy_src))

            params = ind.get("params", {})
            key = ind.get("indicator_key") or "(pre-computed)"

            # Basic detail
            detail_lines = [
                f"ID: {ind['id']}",
                f"Params: {params}",
                f"Key: {key[:80]}{'…' if len(str(key)) > 80 else ''}",
            ]
            if strategy_src:
                detail_lines.append(f"Linked to: {strategy_src}")
            self.lbl_detail.setText("\n".join(detail_lines))

            # Status detail
            status_info = self._indicator_statuses.get(idx, {})
            status_key = status_info.get("status", "")
            status_detail = status_info.get("detail", "")
            rows = status_info.get("rows", 0)

            if status_key == "ok":
                self.lbl_status_detail.setText(f"✅ Loaded — {rows:,} data points")
                self.lbl_status_detail.setStyleSheet("color: #2AAE67; font-size: 12px; padding: 4px;")
            elif status_key == "backfilling":
                self.lbl_status_detail.setText(f"🔄 {status_detail}")
                self.lbl_status_detail.setStyleSheet("color: #FF9800; font-size: 12px; padding: 4px;")
            elif status_key == "timeout":
                self.lbl_status_detail.setText(f"⏰ Query timed out — will auto-retry on next refresh")
                self.lbl_status_detail.setStyleSheet("color: #FF5722; font-size: 12px; padding: 4px;")
            elif status_key == "error":
                self.lbl_status_detail.setText(f"❌ Error: {status_detail}")
                self.lbl_status_detail.setStyleSheet("color: #D64B4B; font-size: 12px; padding: 4px;")
            elif status_key == "loading":
                self.lbl_status_detail.setText(f"⏳ Fetching data…")
                self.lbl_status_detail.setStyleSheet("color: #FFEB3B; font-size: 12px; padding: 4px;")
            elif status_key == "empty":
                self.lbl_status_detail.setText(f"◻️ No data in the selected time range")
                self.lbl_status_detail.setStyleSheet("color: #9ca3af; font-size: 12px; padding: 4px;")
            else:
                self.lbl_status_detail.setText("")
        else:
            self.btn_remove.setEnabled(False)
            self.lbl_detail.setText("")
            self.lbl_status_detail.setText("")

    def _toggle_selected(self):
        item = self.active_list.currentItem()
        if not item:
            return
        idx = item.data(Qt.ItemDataRole.UserRole)
        self.state.toggle_indicator_visibility(idx)
        self._refresh_active_list()

    def _remove_selected(self):
        item = self.active_list.currentItem()
        if not item:
            return
        idx = item.data(Qt.ItemDataRole.UserRole)
        ind = self.state.active_indicators[idx]
        if ind.get("strategy_source"):
            QMessageBox.warning(
                self, "Cannot Remove",
                "This indicator is linked to a strategy. Stop the strategy first.",
            )
            return
        # Clean up status
        self._indicator_statuses.pop(idx, None)
        self.state.remove_indicator(idx)
        # Re-index statuses after removal
        new_statuses = {}
        for k, v in self._indicator_statuses.items():
            if k < idx:
                new_statuses[k] = v
            elif k > idx:
                new_statuses[k - 1] = v
        self._indicator_statuses = new_statuses
        self._refresh_active_list()