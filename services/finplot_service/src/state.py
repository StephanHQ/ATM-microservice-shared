"""
Enhanced application state for finplot service.
Mirrors panel_ui_service/state/app_state.py but uses Qt signals.
"""
import os, json, threading
from dataclasses import dataclass, field
from datetime import datetime, timedelta
from typing import Any, Dict, List, Optional, Tuple
from PyQt6.QtCore import QObject, pyqtSignal

# Persist to the shared volume so settings survive container restarts.
_PERSIST = os.getenv("UI_STATE_FILE", "/shared/debug/finplot_state.json")

class AppState(QObject):
    """Observable application state with persistence."""

    # Qt Signals for reactive updates
    symbol_changed = pyqtSignal(str)
    interval_changed = pyqtSignal(str)
    candle_source_changed = pyqtSignal(str)
    lookback_changed = pyqtSignal(str)
    date_range_changed = pyqtSignal()
    display_changed = pyqtSignal()
    strategy_changed = pyqtSignal(str)
    indicators_changed = pyqtSignal()
    refresh_toggled = pyqtSignal(bool)

    SYMBOLS = ["BTCUSD", "ETHUSD", "SOLUSD", "XRPUSD"]
    SOURCES = ["nautilus", "trendreversal"]
    LOOKBACKS = ["1h","4h","12h","24h","2d","3d","7d","14d","30d","3M","6M","1Y","YTD"]
    DEFAULT_INTERVALS = ["1m","5m","15m","30m","1h","2h","4h","8h","1d","3d","1W","1M"]

    def __init__(self):
        super().__init__()
        self._symbol = "BTCUSD"
        self._interval = "1m"
        self._candle_source = "nautilus"
        self._lookback = "24h"
        self._date_from: Optional[datetime] = None
        self._date_to: Optional[datetime] = None
        self._available_intervals: List[str] = list(self.DEFAULT_INTERVALS)

        # Display (Volume defaulted to False)
        self.show_signals = True
        self.show_trades = True
        self.show_tp_sl = True
        self.show_volume = False
        # User-resizable pane heights (in pixels, top to bottom: price,
        # volume?, then one entry per indicator pane). None on first run
        # → layout uses sensible defaults. Drag-resizing the row
        # boundaries updates this list so heights survive restart.
        self.pane_heights: Optional[List[float]] = None
        # Window geometry: {"x": int, "y": int, "w": int, "h": int, "maximized": bool}
        self.window_geometry: Optional[Dict[str, Any]] = None

        # Strategy
        self._active_strategy: Optional[str] = None
        # Last-applied view profile (see strategy_profiles.toml). Bundles
        # candle_source + interval + active_strategy into one selectable unit.
        self._active_profile: Optional[str] = None
        self.initial_equity = 10000.0

        # Live
        self.auto_refresh = True
        self.refresh_rate_ms = 2000
        self.charts_active = True

        # Indicators (list of dicts matching panel format)
        self._active_indicators: List[Dict[str, Any]] = []

        # Strategies (persisted)
        self._active_strategies: List[Dict[str, Any]] = []
        self._strategy_param_cache: Dict[str, Dict[str, Any]] = {}

        self._load()
        print(f"[AppState] loaded from {_PERSIST}: "
              f"symbol={self._symbol}, interval={self._interval}, "
              f"lookback={self._lookback}, source={self._candle_source}, "
              f"{len(self._active_indicators)} indicators")

    # ── Properties with change notification ──────────────────────────

    @property
    def symbol(self): return self._symbol
    @symbol.setter
    def symbol(self, v):
        if v != self._symbol:
            self._symbol = v; self._save(); self.symbol_changed.emit(v)

    @property
    def interval(self): return self._interval
    @interval.setter
    def interval(self, v):
        if v != self._interval:
            self._interval = v; self._save(); self.interval_changed.emit(v)

    @property
    def candle_source(self): return self._candle_source
    @candle_source.setter
    def candle_source(self, v):
        if v != self._candle_source:
            self._candle_source = v; self._save(); self.candle_source_changed.emit(v)

    @property
    def lookback(self): return self._lookback
    @lookback.setter
    def lookback(self, v):
        if v != self._lookback:
            self._lookback = v; self._save(); self.lookback_changed.emit(v)

    @property
    def active_strategy(self): return self._active_strategy
    @active_strategy.setter
    def active_strategy(self, v):
        self._active_strategy = v; self._save(); self.strategy_changed.emit(v or "")

    @property
    def active_profile(self): return self._active_profile

    def apply_profile(self, name: str, prof: Dict[str, Any]) -> None:
        """Atomically switch the three view controls (candle source, interval,
        signal stream) from a strategy profile and persist once.

        Emits candle_source_changed / interval_changed / strategy_changed so the
        chart + worker threads pick up the new selection. The sidebar comboboxes
        are combo→state only, so the caller must sync `cb_source` afterwards;
        `cb_interval` re-syncs itself off candle_source_changed → _update_intervals.
        """
        self._active_profile = name
        self._candle_source = prof.get("candle_source", self._candle_source)
        self._interval = prof.get("interval", self._interval)
        label = prof.get("signal_label", "")
        if label:
            # Chart filters on the part after the first ':' (see layout.py).
            self._active_strategy = f"{self._interval}:{label}"
        # Keep the loaded interval selectable so the sidebar combo doesn't reset it.
        if self._interval and self._interval not in self._available_intervals:
            self._available_intervals = list(self._available_intervals) + [self._interval]
        self._save()
        self.candle_source_changed.emit(self._candle_source)
        self.interval_changed.emit(self._interval)
        self.strategy_changed.emit(self._active_strategy or "")

    @property
    def available_intervals(self): return self._available_intervals
    @available_intervals.setter
    def available_intervals(self, v):
        self._available_intervals = v

    @property
    def active_indicators(self): return self._active_indicators

    @property
    def active_strategies(self): return self._active_strategies

    # ── Date range ───────────────────────────────────────────────────

    def set_date_range(self, d_from: Optional[datetime], d_to: Optional[datetime]):
        self._date_from = d_from
        self._date_to = d_to
        self._save()
        self.date_range_changed.emit()

    @property
    def effective_date_range(self) -> Tuple[datetime, datetime]:
        now = datetime.utcnow()
        if self._date_from and self._date_to:
            return self._date_from, self._date_to
        val = self._lookback
        if val == "YTD":
            return datetime(now.year, 1, 1), now
        unit = val[-1].upper()
        try: num = int(val[:-1])
        except ValueError: num = 1
        deltas = {"H": timedelta(hours=num), "D": timedelta(days=num),
                  "M": timedelta(days=num*30), "Y": timedelta(days=num*365)}
        return now - deltas.get(unit, timedelta(hours=24)), now

    @property
    def is_time_based(self) -> bool:
        return self._candle_source == "nautilus"

    # ── Indicator management ─────────────────────────────────────────

    def add_indicator(self, ind_id: str, params: Dict, pane="overlay",
                      source="candles.close", strategy_source=None,
                      indicator_key=None, display_name=None):
        if indicator_key:
            for ex in self._active_indicators:
                if ex.get("indicator_key") == indicator_key:
                    return
        self._active_indicators.append({
            "id": ind_id, "params": params, "pane": pane, "source": source,
            "visible": True, "strategy_source": strategy_source,
            "indicator_key": indicator_key,
            "display_name": display_name or ind_id.upper(),
        })
        self._save(); self.indicators_changed.emit()

    def add_indicators_batch(self, indicators: List[Dict[str, Any]]):
        """
        Add multiple indicators at once.  Emits indicators_changed only
        ONCE after all are inserted — avoids repeated rebuilds.
        """
        added = 0
        for ind in indicators:
            key = ind.get("indicator_key")
            if key and any(ex.get("indicator_key") == key for ex in self._active_indicators):
                continue
            self._active_indicators.append(ind)
            added += 1
        if added:
            self._save()
            self.indicators_changed.emit()
            print(f"[AppState] batch-added {added} indicators (1 signal)")

    def remove_indicator(self, idx: int):
        if 0 <= idx < len(self._active_indicators):
            del self._active_indicators[idx]
            self._save(); self.indicators_changed.emit()

    def clear_indicators(self):
        """Drop all manually-added indicators (used on profile switch so a new
        profile starts with a clean Indicators tab / chart)."""
        if self._active_indicators:
            self._active_indicators = []
            self._save(); self.indicators_changed.emit()

    def remove_indicators_for_strategy(self, name: str) -> int:
        before = len(self._active_indicators)
        self._active_indicators = [i for i in self._active_indicators if i.get("strategy_source") != name]
        removed = before - len(self._active_indicators)
        if removed: self._save(); self.indicators_changed.emit()
        return removed

    def toggle_indicator_visibility(self, idx: int):
        if 0 <= idx < len(self._active_indicators):
            self._active_indicators[idx]["visible"] = not self._active_indicators[idx].get("visible", True)
            self._save(); self.indicators_changed.emit()

    def find_indicator_by_key(self, key: str) -> Optional[int]:
        for i, ind in enumerate(self._active_indicators):
            if ind.get("indicator_key") == key: return i
        return None

    # ── Strategy state ───────────────────────────────────────────────

    def add_strategy_state(self, info: Dict[str, Any]):
        self._active_strategies = [s for s in self._active_strategies if s.get("name") != info.get("name")]
        self._active_strategies.append(info)
        self._save()

    def remove_strategy_state(self, name: str) -> Optional[Dict]:
        removed = None
        new = []
        for s in self._active_strategies:
            if s.get("name") == name: removed = s
            else: new.append(s)
        self._active_strategies = new
        self._save()
        return removed

    def save_strategy_params(self, strat_id: str, params: Dict):
        self._strategy_param_cache[strat_id] = {k:v for k,v in params.items() if not k.startswith("_")}
        self._save()

    def get_strategy_params(self, strat_id: str) -> Dict:
        return self._strategy_param_cache.get(strat_id, {})

    # ── Persistence ──────────────────────────────────────────────────

    def save(self):
        """Public alias for _save() — used by external callers (e.g. closeEvent)."""
        self._save()

    def _save(self):
        try:
            d = os.path.dirname(_PERSIST)
            if d and not os.path.isdir(d):
                os.makedirs(d, exist_ok=True)

            data = {
                "symbol": self._symbol, "interval": self._interval,
                "candle_source": self._candle_source, "lookback": self._lookback,
                "date_from": self._date_from.isoformat() if self._date_from else None,
                "date_to":   self._date_to.isoformat()   if self._date_to   else None,
                "show_signals": self.show_signals, "show_trades": self.show_trades,
                "show_tp_sl": self.show_tp_sl, "show_volume": self.show_volume,
                "pane_heights": self.pane_heights,
                "window_geometry": self.window_geometry,
                "auto_refresh": self.auto_refresh, "initial_equity": self.initial_equity,
                "active_strategy": self._active_strategy,
                "active_profile": self._active_profile,
                "indicators": self._clean_indicators_for_save(),
                "strategies": self._active_strategies,
                "strategy_param_cache": self._strategy_param_cache,
            }
            tmp = _PERSIST + ".tmp"
            with open(tmp, "w") as f: json.dump(data, f, indent=2)
            os.replace(tmp, _PERSIST)
        except Exception as e:
            print(f"[AppState] save error: {e}")

    def _clean_indicators_for_save(self) -> List[Dict[str, Any]]:
        clean = []
        for ind in self._active_indicators:
            c = {k: v for k, v in ind.items() if not k.startswith("_")}
            clean.append(c)
        return clean

    def _load(self):
        try:
            if not os.path.exists(_PERSIST):
                print(f"[AppState] no state file at {_PERSIST}, using defaults")
                return
            with open(_PERSIST) as f: d = json.load(f)
            if not isinstance(d, dict): return
            for k in ("symbol","interval","candle_source","lookback"):
                if k in d: setattr(self, f"_{k}", d[k])
            # Make sure the loaded interval is in available_intervals so the
            # sidebar's initial combo build doesn't reset it to "1m". The
            # _update_intervals call right after will refresh this list from
            # Redis discovery anyway.
            if self._interval and self._interval not in self._available_intervals:
                self._available_intervals = list(self._available_intervals) + [self._interval]
            for dk in ("date_from", "date_to"):
                v = d.get(dk)
                if v:
                    try:
                        setattr(self, f"_{dk}", datetime.fromisoformat(v))
                    except (TypeError, ValueError):
                        pass
            for k in ("show_signals","show_trades","show_tp_sl","show_volume","auto_refresh"):
                if k in d: setattr(self, k, bool(d[k]))
            ph = d.get("pane_heights")
            if isinstance(ph, list) and all(isinstance(x, (int, float)) for x in ph):
                self.pane_heights = [float(x) for x in ph]
            wg = d.get("window_geometry")
            if isinstance(wg, dict) and all(k in wg for k in ("x", "y", "w", "h")):
                self.window_geometry = wg
            if "initial_equity" in d: self.initial_equity = float(d["initial_equity"])
            if "active_strategy" in d: self._active_strategy = d["active_strategy"]
            if "active_profile" in d: self._active_profile = d["active_profile"]
            if "indicators" in d and isinstance(d["indicators"], list):
                self._active_indicators = d["indicators"]
            if "strategies" in d and isinstance(d["strategies"], list):
                self._active_strategies = d["strategies"]
            if "strategy_param_cache" in d and isinstance(d["strategy_param_cache"], dict):
                self._strategy_param_cache = d["strategy_param_cache"]
        except Exception as e:
            print(f"[AppState] load error: {e}")