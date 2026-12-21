# services/panel_ui_service/common/indicators.py
"""Indicator catalog client - reads indicator metadata from catalog server."""
from __future__ import annotations
import os
from typing import Any, Dict, Optional, List
from functools import lru_cache
from .http import json_request, HttpError

@lru_cache(maxsize=1)
def load_catalog() -> Dict[str, Any]:
    """Load full indicator catalog from HTTP server."""
    url = os.getenv("INDICATOR_CATALOG_URL", "http://catalog:8080/catalog")
    try:
        data = json_request("GET", url)
        if isinstance(data, list):
            return {"indicators": {ind["id"]: ind for ind in data}}
        return {"indicators": {}}
    except HttpError:
        return {"indicators": {}}

def get_indicator_descriptor(ind_id: str) -> Optional[Dict[str, Any]]:
    """Get full descriptor for an indicator."""
    catalog = load_catalog()
    indicators = catalog.get("indicators", {})
    if isinstance(indicators, dict):
        return indicators.get(ind_id)
    elif isinstance(indicators, list):
        return next((ind for ind in indicators if ind.get("id") == ind_id), None)
    return None

def get_line_descriptors(ind_id: str) -> List[Dict[str, Any]]:
    """Get line rendering descriptors for an indicator."""
    desc = get_indicator_descriptor(ind_id)
    if not desc:
        return []
    
    output = desc.get("output", {})
    lines = output.get("lines", [])
    
    if not lines:
        return [{
            "name": ind_id,
            "line_type": "line",
            "line_style": "solid",
            "line_width": 2.0,
            "default_visible": True,
            "color": None,
            "pivot_kinds": None,
        }]
    
    return lines


def get_level_render_spec(ind_id: str) -> Optional[Dict[str, Any]]:
    """
    Get level rendering spec for a horizontal-ray indicator.
    
    Returns None if the indicator doesn't have level_render defined.
    
    When present, returns dict with:
      - level_styles: list of {timeframe, display, short_label, color, width, style, default_enabled}
      - touched: {color, style, width}
      - timeframe_column: str ("pivot_kind" or "period")
      - timeframe_extraction: str ("prefix_strip" or "direct")
    """
    desc = get_indicator_descriptor(ind_id)
    if not desc:
        return None
    
    output = desc.get("output", {})
    return output.get("level_render")


def _blend_hex(base: str, tint: str, amount: float = 0.35) -> str:
    """Blend tint into base color at the given amount (0=all base, 1=all tint)."""
    try:
        r0, g0, b0 = int(base[1:3], 16), int(base[3:5], 16), int(base[5:7], 16)
        r1, g1, b1 = int(tint[1:3], 16), int(tint[3:5], 16), int(tint[5:7], 16)
        r = int(r0 * (1 - amount) + r1 * amount)
        g = int(g0 * (1 - amount) + g1 * amount)
        b = int(b0 * (1 - amount) + b1 * amount)
        return f"#{r:02x}{g:02x}{b:02x}"
    except Exception:
        return base


def get_level_style_for_timeframe(
    level_spec: Dict[str, Any],
    timeframe: str,
    is_touched: bool = False,
) -> Dict[str, Any]:
    """
    Look up the rendering style for a specific timeframe from a LevelRenderSpec.

    Returns dict with: color, width, style, display, short_label
    Falls back to the touched style or a default if timeframe is unknown.
    """
    if is_touched:
        touched = level_spec.get("touched", {})
        tf_style = _find_tf_style(level_spec, timeframe)
        gray = touched.get("color", "#555555")
        tf_color = tf_style.get("color", gray)
        return {
            "color": _blend_hex(gray, tf_color, 0.35),
            "width": touched.get("width", 1.0),
            "style": "dotted_loose",
            "display": tf_style.get("display", timeframe.upper()),
            "short_label": tf_style.get("short_label", timeframe.upper()),
        }
    
    tf_style = _find_tf_style(level_spec, timeframe)
    return {
        "color": tf_style.get("color", "#00E676"),
        "width": tf_style.get("width", 1.5),
        "style": tf_style.get("style", "solid"),
        "display": tf_style.get("display", timeframe.upper()),
        "short_label": tf_style.get("short_label", timeframe.upper() or "?"),
    }


def _find_tf_style(level_spec: Dict[str, Any], timeframe: str) -> Dict[str, Any]:
    """Find the LevelStyleDescriptor matching a timeframe key."""
    for ls in level_spec.get("level_styles", []):
        if ls.get("timeframe") == timeframe:
            return ls
    # Fallback
    return {
        "timeframe": timeframe,
        "display": timeframe.upper() or "Level",
        "short_label": timeframe.upper() or "?",
        "color": "#00E676",
        "width": 1.5,
        "style": "solid",
        "default_enabled": True,
    }


def extract_timeframe_from_row(
    level_spec: Dict[str, Any],
    row_data: Dict[str, Any],
) -> str:
    """
    Extract the timeframe string from a data row based on the level_render spec.
    
    For "prefix_strip": strips "untouched_" or "touched_" from pivot_kind
    For "direct": reads the column value as-is
    """
    col = level_spec.get("timeframe_column", "pivot_kind")
    extraction = level_spec.get("timeframe_extraction", "direct")
    raw_val = str(row_data.get(col, ""))
    
    if extraction == "prefix_strip":
        for prefix in ("untouched_", "touched_"):
            if raw_val.startswith(prefix):
                return raw_val[len(prefix):]
        return raw_val
    else:  # "direct"
        return raw_val


def schema_defaults_for_indicator(ind_id: str, session_interval: str = "1m") -> Dict[str, Any]:
    """Extract default values from indicator's params schema."""
    desc = get_indicator_descriptor(ind_id)
    if not desc:
        return {}
    
    schema = desc.get("params_schema", {})
    props = schema.get("properties", {})
    defaults = {}
    
    for key, spec in props.items():
        if "default" in spec:
            defaults[key] = spec["default"]
        elif key == "interval" and "interval" not in defaults:
            defaults["interval"] = session_interval
    
    return defaults

def assemble_params_from_ui(params: Dict[str, Any]) -> Dict[str, Any]:
    """Clean UI params before sending to backend."""
    clean = {k: v for k, v in params.items() if k != "interval"}
    return clean

def sanitize_indicator_string(s: str) -> str:
    """Sanitize an indicator key string for parsing."""
    return s.strip()