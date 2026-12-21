from __future__ import annotations
from typing import List, Dict, Any
import pandas as pd

def _iso(ts) -> str:
    return pd.to_datetime(ts, utc=True, errors="coerce").strftime("%Y-%m-%dT%H:%M:%SZ")

def markers_from_signals_and_trades(
    df_signals: pd.DataFrame | None,
    df_trades: pd.DataFrame | None,
    *,
    include_tp_sl: bool = True,
) -> List[Dict[str, Any]]:
    """Produce generic marker points consumable by ECharts helpers."""
    markers: List[Dict[str, Any]] = []

    if df_signals is not None and not df_signals.empty:
        for _, r in df_signals.iterrows():
            side = str(r.get("side","")).lower()
            color = "#2AAE67" if side == "buy" else "#D64B4B"
            shape = "triangleUp" if side == "buy" else "triangleDown"
            markers.append({
                "ts": _iso(r["ts"]),
                "price": float(r.get("price", 0.0) or 0.0),
                "text": f"sig:{side}",
                "color": color,
                "shape": shape,
            })
            if include_tp_sl:
                if r.get("tp"):
                    markers.append({"ts": _iso(r["ts"]), "price": float(r["tp"]), "text": "TP", "color": "#3CB371", "shape": "circle"})
                if r.get("sl"):
                    markers.append({"ts": _iso(r["ts"]), "price": float(r["sl"]), "text": "SL", "color": "#B22222", "shape": "circle"})

    if df_trades is not None and not df_trades.empty:
        for _, r in df_trades.iterrows():
            reason = str(r.get("reason",""))
            if reason in ("Enter","Exit"):
                color = "#2AAE67" if reason == "Enter" else "#FFA500"
                markers.append({
                    "ts": _iso(r["ts"]),
                    "price": float(r.get("price", 0.0) or 0.0),
                    "text": reason.lower(),
                    "color": color,
                    "shape": "pin",
                })

    return markers
