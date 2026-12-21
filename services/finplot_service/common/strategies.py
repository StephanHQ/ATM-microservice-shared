# services/panel_ui_service/common/strategies.py
from __future__ import annotations
import os
from typing import Any, Dict, List, Optional
from functools import lru_cache
from .http import json_request, HttpError

_admin_base = os.getenv("ANALYTICS_ADMIN_URL", "").rstrip("/")
CATALOG_URL = f"{_admin_base}/admin/catalog/strategies" if _admin_base else ""

@lru_cache(maxsize=1)
def load_strategy_catalog() -> Dict[str, Any]:
    """Load full strategy catalog from analytics service."""
    if not CATALOG_URL:
        return {}
    try:
        data = json_request("GET", CATALOG_URL)
        if isinstance(data, dict) and "strategies" in data:
            return {s["id"]: s for s in data["strategies"]}
        return {}
    except HttpError as e:
        print(f"Failed to load strategy catalog: {e}")
        return {}

def get_strategy_descriptor(strat_id: str) -> Optional[Dict[str, Any]]:
    catalog = load_strategy_catalog()
    return catalog.get(strat_id)

def schema_defaults_for_strategy(strat_id: str) -> Dict[str, Any]:
    """Extract default values from the JSON schema provided by Rust."""
    desc = get_strategy_descriptor(strat_id)
    if not desc:
        return {}
    
    schema = desc.get("params_schema", {})
    props = schema.get("properties", {})
    defaults = {}
    
    for key, spec in props.items():
        if "default" in spec:
            defaults[key] = spec["default"]
            
    return defaults