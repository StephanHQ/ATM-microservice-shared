"""
Strategy Context Viewer — reads the strategy's CSV debug log
from /shared/debug/{strategy_id}.csv and displays it with auto-refresh.
"""
import sys, os, csv
from pathlib import Path
sys.path.insert(0, str(Path(__file__).parent.parent.parent))

import pandas as pd
from PyQt6.QtWidgets import (
    QWidget, QVBoxLayout, QHBoxLayout, QLabel, QPushButton,
    QTableWidget, QTableWidgetItem, QHeaderView, QFileDialog,
    QComboBox,
)
from PyQt6.QtCore import Qt, QTimer, QFileSystemWatcher
from PyQt6.QtGui import QColor

DEBUG_DIR = os.getenv("STRATEGY_DEBUG_DIR", "/shared/debug")


class StrategyContextPanel(QWidget):
    """Displays the per-bar CSV trace log written by analytics_service strategies."""

    def __init__(self, state):
        super().__init__()
        self.state = state
        self._df = pd.DataFrame()
        self._watcher = QFileSystemWatcher(self)
        self._watched_path: str = ""

        self._build()

        # Watch for strategy changes
        state.strategy_changed.connect(self._on_strategy_changed)

        # Auto-refresh timer (for when file watcher misses events in Docker volumes)
        self._timer = QTimer(self)
        self._timer.timeout.connect(self._load_log)
        self._timer.start(5000)

        # Initial load
        self._on_strategy_changed(state.active_strategy or "")

    def _build(self):
        layout = QVBoxLayout(self)

        # Header
        header = QHBoxLayout()
        self.lbl_title = QLabel("📜 Strategy Log: (none)")
        self.lbl_title.setStyleSheet("font-size: 14px; font-weight: bold;")
        header.addWidget(self.lbl_title)
        header.addStretch()

        self.btn_refresh = QPushButton("🔄 Refresh")
        self.btn_refresh.setFixedHeight(28)
        self.btn_refresh.clicked.connect(self._load_log)
        header.addWidget(self.btn_refresh)

        self.btn_export = QPushButton("⬇ Export CSV")
        self.btn_export.setFixedHeight(28)
        self.btn_export.clicked.connect(self._export)
        header.addWidget(self.btn_export)

        layout.addLayout(header)

        # Status
        self.lbl_status = QLabel("")
        self.lbl_status.setStyleSheet("color: #9ca3af; font-size: 11px;")
        layout.addWidget(self.lbl_status)

        # Table
        self.table = QTableWidget()
        self.table.setAlternatingRowColors(True)
        self.table.horizontalHeader().setSectionResizeMode(QHeaderView.ResizeMode.ResizeToContents)
        self.table.horizontalHeader().setStretchLastSection(True)
        self.table.setWordWrap(False)
        self.table.setSortingEnabled(True)
        layout.addWidget(self.table)

    def _on_strategy_changed(self, name: str):
        # Stop watching old file
        if self._watched_path:
            self._watcher.removePath(self._watched_path)
            self._watched_path = ""

        if not name:
            self.lbl_title.setText("📜 Strategy Log: (none)")
            self._df = pd.DataFrame()
            self._update_table()
            return

        self.lbl_title.setText(f"📜 Strategy Log: {name}")

        # Watch new file
        path = os.path.join(DEBUG_DIR, f"{name}.csv")
        if os.path.exists(path):
            self._watched_path = path
            self._watcher.addPath(path)
            self._watcher.fileChanged.connect(self._load_log)

        self._load_log()

    def _load_log(self):
        name = self.state.active_strategy
        if not name:
            return

        path = os.path.join(DEBUG_DIR, f"{name}.csv")
        if not os.path.exists(path):
            self.lbl_status.setText(f"⏳ Waiting for log file: {path}")
            self._df = pd.DataFrame()
            self._update_table()
            return

        try:
            df = pd.read_csv(path)

            # Deduplicate: keep last row per timestamp (latest strategy state)
            if "ts_utc" in df.columns:
                df["ts_utc"] = pd.to_datetime(df["ts_utc"], errors="coerce")
                df = df.drop_duplicates(subset=["ts_utc"], keep="last")
                df = df.sort_values("ts_utc", ascending=False)

            # Limit rows for performance
            df = df.head(500)
            self._df = df
            self.lbl_status.setText(f"✅ {len(df)} rows loaded from {path}")
            self._update_table()

        except Exception as e:
            self.lbl_status.setText(f"❌ Error reading log: {e}")
            self._df = pd.DataFrame()
            self._update_table()

    def _update_table(self):
        df = self._df
        if df.empty:
            self.table.setRowCount(0)
            self.table.setColumnCount(0)
            return

        cols = list(df.columns)
        self.table.setColumnCount(len(cols))
        self.table.setHorizontalHeaderLabels(cols)
        self.table.setRowCount(len(df))

        # Identify columns that look like signal/decision columns for coloring
        signal_cols = {"side", "signal", "decision", "action"}

        for r, (_, row) in enumerate(df.iterrows()):
            for c, col in enumerate(cols):
                val = row[col]

                # Format display
                if isinstance(val, float):
                    if pd.isna(val):
                        txt = ""
                    elif abs(val) > 1000:
                        txt = f"{val:,.2f}"
                    else:
                        txt = f"{val:.4f}"
                elif isinstance(val, pd.Timestamp):
                    txt = val.strftime("%Y-%m-%d %H:%M:%S")
                else:
                    txt = str(val) if not pd.isna(val) else ""

                item = QTableWidgetItem(txt)
                item.setFlags(item.flags() & ~Qt.ItemFlag.ItemIsEditable)

                # Color coding
                if col.lower() in signal_cols:
                    s = txt.lower()
                    if "long" in s or "buy" in s:
                        item.setForeground(QColor(UP_COLOR))
                    elif "short" in s or "sell" in s:
                        item.setForeground(QColor(DOWN_COLOR))
                elif col in ("realized_pnl", "pnl", "net_pnl"):
                    try:
                        v = float(val)
                        item.setForeground(QColor(UP_COLOR if v >= 0 else DOWN_COLOR))
                    except (ValueError, TypeError):
                        pass

                self.table.setItem(r, c, item)

        # Freeze first column (ts_utc) if present
        if "ts_utc" in cols:
            self.table.horizontalHeader().setSectionResizeMode(
                0, QHeaderView.ResizeMode.Fixed
            )
            self.table.setColumnWidth(0, 170)

    def _export(self):
        if self._df.empty:
            return
        name = self.state.active_strategy or "strategy"
        path, _ = QFileDialog.getSaveFileName(
            self, "Export Strategy Log", f"{name}_log.csv", "CSV Files (*.csv)"
        )
        if path:
            self._df.to_csv(path, index=False)


UP_COLOR = "#2AAE67"
DOWN_COLOR = "#D64B4B"