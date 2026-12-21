# services/panel_ui_service/common/cache.py
from __future__ import annotations
from functools import lru_cache, wraps
from typing import Callable, List, Any, Optional
import hashlib
import json
import time

class CacheStrategy:
    """Centralized caching configuration."""
    TTL_STATIC   = 3600   # 1 hour
    TTL_CONFIG   = 300    # 5 minutes
    TTL_DATA     = 5      # 5 seconds
    TTL_METADATA = 5      # 5 seconds

    @staticmethod
    def cached_data(ttl: int | None = None):
        """Simple LRU cache decorator."""
        def decorator(fn: Callable):
            @lru_cache(maxsize=128)
            @wraps(fn)
            def wrapper(*args, **kwargs):
                return fn(*args, **kwargs)
            return wrapper
        return decorator

    @staticmethod
    def cached_metadata(fn: Callable):
        """Cache metadata with LRU."""
        @lru_cache(maxsize=64)
        @wraps(fn)
        def wrapper(*args, **kwargs):
            return fn(*args, **kwargs)
        return wrapper

# Note: Panel has its own reactive state management via param.Parameterized
# The cached_computation and sticky functions from Streamlit version are not needed