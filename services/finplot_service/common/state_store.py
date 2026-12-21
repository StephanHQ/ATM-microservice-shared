# services/panel_ui_service/common/state_store.py
"""
Simplified shared state store for Panel.
Panel's param system is the primary state mechanism, but this provides
optional persistence and cross-session state if needed.
"""
from __future__ import annotations
import json
import os
import threading
import time
from typing import Any, Dict

_PERSIST = os.getenv("UI_STATE_FILE", "/tmp/ui_shared_state.json")

class SharedStore:
    """Simple thread-safe state store for Panel."""
    
    def __init__(self):
        self._lock = threading.RLock()
        self._state: Dict[str, Any] = {
            "symbol": "BTCUSD",
            "interval": "1m",
            "time_window_hours": 24,
            "overlays": [],
            "flags": {
                "show_signals": True,
                "show_tp_sl": True,
                "show_trades": True,
                "show_vp": False
            },
        }
        self._last_mtime = 0
        
        # Ensure the persistence directory exists
        persist_dir = os.path.dirname(_PERSIST)
        if persist_dir and not os.path.exists(persist_dir):
            try:
                os.makedirs(persist_dir, exist_ok=True)
            except Exception:
                pass

        self._load_disk()

    def get(self, key: str, default: Any = None) -> Any:
        """Get a value from the store."""
        with self._lock:
            return self._state.get(key, default)

    def set(self, key: str, value: Any):
        """Set a single value in the store."""
        with self._lock:
            self._state[key] = value
            self._save_disk()

    def update(self, patch: Dict[str, Any]):
        """Update multiple values at once."""
        with self._lock:
            for k, v in patch.items():
                if isinstance(v, dict) and isinstance(self._state.get(k), dict):
                    self._state[k].update(v)
                else:
                    self._state[k] = v
            self._save_disk()

    def set_flags(self, **kwargs):
        """Update flag values."""
        with self._lock:
            self._state.setdefault("flags", {}).update(
                {k: bool(v) for k, v in kwargs.items()}
            )
            self._save_disk()

    def reload_if_changed(self) -> bool:
        """
        Check if the file on disk has changed by another process.
        Returns True if a reload occurred.
        """
        try:
            if not os.path.exists(_PERSIST):
                return False
            
            mtime = os.path.getmtime(_PERSIST)
            if mtime > self._last_mtime:
                self._load_disk()
                return True
        except Exception:
            pass
        return False

    def _load_disk(self):
        """Load state from disk if it exists."""
        try:
            if os.path.exists(_PERSIST):
                self._last_mtime = os.path.getmtime(_PERSIST)
                with open(_PERSIST, "r", encoding="utf-8") as f:
                    data = json.load(f)
                if isinstance(data, dict):
                    with self._lock:
                        self._state.update(data)
        except Exception:
            pass

    def _save_disk(self):
        """Save state to disk."""
        try:
            tmp = f"{_PERSIST}.tmp"
            with open(tmp, "w", encoding="utf-8") as f:
                json.dump(self._state, f)
            os.replace(tmp, _PERSIST)
            # Update our mtime so we don't reload our own write
            self._last_mtime = os.path.getmtime(_PERSIST)
        except Exception:
            pass

# Global instance
_store_instance: SharedStore | None = None

def get_store() -> SharedStore:
    """Get the global shared store instance."""
    global _store_instance
    if _store_instance is None:
        _store_instance = SharedStore()
    return _store_instance