"""
Optimized SmartPoller — no more UTC-midnight sweep.

KEY CHANGE: The original SmartPoller re-fetched from UTC midnight every 60 seconds
"to catch late-arriving rows." This caused periodic load spikes where every active
data key fetched the entire current day simultaneously.

New approach:
  - First fetch: honors the sidebar's t_from (full backfill)
  - Subsequent: incremental with a 5-minute safe overlap
  - No periodic full-day sweep
  - Late-arriving rows are caught by the overlap window
"""
from __future__ import annotations
from dataclasses import dataclass, field
from datetime import datetime, timedelta
from typing import Any, Dict, Optional

import pandas as pd


@dataclass
class PollPlan:
    next_after_ms: int
    reason: str = "steady"


@dataclass
class SmartPoller:
    min_sleep_ms: int = 3000      # was 800
    max_sleep_ms: int = 15_000    # was 10_000
    grow_factor: float = 1.5      # was 1.6
    shrink_factor: float = 0.8    # was 0.7
    safe_overlap: timedelta = timedelta(minutes=5)  # was 1 minute

    _state: Dict[str, Dict[str, Any]] = field(default_factory=dict)
    _latest_plans: Dict[str, PollPlan] = field(default_factory=dict)

    def _k(self, key: str) -> Dict[str, Any]:
        return self._state.setdefault(key, {
            "last_ts": None,
            "sleep_ms": self.min_sleep_ms,
            "last_rows": 0,
            "did_initial_backfill": False,
            "initial_from": None,
        })

    def window(self, key: str, t_from: datetime, t_to: datetime) -> tuple[datetime, datetime]:
        """
        Decide which time window to fetch.

        Only two modes:
          1) Initial/changed-left-edge → [t_from, t_to)  (full range)
          2) Incremental → [max(last_ts - overlap, t_from), t_to)
        """
        s = self._k(key)
        now = t_to

        # (1) Initial backfill or left-edge changed
        initial_from: datetime | None = s.get("initial_from")
        left_changed = (
            initial_from is None
            or abs((t_from - initial_from).total_seconds()) >= 1
        )
        if not s["did_initial_backfill"] or left_changed:
            s["did_initial_backfill"] = True
            s["initial_from"] = t_from
            return (t_from, t_to)

        # (2) Incremental: fetch from (last_ts - overlap) or (now - 5min)
        last_ts = s.get("last_ts")
        if last_ts is not None:
            start = max(t_from, last_ts - self.safe_overlap)
        else:
            start = max(t_from, now - timedelta(minutes=5))

        return (start, t_to)

    def observe(self, key: str, df: Optional[pd.DataFrame]) -> PollPlan:
        s = self._k(key)
        got = int(0 if df is None or df.empty else len(df))

        if got > 0:
            try:
                last = pd.to_datetime(df["ts"], utc=True, errors="coerce").max()
                if pd.notna(last):
                    s["last_ts"] = last.to_pydatetime().replace(tzinfo=None)
            except Exception:
                pass
            s["sleep_ms"] = max(self.min_sleep_ms, int(s["sleep_ms"] * self.shrink_factor))
            s["last_rows"] = got
            plan = PollPlan(s["sleep_ms"], reason=f"new:{got}")
        else:
            s["sleep_ms"] = min(self.max_sleep_ms, int(s["sleep_ms"] * self.grow_factor))
            s["last_rows"] = 0
            plan = PollPlan(s["sleep_ms"], reason="idle")

        self._latest_plans[key] = plan
        return plan

    def reset(self, key: str):
        self._state.pop(key, None)
        self._latest_plans.pop(key, None)

    def reset_all(self):
        self._state.clear()
        self._latest_plans.clear()

    def next_wait_ms(self, default_ms: int) -> tuple[int, str]:
        if not self._latest_plans:
            return default_ms, "none"
        ms = min(p.next_after_ms for p in self._latest_plans.values())
        reasons = "/".join(p.reason for p in self._latest_plans.values())
        return ms, reasons