# services/panel_ui_service/common/config.py
from __future__ import annotations

import os
from typing import Any, Dict, List, Optional

import tomllib

_DEFAULT_INTERVALS: List[str] = [
    "1m","5m","15m","30m","1h","2h","4h","8h",
    "1d","3d","7d","1W","1M","3M","1Y",
]

# Added default for Market Profile buckets if missing in config
_DEFAULT_MP_INTERVALS: List[str] = ["4h", "1d"]

_DEFAULT_RENKO: List[float] = [10.0, 20.0, 50.0, 100.0, 200.0, 500.0]
_DEFAULT_TR_PARAMS: List[Dict[str, float]] = [
    {"tick_trend": 44.0, "tick_reversal": 26.0},
    {"tick_trend": 52.0, "tick_reversal": 32.0},
    {"tick_trend": 78.0, "tick_reversal": 48.0},
]

def _default_path() -> str:
    return "/app/external_config/config.bootstrap.toml"

def load_convert_trades_config(path: Optional[str] = None) -> Dict[str, Any]:
    p = os.getenv("CT_CONFIG_FILE", path or _default_path())
    try:
        with open(p, "rb") as f:
            return tomllib.load(f)
    except Exception:
        return {}

def _list_or_default(cfg: Dict[str, Any], key: str, default: List) -> List:
    xs = cfg.get(key)
    return list(xs) if isinstance(xs, list) and xs else default

def get_intervals(cfg: Dict[str, Any]) -> List[str]:
    return _list_or_default(cfg, "intervals", _DEFAULT_INTERVALS)

def get_mp_intervals(cfg: Dict[str, Any]) -> List[str]:
    """Get Market Profile bucket intervals."""
    return _list_or_default(cfg, "mp_bucket_intervals", _DEFAULT_MP_INTERVALS)

def get_renko_brick_sizes(cfg: Dict[str, Any]) -> List[float]:
    xs = cfg.get("renko_brick_sizes")
    return [float(x) for x in xs] if isinstance(xs, list) and xs else _DEFAULT_RENKO

def get_trend_reversal_params(cfg: Dict[str, Any]) -> List[Dict[str, float]]:
    xs = cfg.get("trend_reversal_params")
    if isinstance(xs, list) and xs:
        out: List[Dict[str, float]] = []
        for d in xs:
            if not isinstance(d, dict):
                continue
            out.append({"tick_trend": float(d.get("tick_trend", 0.0)),
                        "tick_reversal": float(d.get("tick_reversal", 0.0))})
        if out:
            return out
    return _DEFAULT_TR_PARAMS

class Config:
    """Application configuration singleton."""
    _config: Dict[str, Any] | None = None

    @classmethod
    def get(cls) -> Dict[str, Any]:
        """Get cached configuration (loads via load_convert_trades_config())."""
        if cls._config is None:
            cls._config = load_convert_trades_config()
        return cls._config

    @classmethod
    def reload(cls) -> Dict[str, Any]:
        """Force reload configuration from disk/env."""
        cls._config = None
        return cls.get()