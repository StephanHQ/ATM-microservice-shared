"""
Strategy view profiles loader.

Reads strategy_profiles.toml (service root, sibling of src/) — the single
source of truth bundling candle source + interval + signal stream per
strategy, so the finplot sidebar can switch strategies in one click.

The same registry is consumed by scripts/bt/view.sh to know which backtest
config reproduces a given profile.
"""
import os
import tomllib
from pathlib import Path
from typing import Any, Dict, List, Optional

# Service root = parent of src/. Overridable for tests / alt deployments.
_DEFAULT_PATH = Path(__file__).resolve().parent.parent / "strategy_profiles.toml"
_PATH = Path(os.getenv("STRATEGY_PROFILES_FILE", str(_DEFAULT_PATH)))

_cache: Optional[Dict[str, Dict[str, Any]]] = None


def _load() -> Dict[str, Dict[str, Any]]:
    global _cache
    if _cache is not None:
        return _cache
    try:
        with open(_PATH, "rb") as f:
            data = tomllib.load(f)
        _cache = data.get("profiles", {}) or {}
    except FileNotFoundError:
        print(f"[profiles] no registry at {_PATH}; profile switching disabled")
        _cache = {}
    except Exception as e:
        print(f"[profiles] failed to load {_PATH}: {e}")
        _cache = {}
    return _cache


def list_profiles() -> List[str]:
    """Profile names in registry order (insertion order preserved by tomllib)."""
    return list(_load().keys())


def get_profile(name: str) -> Optional[Dict[str, Any]]:
    """Return the profile dict for `name`, or None if unknown."""
    return _load().get(name)
