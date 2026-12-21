# services/panel_ui_service/common/echarts_helpers.py
from __future__ import annotations

from typing import Any, Dict, List, Mapping, Optional, Sequence, Tuple, Union
import math
import pandas as pd
import numpy as np

Point = Mapping[str, Any]

# ─────────────────────────────────────────────────────────────────────────────
# Helper Converters
# ─────────────────────────────────────────────────────────────────────────────

def _to_ms_utc(x) -> int:
    try:
        if isinstance(x, (int, float)): return int(x)
        ts = pd.to_datetime(x, utc=True)
        if hasattr(ts, 'timestamp'):
            return int(ts.timestamp() * 1000)
        return int(pd.to_datetime(ts).timestamp() * 1000)
    except:
        return 0

def _candles_to_time_arrays(df: pd.DataFrame) -> List[List[Any]]:
    if df is None or df.empty:
        return []
    
    try:
        times = pd.to_datetime(df["ts"], utc=True).values.astype("datetime64[ms]").astype(np.int64)
    except Exception:
        times = df["ts"].apply(_to_ms_utc).values
    
    data_array = np.column_stack([
        times,
        df["open"].astype(float).values,
        df["close"].astype(float).values,
        df["low"].astype(float).values,
        df["high"].astype(float).values,
    ]).tolist()
    
    return data_array

def _mk_xy_from_point(p: Mapping[str, Any]) -> Optional[List[Any]]:
    t_val = p.get("ts", p.get("time"))
    if t_val is None: return None
    x = _to_ms_utc(t_val)
    y = p.get("price", p.get("value", p.get("y")))
    
    if y is None: 
        return [x, None]
        
    try:
        y = float(y)
        if math.isnan(y): 
            return [x, None]
    except:
        return [x, None]
        
    return [x, y]

def _markers_to_scatter(markers: Sequence[Point]) -> List[Dict[str, Any]]:
    if not markers: return []
    out = []
    for m in markers:
        xy = _mk_xy_from_point(m)
        if not xy or xy[1] is None: continue
        symbol_type = _to_echarts_symbol(m.get("shape"))
        item = {
            "value": xy,
            "itemStyle": {"color": m.get("color", "#888")},
            "symbol": symbol_type,
            "symbolSize": m.get("size", 12),            
            "symbolRotate": m.get("rotation", 0),        
            "symbolOffset": m.get("offset", [0, 0]),     
            "name": m.get("text", "marker"),
            "label": {
                "show": True, "position": "top", "formatter": "{b}", 
                "fontSize": 10, "color": m.get("color", "#888")
            }
        }
        if "tooltip" in m:
            item["tooltip"] = {"formatter": m["tooltip"]}
        out.append(item)
    return out

def _to_echarts_symbol(shape: Optional[str]) -> str:
    s = (shape or "").lower()
    if "arrowup" in s or "triangleup" in s:    return "triangle"
    if "arrowdown" in s or "triangledown" in s:return "triangle" 
    if "triangle" in s:                        return "triangle"
    if "circle" in s:                          return "circle"
    return "pin"

def _overlays_to_series(
    overlays: Sequence[Mapping[str, Any]], 
    xAxisIndex: int, 
    yAxisIndex: int,
    min_ts: Optional[int] = None,
    max_ts: Optional[int] = None
) -> List[Dict[str, Any]]:
    out = []
    for idx, ov in enumerate(overlays or []):
        if ov.get("is_markline"): continue

        # ── Pass-through scatter series (e.g. nPOC labels) ──
        if ov.get("_is_scatter_label"):
            # These are injected directly by ChartComponent._update_chart
            # after make_price_echarts_options returns. Skip here.
            continue

        typ = (ov.get("type") or "").lower()
        data = []
        raw_data = ov.get("data") or []
        
        if raw_data and isinstance(raw_data[0], list):
             data = raw_data 
        else:
            for p in raw_data:
                xy = _mk_xy_from_point(p)
                if xy: data.append(xy)
        
        if not data: continue

        # --- DATA PADDING ---
        if min_ts is not None and data[0][0] > min_ts:
            data.insert(0, [min_ts, None])
        if max_ts is not None and data[-1][0] < max_ts:
            data.append([max_ts, None])

        name = ov.get("name", "indicator")
        sid = f"ov:{name}_{idx}"
        
        clip_setting = ov.get("clip", True)

        if typ == "histogram":
            out.append({
                "type": "bar", "name": name, "id": sid,
                "xAxisIndex": xAxisIndex, "yAxisIndex": yAxisIndex,
                "data": data, "large": True,
                "itemStyle": {"opacity": 0.8},
                "clip": clip_setting
            })
        else:
            cfg = {
                "type": "line", "name": name, "id": sid,
                "xAxisIndex": xAxisIndex, "yAxisIndex": yAxisIndex,
                "data": data,
                "showSymbol": False,
                "lineStyle": {
                    "width": ov.get("lineWidth", 2),
                    "color": ov.get("color"),
                    "type": ov.get("lineType", "solid"),
                },
                "connectNulls": ov.get("connectNulls", True),
                "clip": clip_setting
            }
            if ov.get("color"): cfg["itemStyle"] = {"color": ov.get("color")}
            if ov.get("step") is not None: cfg["step"] = ov["step"]
            out.append(cfg)
    return out

# ─────────────────────────────────────────────────────────────────────────────
# Main Chart Configuration
# ─────────────────────────────────────────────────────────────────────────────

def make_price_echarts_options(
    *,
    candles_df: pd.DataFrame,
    overlays: Optional[Sequence[Mapping[str, Any]]] = None,
    subpane_overlays: Optional[Sequence[Mapping[str, Any]]] = None,
    separate_panes: Optional[Sequence[Mapping[str, Any]]] = None,
    markers: Optional[Sequence[Point]] = None,
    show_vp: bool = False,
    vp_bins: int = 120,
    height: int = 600,
    theme_colors: Optional[Mapping[str, str]] = None,
    show_tooltip: bool = True,
    initial_zoom: bool = True,
    **kwargs
) -> Dict[str, Any]:
    
    theme = theme_colors or {}
    text_col = theme.get("text", "#D9D9D9")
    bg_col = theme.get("bg", "#0E1117")
    grid_col = theme.get("grid", "#2A2A2A")
    up_col = theme.get("up", "#2AAE67")
    down_col = theme.get("down", "#D64B4B")

    # 1. Convert Candles
    candle_data = _candles_to_time_arrays(candles_df)
    if not candle_data:
        return {"title": {"text": "No Data", "left": "center", "textStyle": {"color": text_col}}}

    global_min_ts = candle_data[0][0]
    global_max_ts = candle_data[-1][0]

    separate = separate_panes or []
    n_sep = len(separate)
    
    FIXED_LEFT = 60
    FIXED_RIGHT = 60
    
    TOP_M = 5
    SLIDER_H = 8
    PANE_H = 18
    GAP = 2
    
    reserved = TOP_M + SLIDER_H + (n_sep * (PANE_H + GAP))
    main_h = max(20, 100 - reserved)

    grids = []
    x_axes = []
    y_axes = []
    series = []
    titles = []
    x_indices = []

    # 1. Main Grid
    grids.append({
        "top": f"{TOP_M}%", "left": FIXED_LEFT, "right": FIXED_RIGHT,
        "height": f"{main_h}%", "containLabel": False
    })
    
    x_indices.append(0)
    x_axes.append({
        "type": "time", 
        "gridIndex": 0,
        "boundaryGap": False,
        "axisLine": {"lineStyle": {"color": grid_col}},
        "splitLine": {"show": False},
        "axisLabel": {"show": (n_sep == 0), "color": text_col},
        "min": global_min_ts,
        "max": global_max_ts,
    })
    
    y_axes.append({
        "type": "value", "gridIndex": 0, "scale": True,
        "axisLabel": {"color": text_col},
        "splitLine": {"lineStyle": {"color": grid_col}},
    })

    series.append({
        "type": "candlestick",
        "name": "Price",
        "xAxisIndex": 0, "yAxisIndex": 0,
        "data": candle_data,
        "encode": {"x": 0, "y": [1, 2, 3, 4]},
        "itemStyle": {
            "color": up_col, "color0": down_col,
            "borderColor": up_col, "borderColor0": down_col
        },
        "large": False,          
        "barMaxWidth": 20,     
        "barMinWidth": 2,
        "clip": True,
    })

    mdata = _markers_to_scatter(markers or [])
    if mdata:
        series.append({
            "type": "scatter", "name": "Markers",
            "xAxisIndex": 0, "yAxisIndex": 0,
            "data": mdata, "z": 100,
            "clip": True
        })

    if overlays:
        ov_series = _overlays_to_series(overlays, 0, 0, global_min_ts, global_max_ts)
        series.extend(ov_series)
        names = set(s["name"] for s in ov_series if s.get("name"))
        titles.append({
            "text": "",
            "subtext": "  ".join(names),
            "left": FIXED_LEFT, "top": 0,
            "subtextStyle": {"color": "#AAA", "fontSize": 11}
        })

    # 2. Separate Panes
    curr_top = TOP_M + main_h + GAP
    
    for i, sp in enumerate(separate):
        idx = i + 1
        grids.append({
            "top": f"{curr_top}%", "left": FIXED_LEFT, "right": FIXED_RIGHT,
            "height": f"{PANE_H}%", "containLabel": False
        })
        
        x_indices.append(idx)
        x_axes.append({
            "type": "time",
            "gridIndex": idx,
            "boundaryGap": False,
            "axisLine": {"lineStyle": {"color": grid_col}},
            "axisLabel": {"show": (i == n_sep - 1), "color": text_col},
            "splitLine": {"show": False},
            "min": global_min_ts,
            "max": global_max_ts,
        })
        
        y_axes.append({
            "type": "value", "gridIndex": idx, "scale": True,
            "splitLine": {"lineStyle": {"color": grid_col}},
            "axisLabel": {"color": text_col, "fontSize": 10}
        })
        
        sp_series = _overlays_to_series([sp], idx, idx, global_min_ts, global_max_ts)
        series.extend(sp_series)
        
        titles.append({
            "text": sp.get("name", ""),
            "top": f"{curr_top}%", "left": FIXED_LEFT + 5,
            "textStyle": {"fontSize": 11, "color": text_col}
        })
        
        curr_top += PANE_H + GAP

    # 3. DataZoom
    dz_inside = {
        "type": "inside",
        "xAxisIndex": x_indices,
        "filterMode": "none"
    }
    
    dz_slider = {
        "type": "slider",
        "xAxisIndex": x_indices,
        "bottom": 5,
        "height": f"{SLIDER_H}%",
        "textStyle": {"color": text_col},
        "filterMode": "none"
    }
    
    dz_y = {
        "type": "slider",
        "yAxisIndex": [0],        
        "filterMode": "none",     
        "width": 12,              
        "right": 5,               
        "top": f"{TOP_M}%",       
        "height": f"{main_h}%",   
        "handleSize": "0%",       
        "showDetail": False,      
        "borderColor": "transparent",
        "backgroundColor": "rgba(40,40,40,0.1)",
        "fillerColor": "rgba(100,100,100,0.2)"
    }

    dz_y_inside = {
        "type": "inside",
        "yAxisIndex": [0],
        "filterMode": "none",
        "zoomOnMouseWheel": "shift",
        "moveOnMouseMove": "shift",
        "preventDefaultMouseMove": False
    }

    if initial_zoom:
        total_candles = len(candle_data)
        start_idx = int(total_candles * 0.8) if total_candles > 50 else 0
        view_start_val = candle_data[start_idx][0]
        view_end_val = candle_data[-1][0]
        
        dz_inside["startValue"] = view_start_val
        dz_inside["endValue"] = view_end_val
        
        dz_slider["startValue"] = view_start_val
        dz_slider["endValue"] = view_end_val
        
        dz_y["start"] = 0
        dz_y["end"] = 100
        
        dz_y_inside["start"] = 0
        dz_y_inside["end"] = 100

    datazoom = [dz_inside, dz_slider, dz_y, dz_y_inside]

    return {
        "backgroundColor": bg_col,
        "textStyle": {"color": text_col},
        "animation": False,
        "grid": grids,
        "xAxis": x_axes,
        "yAxis": y_axes,
        "series": series,
        "dataZoom": datazoom,
        "title": titles,
        "tooltip": {
            "trigger": "axis", 
            "confine": True,
            "axisPointer": {"type": "cross", "label": {"backgroundColor": "#505765"}}
        } if show_tooltip else None,
        "axisPointer": {"link": [{"xAxisIndex": "all"}]}
    }