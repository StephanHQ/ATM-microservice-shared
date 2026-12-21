"""
Account data viewer — margin, balances, positions, orders with auto-refresh.
Renamed from accounts.py to accounts_panel.py to match imports in __init__.py and app.py.

Batch 7: Live Stats tab reads portfolio:stats:{iid} from Redis when available,
showing round-trip statistics computed by PortfolioStatsActor in nautilus_service.
"""
import sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).parent.parent.parent))

import pandas as pd
from PyQt6.QtWidgets import (
    QWidget, QVBoxLayout, QHBoxLayout, QLabel, QPushButton,
    QTabWidget, QTableWidget, QTableWidgetItem, QHeaderView,
    QGroupBox, QGridLayout, QFrame,
)
from PyQt6.QtCore import Qt, QTimer
from PyQt6.QtGui import QColor, QFont


try:
    from common import redis_streams as _rs
    _HAS_RS = _rs.available()
except Exception:
    _rs = None       # type: ignore[assignment]
    _HAS_RS = False

UP   = "#2AAE67"
DOWN = "#D64B4B"
MUTED = "#9ca3af"


class _StatCard(QWidget):
    def __init__(self, label: str, value: str = "—", parent=None):
        super().__init__(parent)
        lay = QVBoxLayout(self); lay.setContentsMargins(6, 4, 6, 4); lay.setSpacing(0)
        self.lbl_val  = QLabel(value)
        self.lbl_val.setFont(QFont("Segoe UI", 13, QFont.Weight.Bold))
        self.lbl_val.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.lbl_name = QLabel(label)
        self.lbl_name.setStyleSheet(f"color:{MUTED};font-size:10px;")
        self.lbl_name.setAlignment(Qt.AlignmentFlag.AlignCenter)
        lay.addWidget(self.lbl_val); lay.addWidget(self.lbl_name)
        self.setStyleSheet("background:#1e293b;border-radius:5px;")
        self.setMinimumWidth(90)

    def set(self, val: str, color: str = "#D9D9D9"):
        self.lbl_val.setText(val)
        self.lbl_val.setStyleSheet(f"color:{color};")


class AccountsPanel(QWidget):
    def __init__(self, state):
        super().__init__()
        self.state = state
        self._build()
        self._refresh()

        self._timer = QTimer(self)
        self._timer.timeout.connect(self._refresh)
        self._timer.start(30000)

    def _build(self):
        layout = QVBoxLayout(self)

        # ── Margin overview ──────────────────────────────
        self.grp_margin = QGroupBox("💰 Margin Overview")
        mg = QGridLayout()
        mg.setSpacing(12)

        self.lbl_equity = self._metric_label("—")
        self.lbl_mm = self._metric_label("—")
        self.lbl_im = self._metric_label("—")
        self.lbl_mmr = self._metric_label("—")

        mg.addWidget(QLabel("Total Equity:"), 0, 0)
        mg.addWidget(self.lbl_equity, 0, 1)
        mg.addWidget(QLabel("Maint. Margin:"), 0, 2)
        mg.addWidget(self.lbl_mm, 0, 3)
        mg.addWidget(QLabel("IM Rate:"), 1, 0)
        mg.addWidget(self.lbl_im, 1, 1)
        mg.addWidget(QLabel("MM Rate:"), 1, 2)
        mg.addWidget(self.lbl_mmr, 1, 3)

        self.grp_margin.setLayout(mg)
        layout.addWidget(self.grp_margin)

        # Refresh button
        btn = QPushButton("🔄 Refresh")
        btn.clicked.connect(self._refresh)
        layout.addWidget(btn)

        # ── Tabs ─────────────────────────────────────────
        self.tabs = QTabWidget()

        self.bal_table = self._make_table()
        self.pos_table = self._make_table()
        self.ord_table = self._make_table()

        self.tabs.addTab(self.bal_table, "Balances")
        self.tabs.addTab(self.pos_table, "Positions")
        self.tabs.addTab(self.ord_table, "Open Orders")
        self.tabs.addTab(self._build_live_stats_tab(), "Live Stats")
        layout.addWidget(self.tabs)

    # ── Live Stats tab ────────────────────────────────────────────────────────

    def _build_live_stats_tab(self):
        w   = QWidget()
        lay = QVBoxLayout(w); lay.setContentsMargins(4, 4, 4, 4); lay.setSpacing(6)

        if not _HAS_RS:
            lbl = QLabel("Redis not available — install redis>=5.0.0 to enable Live Stats")
            lbl.setStyleSheet(f"color:{MUTED};padding:16px;")
            lay.addWidget(lbl)
            return w

        # ── Position banner ───────────────────────────────
        self._pos_banner = QLabel("No open position")
        self._pos_banner.setFont(QFont("Segoe UI", 12, QFont.Weight.Bold))
        self._pos_banner.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self._pos_banner.setStyleSheet(
            "padding:6px;border-radius:4px;background:#1e293b;"
        )
        lay.addWidget(self._pos_banner)

        # ── KPI cards ─────────────────────────────────────
        kpi_row = QHBoxLayout(); kpi_row.setSpacing(6)
        self._c_trades = _StatCard("Trades")
        self._c_wr     = _StatCard("Win Rate")
        self._c_pf     = _StatCard("Profit Factor")
        self._c_pnl    = _StatCard("Total PnL (BTC)")
        self._c_dd     = _StatCard("Max DD (BTC)")
        self._c_avgw   = _StatCard("Avg Win (BTC)")
        self._c_avgl   = _StatCard("Avg Loss (BTC)")
        for c in (self._c_trades, self._c_wr, self._c_pf, self._c_pnl,
                  self._c_dd, self._c_avgw, self._c_avgl):
            kpi_row.addWidget(c)
        lay.addLayout(kpi_row)

        # ── History table ─────────────────────────────────
        lay.addWidget(QLabel("Recent snapshots (newest first):"))
        self._live_stats_table = self._make_table()
        lay.addWidget(self._live_stats_table, stretch=1)

        self._live_stats_note = QLabel("")
        self._live_stats_note.setStyleSheet(f"color:{MUTED};font-size:10px;padding:2px;")
        lay.addWidget(self._live_stats_note)

        return w

    def _refresh_live_stats(self):
        if not _HAS_RS:
            return
        try:
            sym = self.state.symbol
            df  = _rs.portfolio_stats_df(sym, count=50)
            if df.empty:
                self._live_stats_note.setText("No portfolio:stats data in Redis — enable [[actors.portfolio_stats]] in node.toml")
                self._pos_banner.setText("No data")
                return

            # Latest snapshot for KPI cards
            row = df.iloc[0]
            n     = int(row.get("n_trades", 0))
            wr    = float(row.get("win_rate", 0.0)) * 100
            pf    = float(row.get("profit_factor", 0.0))
            pnl   = float(row.get("total_pnl", 0.0))
            dd    = float(row.get("max_dd", 0.0))
            avgw  = float(row.get("avg_win", 0.0))
            avgl  = float(row.get("avg_loss", 0.0))
            net   = float(row.get("net_qty", 0.0))
            entry = float(row.get("avg_entry", 0.0))
            side  = str(row.get("pos_side", "flat"))

            self._c_trades.set(str(n))
            self._c_wr.set(f"{wr:.1f}%", UP if wr >= 50 else DOWN)
            self._c_pf.set(f"{pf:.2f}", UP if pf >= 1.0 else DOWN)
            self._c_pnl.set(f"{pnl:.6f}", UP if pnl >= 0 else DOWN)
            self._c_dd.set(f"{dd:.6f}", DOWN if dd > 0 else MUTED)
            self._c_avgw.set(f"{avgw:.6f}", UP)
            self._c_avgl.set(f"{avgl:.6f}", DOWN)

            # Position banner
            if side == "long" and abs(net) > 1e-10:
                self._pos_banner.setText(f"LONG  {net:.1f} contracts @ {entry:,.1f}")
                self._pos_banner.setStyleSheet("padding:6px;border-radius:4px;background:#0d2b1a;color:#2AAE67;")
            elif side == "short" and abs(net) > 1e-10:
                self._pos_banner.setText(f"SHORT  {abs(net):.1f} contracts @ {entry:,.1f}")
                self._pos_banner.setStyleSheet("padding:6px;border-radius:4px;background:#2b0d0d;color:#D64B4B;")
            else:
                self._pos_banner.setText("Flat — no open position")
                self._pos_banner.setStyleSheet("padding:6px;border-radius:4px;background:#1e293b;color:#9ca3af;")

            # History table — show readable subset
            disp = df[["ts", "n_trades", "win_rate", "total_pnl", "profit_factor",
                        "max_dd", "net_qty", "avg_entry", "pos_side"]].copy()
            disp["win_rate"] = (disp["win_rate"] * 100).round(1).astype(str) + "%"
            disp["ts"]       = disp["ts"].dt.strftime("%m-%d %H:%M:%S")
            self._fill_table(self._live_stats_table, disp)
            self._live_stats_note.setText(
                f"Last updated: {row['ts'].strftime('%H:%M:%S') if hasattr(row.get('ts',''), 'strftime') else '—'}"
            )

        except Exception as e:
            print(f"[AccountsPanel] live stats error: {e}")

    def _metric_label(self, text: str) -> QLabel:
        lbl = QLabel(text)
        lbl.setFont(QFont("Segoe UI", 13, QFont.Weight.Bold))
        lbl.setStyleSheet("color: #D9D9D9;")
        return lbl

    def _make_table(self) -> QTableWidget:
        t = QTableWidget()
        t.setAlternatingRowColors(True)
        t.horizontalHeader().setSectionResizeMode(QHeaderView.ResizeMode.Stretch)
        t.setEditTriggers(QTableWidget.EditTrigger.NoEditTriggers)
        return t

    def _refresh(self):
        self._refresh_live_stats()

    @staticmethod
    def _fill_table(table: QTableWidget, df: pd.DataFrame):
        if df.empty:
            table.setRowCount(0)
            table.setColumnCount(0)
            return

        cols = list(df.columns)
        table.setColumnCount(len(cols))
        table.setHorizontalHeaderLabels(cols)
        table.setRowCount(len(df))

        for r, (_, row) in enumerate(df.iterrows()):
            for c, col in enumerate(cols):
                val = row[col]
                if isinstance(val, float):
                    txt = f"{val:,.4f}"
                else:
                    txt = str(val)

                item = QTableWidgetItem(txt)
                if col in ("unrealized_pnl",) and isinstance(val, (int, float)):
                    item.setForeground(
                        QColor("#2AAE67" if val >= 0 else "#D64B4B")
                    )
                if col == "side":
                    s = str(val).lower()
                    if "buy" in s or "long" in s:
                        item.setForeground(QColor("#2AAE67"))
                    elif "sell" in s or "short" in s:
                        item.setForeground(QColor("#D64B4B"))

                table.setItem(r, c, item)