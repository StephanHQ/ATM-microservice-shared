# services/panel_ui_service/common/candles_jobs.py
from __future__ import annotations

import json
import logging
import os
from typing import Dict, Optional, List, Any, Tuple
from urllib.parse import quote

from .http import json_request, HttpError

# Configure logger to ensure it prints to Docker console
logging.basicConfig(level=logging.INFO)
log = logging.getLogger("candles_jobs")

ADMIN_URL = os.getenv("ANALYTICS_ADMIN_URL", os.getenv("CONVERT_CANDLES_ADMIN_BASE", "")).rstrip("/")

def _url(path: str) -> str:
    return f"{ADMIN_URL}{path}"

def list_strategies() -> List[Dict[str, Any]]:
    if not ADMIN_URL:
        return []
    url = _url("/admin/strategies")
    try:
        log.info(f"🔍 Fetching strategies from: {url}")
        res = json_request("GET", url)
        return res if isinstance(res, list) else []
    except HttpError as e:
        log.error(f"❌ Failed to list strategies: {e}")
        return []

def add_strategy(
    name: str,
    strategy_id: str,
    params: Dict[str, Any],
    symbols: List[str],
    source: str = "candles",
    timeframe: Optional[str] = "1m",
    renko: Optional[Dict[str, float]] = None,
    trendreversal: Optional[Dict[str, float]] = None,
    full_history: bool = False,
) -> Dict[str, Any]:
    """
    Start a new strategy on the analytics service.

    Returns dict with:
      - status: "added" | "failed"
      - strategy_key: str
      - name: str
      - required_indicators: List[Dict]
    """
    payload: Dict[str, Any] = {
        "name": name,
        "strategy": strategy_id,
        "source": source,
        "timeframe": timeframe if source in ("candles", "raw_candles") else None,
        "params": params,
        "symbols": symbols,
    }

    if renko is not None:
        payload["renko"] = renko
    if trendreversal is not None:
        payload["trendreversal"] = trendreversal
    if full_history:
        payload["full_history"] = True

    url = _url(f"/admin/strategies")
    log.info(f"🚀 Sending START STRATEGY request to {url}")
    log.info(f"📦 Payload: {json.dumps(payload, indent=2)}")

    try:
        res = json_request("POST", url, json=payload)
        log.info(f"✅ Add strategy response: {res}")

        required_indicators = res.get("required_indicators", [])

        if required_indicators:
            log.info(f"📊 Strategy requires {len(required_indicators)} indicators:")
            for ind in required_indicators:
                log.info(f"   - {ind.get('display', ind.get('key', 'unknown'))}")

        return {
            "status": "added",
            "strategy_key": res.get("strategy_key", ""),
            "name": name,
            "required_indicators": required_indicators,
        }
    except HttpError as e:
        log.error(f"❌ Failed to add strategy {name}: {e}")
        return {"status": "failed", "error": str(e), "required_indicators": []}
    
def get_strategy_requirements(
    strategy_id: str,
    params: Dict[str, Any],
    timeframe: str = "1m",
    source: str = "candles",
) -> List[Dict[str, Any]]:
    """
    Preview the indicator requirements for a strategy WITHOUT starting it.
    Useful for showing users what indicators will be added.
    
    Returns list of indicator descriptors.
    """
    payload = {
        "strategy": strategy_id,
        "params": params,
        "timeframe": timeframe,
        "source": source,
    }
    
    url = _url("/admin/strategies/preview-requirements")
    log.info(f"🔮 Previewing requirements for {strategy_id}")
    
    try:
        res = json_request("POST", url, json=payload)
        return res.get("required_indicators", []) if isinstance(res, dict) else []
    except HttpError as e:
        log.warning(f"Preview endpoint not available: {e}")
        return []

def backfill_strategy(name: str, from_ts: Optional[str] = None, to_ts: Optional[str] = None, full_history: bool = False) -> Dict[str, Any]:
    """Trigger a historical backfill for a running strategy."""
    url = _url(f"/admin/strategies/{quote(name, safe='')}/backfill")
    payload: Dict[str, Any] = {}
    if full_history:
        payload["full_history"] = True
    else:
        if from_ts:
            payload["from_ts"] = from_ts
        if to_ts:
            payload["to_ts"] = to_ts
    log.info(f"⚡ Triggering backfill for strategy: {name}, payload: {payload}")
    try:
        res = json_request("POST", url, json=payload if payload else None)
        log.info(f"✅ Backfill response: {res}")
        return {"status": "started", "details": res}
    except HttpError as e:
        log.error(f"❌ Failed to trigger backfill for {name}: {e}")
        return {"status": "failed", "error": str(e)}

def remove_strategy(name_or_key: str) -> Dict[str, Any]:
    try:
        log.info(f"🗑️ Removing strategy: {name_or_key}")
        json_request("DELETE", _url(f"/admin/strategies/{quote(name_or_key, safe='')}"))
        return {"status": "removed", "strategy": name_or_key}
    except HttpError as e:
        log.error(f"❌ Failed to remove strategy: {e}")
        return {"status": "failed", "error": str(e)}

# ──────────────────────────────────────────────────────────────────────────────
# Indicator key parser
# ──────────────────────────────────────────────────────────────────────────────
#
# Canonical key format (from indicator_keys server / build_key):
#   id(param1=val1,param2=val2)@timeframe|src=source|extra1=val1|extra2=val2
#
# When there is NO timeframe (e.g. TR candles):
#   id(param1=val1)|src=trendreversal.close|reversal=26|trend=44
#
# FIX: The old parser required ")@" to activate the canonical branch.
#      Keys without a timeframe (no @) fell through to the legacy branch
#      which treated "vwap()" as the indicator name and "src=..." as source.
# ──────────────────────────────────────────────────────────────────────────────

def _parse_value(v: str) -> Any:
    """Parse a string value to the appropriate Python type."""
    lv = v.lower()
    if lv in ("true", "false"):
        return lv == "true"
    if lv in ("yes", "no"):
        return lv == "yes"
    try:
        return float(v) if "." in v else int(v)
    except ValueError:
        return v

def _parse_indicator_key_any(key: str) -> Tuple[str, Dict[str, Any], str, str, Dict[str, str]]:
    """
    Parse any indicator key format into (ind_id, params, timeframe, source, extras).
    
    Handles:
      - Canonical:  vwap()@1m|src=candles.close
      - No-TF:     vwap()|src=trendreversal.close|reversal=26|trend=44
      - Legacy:     ema:{"period":20}|candles.close|1m
    """
    key = key or ""

    # ── Canonical format: has "(" and ")" ────────────────────────
    if "(" in key and ")" in key:
        ind_id = key.split("(", 1)[0]
        params_str = key[key.index("(") + 1 : key.index(")")]

        # Parse params from inside parentheses
        params: Dict[str, Any] = {}
        if params_str:
            for kv in params_str.split(","):
                if "=" in kv:
                    k, v = kv.split("=", 1)
                    params[k.strip()] = _parse_value(v.strip())

        # Everything after the closing ")"
        after_paren = key[key.index(")") + 1:]

        # Extract optional @timeframe
        timeframe = ""
        rest = after_paren
        if rest.startswith("@"):
            rest = rest[1:]  # skip "@"
            if "|" in rest:
                timeframe, rest = rest.split("|", 1)
            else:
                timeframe = rest
                rest = ""
        else:
            # No @timeframe — strip leading "|" if present
            rest = rest.lstrip("|")

        # Parse |key=value segments (src, extras)
        source = "candles.close"
        extras: Dict[str, str] = {}
        for seg in rest.split("|"):
            seg = seg.strip()
            if not seg:
                continue
            if "=" in seg:
                k, v = seg.split("=", 1)
                k = k.strip()
                v = v.strip()
                if k == "src":
                    source = v
                else:
                    extras[k] = v

        return ind_id, params, timeframe, source, extras

    # ── Legacy format: no parentheses ────────────────────────────
    parts = key.split("|")
    ind_part = parts[0] if parts else ""
    if ":" in ind_part:
        ind_id_leg, params_json = ind_part.split(":", 1)
        try:
            params_leg = json.loads(params_json) if params_json.startswith("{") else {}
        except json.JSONDecodeError:
            params_leg = {}
    else:
        ind_id_leg, params_leg = ind_part, {}

    source_leg = parts[1] if len(parts) > 1 and parts[1] else "candles.close"
    timeframe_leg = parts[2] if len(parts) > 2 and parts[2] else ""
    extras_leg: Dict[str, str] = {}
    if len(parts) > 3:
        for p in parts[3:]:
            if "=" in p:
                k, v = p.split("=", 1)
                extras_leg[k] = v

    return ind_id_leg, params_leg, timeframe_leg, source_leg, extras_leg


def enqueue_indicator(symbol: str, indicator_key: str, from_ts: Optional[str] = None, to_ts: Optional[str] = None) -> Dict[str, Any]:
    ind_name, params, timeframe, src, extras = _parse_indicator_key_any(indicator_key)

    source, price = ("candles", "close")
    if src:
        if "." in src:
            source, price = src.split(".", 1)
        else:
            source, price = src, "close"

    needs_timeframe = source in ("candles", "raw_candles")

    job_config: Dict[str, Any] = {
        "name": f"{symbol}_{indicator_key}",
        "source": source,
        "timeframe": timeframe if needs_timeframe else None,
        "price": price,
        "indicator": ind_name,
        "params": params,
        "symbols": [symbol],
    }

    if source == "renko" and "brick" in extras:
        try:
            job_config["renko"] = {"brick_size": float(extras["brick"])}
        except ValueError:
            pass
    if source == "trendreversal" and "trend" in extras and "reversal" in extras:
        try:
            job_config["trendreversal"] = {
                "tick_trend": float(extras["trend"]),
                "tick_reversal": float(extras["reversal"]),
            }
        except ValueError:
            pass

    if from_ts:
        job_config["from_ts"] = from_ts
    if to_ts:
        job_config["to_ts"] = to_ts

    log.info(f"📤 Enqueueing indicator: {job_config}")
    try:
        res = json_request("POST", _url("/admin/indicators"), json=job_config)
        return {
            "status": "enqueued",
            "job_name": job_config["name"],
            "indicator_key": res.get("indicator_key", indicator_key),
        }
    except HttpError as e:
        log.error("Failed to enqueue %s: %s", indicator_key, e)
        return {"status": "failed", "error": str(e)}

def remove_indicator(symbol: str, indicator_key: str) -> Dict[str, Any]:
    job_name = f"{symbol}_{indicator_key}"
    try:
        json_request("DELETE", _url(f"/admin/indicators/{quote(job_name, safe='')}"))
        return {"status": "removed", "job_name": job_name}
    except HttpError as e:
        return {"status": "failed", "error": str(e)}

def get_job_status(symbol: str, indicator_key: str) -> Dict[str, Any]:
    job_name = f"{symbol}_{indicator_key}"
    try:
        job = json_request("GET", _url(f"/admin/indicators/{quote(job_name, safe='')}"))
        if isinstance(job, dict) and job:
            return {"status": "active", "job_name": job_name, "indicator": job.get("indicator"), "params": job.get("params"), "last_update": job.get("last_update", "unknown")}
        return {"status": "not_found"}
    except HttpError:
        return {"status": "not_found"}

def job_exists(symbol: str, indicator_key: str) -> bool:
    return get_job_status(symbol, indicator_key).get("status") == "active"

def upsert_indicator(symbol: str, indicator_key: str) -> Dict[str, Any]:
    if job_exists(symbol, indicator_key): return {"status": "exists", "job_name": f"{symbol}_{indicator_key}"}
    return enqueue_indicator(symbol, indicator_key)

def replace_indicator(symbol: str, old_indicator_key: str, new_indicator_key: str) -> Dict[str, Any]:
    results: Dict[str, Any] = {"symbol": symbol, "old_key": old_indicator_key, "new_key": new_indicator_key}
    if old_indicator_key == new_indicator_key:
        results["action"] = "upsert_only"
        results["upsert"] = upsert_indicator(symbol, new_indicator_key)
        return results
    rm = remove_indicator(symbol, old_indicator_key)
    if rm.get("status") == "failed" and "HTTP 404" in (rm.get("error") or ""):
        rm = {"status": "removed", "job_name": f"{symbol}_{old_indicator_key}"}
    results["remove_old"] = rm
    enq = enqueue_indicator(symbol, new_indicator_key)
    results["enqueue_new"] = enq
    results["action"] = "replace"
    return results

# ── Standard helpers below ────────────────────────────────────────────────────

def list_jobs() -> List[Dict[str, Any]]:
    try:
        res = json_request("GET", _url("/admin/indicators"))
        return res if isinstance(res, list) else []
    except HttpError as e:
        log.error("Failed to list jobs: %s", e)
        return []

def get_job(name: str) -> Optional[Dict[str, Any]]:
    try:
        res = json_request("GET", _url(f"/admin/indicators/{quote(name, safe='')}"))
        return res if isinstance(res, dict) else None
    except HttpError:
        return None

def get_strategy(name: str) -> Optional[Dict[str, Any]]:
    try:
        for s in list_strategies():
            if s.get("name") == name: return s
        return None
    except Exception: return None

def discover_active_indicators(symbol: str) -> List[str]: return []