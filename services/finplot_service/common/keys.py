# services/panel_ui_service/common/keys.py
from __future__ import annotations

import os
import logging
from typing import Any, Dict, Mapping
from functools import lru_cache
import json

from .http import json_request, HttpError

KEYS_BASE = os.getenv("INDICATOR_KEY_SERVER", "http://indicator_keys:8081").rstrip("/")

log = logging.getLogger(__name__)

class KeyServerError(RuntimeError):
    pass

def _post(path: str, payload: Mapping[str, Any]) -> Dict[str, Any]:
    url = f"{KEYS_BASE}{path}"
    try:
        return json_request("POST", url, json=payload)
    except HttpError as ex:
        raise KeyServerError(str(ex)) from ex

def normalize_indicator_params(ind_id: str, params: Dict[str, Any]) -> Dict[str, Any]:
    """
    Add indicator-specific defaults that the Rust service will include.
    This ensures Python-side keys match Rust-side keys.
    """
    normalized = params.copy()
    
    # RSI always has method=wilder as default
    if ind_id == "rsi":
        if "method" not in normalized:
            normalized["method"] = "wilder"
        if "period" not in normalized:
            normalized["period"] = 14
    
    # EMA defaults
    if ind_id == "ema":
        if "period" not in normalized:
            normalized["period"] = 20
    
    # SMA defaults
    if ind_id == "sma":
        if "period" not in normalized:
            normalized["period"] = 20
    
    return normalized

@lru_cache(maxsize=128)
def _build_key_cached(id: str, params_json: str, timeframe: str, source: str, extras_json: str) -> str:
    """Internal cached worker for key building."""
    params = json.loads(params_json)
    extras = json.loads(extras_json)
    
    normalized_params = normalize_indicator_params(id, params)
    
    payload = {
        "id": str(id),
        "params": normalized_params,
        "timeframe": str(timeframe or ""),
        "source": str(source),
        "extras": {str(k): str(v) for k, v in extras.items()},
    }
    
    # Log only on cache miss to reduce noise
    # log.info(f"🔑 Calling key server with: {payload}")
    
    res = _post("/api/v1/key/build", payload)
    key = res.get("key")
    
    # log.info(f"🔑 Key server returned: {key}")
    
    if not key or not isinstance(key, str):
        raise KeyServerError(f"indicator-keys returned invalid build response: {res}")
    return key

def build_key(
    *,
    id: str,
    params: Dict[str, Any] | None = None,
    timeframe: str | None = None,
    source: str = "candles.close",
    extras: Dict[str, str] | None = None,
) -> str:
    """
    Public wrapper that handles dict serialization for the cached worker.
    """
    # Serialize dicts to strings so they are hashable for lru_cache
    # sort_keys=True ensures {a:1, b:2} is treated same as {b:2, a:1}
    p_json = json.dumps(params or {}, sort_keys=True)
    e_json = json.dumps(extras or {}, sort_keys=True)
    
    return _build_key_cached(
        id=id,
        params_json=p_json,
        timeframe=timeframe or "",
        source=source,
        extras_json=e_json
    )

def parse_key(key: str) -> Dict[str, Any]:
    """
    Parse indicator key and return components.
    Returns dict with 'parts' containing: id, params, timeframe, source, extras
    """
    res = _post("/api/v1/key/parse", {"key": str(key)})
    if not isinstance(res, dict) or "parts" not in res:
        raise KeyServerError(f"indicator-keys returned invalid parse response: {res}")
    return res