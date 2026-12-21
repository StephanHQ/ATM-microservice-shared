"""
plotting.py — Batched rendering helpers for finplot layout.

Change 6: BatchedLevelRenderer now uses QPicture-recorded geometry instead
of NaN-gap PlotCurveItems. One scene item per category (lines, labels),
paint() = single QPicture replay with zero Python-per-element overhead.
The QPicture is only rebuilt when levels fingerprint changes (~500 lines
rebuild in <1ms). pg.TextItem objects are eliminated entirely.
"""
import numpy as np
import pandas as pd
import pyqtgraph as pg
from PyQt6.QtGui import QFont, QPainter, QPicture
from PyQt6.QtCore import Qt, QPointF, QRectF
from typing import Any, Dict, List, Optional, Set, Tuple
from collections import defaultdict

# ── Z-value hierarchy (higher = drawn on top) ────────────────────
# Above the candle/volume layer (finplot live items) so horizontal level
# rays aren't occluded by the dense candle body; below the fib scatters (58+).
Z_LEVEL_LINE  = 55
Z_LEVEL_LABEL = 56

def _pg_line_style(style_str: str):
    return {
        "solid":       Qt.PenStyle.SolidLine,
        "dashed":      Qt.PenStyle.DashLine,
        "dotted":      Qt.PenStyle.DotLine,
        "dashdot":     Qt.PenStyle.DashDotLine,
        "dotted_loose": Qt.PenStyle.CustomDashLine,
    }.get((style_str or "").lower(), Qt.PenStyle.SolidLine)

_CUSTOM_DASH_PATTERNS = {
    "dotted_loose": [1.0, 6.0],  # 1 unit dot, 6 unit gap
}


class _PictureItem(pg.GraphicsObject):
    """Single scene item that replays a QPicture — zero per-element paint overhead."""
    def __init__(self):
        super().__init__()
        self._picture = QPicture()
        self._rect = QRectF()

    def set_picture(self, picture: QPicture):
        self.prepareGeometryChange()
        self._picture = picture
        self._rect = QRectF(picture.boundingRect())
        self.update()

    def boundingRect(self):
        return self._rect

    def paint(self, p, *_):
        p.drawPicture(0, 0, self._picture)


class BatchedLevelRenderer:
    """
    Renders horizontal level lines (naked POCs, untouched opens, etc.)
    via QPicture recording — one scene item for all lines, one for all labels.

    QPicture records QPainter commands once; paint() replays via drawPicture()
    with zero Python per-element overhead on every repaint.

    Rebuilt only when level fingerprint changes (new period boundary, level
    touched). Right-edge extension on candle-count change is cheap (<1ms).
    """

    def __init__(self, ax_viewbox):
        self.vb = ax_viewbox

        self._line_item = _PictureItem()
        self._line_item.setZValue(Z_LEVEL_LINE)
        self.vb.addItem(self._line_item, ignoreBounds=True)

        self._label_item = _PictureItem()
        self._label_item.setZValue(Z_LEVEL_LABEL)
        self.vb.addItem(self._label_item, ignoreBounds=True)

        self._last_fp: Optional[int] = None
        self._active_groups: Set[str] = set()
        # Kept for external API compat (layout.py checks _curves)
        self._curves: Dict[str, Any] = {}
        self._labels: Dict[str, Any] = {}

        # Stored for right-edge extension
        self._last_levels: List[Dict[str, Any]] = []

    def update_levels(
        self,
        levels: List[Dict[str, Any]],
        candle_ns: np.ndarray,
        n_candles: int,
    ):
        fp = hash(tuple(
            (lv["price"], lv["x_start"], lv.get("x_stop", 0), lv["group"])
            for lv in levels
        ))

        if fp == self._last_fp:
            return

        self._last_fp = fp
        self._last_levels = levels
        self._active_groups = set(lv["group"] for lv in levels)
        self._curves = {g: True for g in self._active_groups}
        self._labels = {g: True for g in self._active_groups}

        self._rebuild_pictures(levels)

    def _rebuild_pictures(self, levels: List[Dict[str, Any]]):
        # ── Line picture ──────────────────────────────────────────────
        line_pic = QPicture()
        lp = QPainter(line_pic)

        # Group by pen to minimise pen switches
        by_pen: Dict[tuple, List[Dict]] = defaultdict(list)
        for lv in levels:
            pk = (lv["color"], lv.get("style", "solid"))
            by_pen[pk].append(lv)

        for (color, style), grp in by_pen.items():
            pen = pg.mkPen(color=color, width=1, style=_pg_line_style(style))
            dp = _CUSTOM_DASH_PATTERNS.get((style or "").lower())
            if dp:
                pen.setDashPattern(dp)
            lp.setPen(pen)
            for lv in grp:
                lp.drawLine(
                    QPointF(lv["x_start"], lv["price"]),
                    QPointF(lv["x_stop"],  lv["price"]),
                )
        lp.end()
        self._line_item.set_picture(line_pic)

        # ── Label picture ─────────────────────────────────────────────
        label_pic = QPicture()
        tp = QPainter(label_pic)
        font = QFont("Segoe UI", 8)
        tp.setFont(font)

        label_by_group: Dict[str, List[Dict]] = defaultdict(list)
        for lv in levels:
            if lv.get("label_text"):
                label_by_group[lv["group"]].append(lv)

        for grp_lvs in label_by_group.values():
            shown = grp_lvs[-5:]
            for lv in shown:
                tp.setPen(pg.mkPen(lv["color"]))
                tp.drawText(QPointF(lv["x_stop"] + 1, lv["price"]), lv["label_text"])
        tp.end()
        self._label_item.set_picture(label_pic)

    def cleanup_stale(self):
        pass  # Single QPicture covers everything — no per-group items to remove

    def clear_all(self):
        empty = QPicture()
        self._line_item.set_picture(empty)
        self._label_item.set_picture(empty)
        self._last_fp = None
        self._active_groups.clear()
        self._curves.clear()
        self._labels.clear()
        self._last_levels = []


def prepare_level_data(
    df: pd.DataFrame,
    lspec: Dict[str, Any],
    params: Dict[str, Any],
    candle_ns: np.ndarray,
    n_candles: int,
) -> List[Dict[str, Any]]:
    """
    Convert a DataFrame of level rows + level_render spec into
    a flat list of dicts ready for BatchedLevelRenderer.update_levels().
    """
    from common.indicators import get_level_style_for_timeframe

    show_touched = params.get("show_touched", False)
    if df is None or df.empty or n_candles == 0:
        return []

    df = df.copy()
    if "ts" in df.columns:
        df["ts"] = pd.to_datetime(df["ts"], utc=True).dt.tz_localize(None)
    if "value" not in df.columns:
        return []

    # Touch detection
    touched = pd.Series(False, index=df.index)
    if "first_touch_ts" in df.columns:
        touched = df["first_touch_ts"].apply(
            lambda v: v is not None and not pd.isna(v) and float(v) > 0
        )
    df["_touched"] = touched
    if not show_touched:
        df = df[~df["_touched"]]
    if df.empty:
        return []

    def _ts_to_row(ts_val):
        idx = int(np.searchsorted(candle_ns, pd.Timestamp(ts_val).value, side="right")) - 1
        return float(max(0, min(idx, n_candles - 1)))

    last_row = float(n_candles - 1)
    tc = lspec.get("timeframe_column", "pivot_kind")

    levels = []
    for _, row in df.iterrows():
        price = float(row["value"])
        is_touched = bool(row.get("_touched", False))
        tf = str(row.get(tc, "D")) if tc in row.index else "D"

        sty = get_level_style_for_timeframe(lspec, tf, is_touched=is_touched)
        x_start = _ts_to_row(row["ts"]) if "ts" in row.index else 0.0
        x_stop = last_row

        if is_touched and "first_touch_ts" in row.index:
            ft = row["first_touch_ts"]
            if ft and not pd.isna(ft) and float(ft) > 0:
                ft_ts = pd.Timestamp(float(ft), unit="ms")
                if ft_ts.tzinfo is not None:
                    ft_ts = ft_ts.tz_localize(None)
                x_stop = _ts_to_row(ft_ts)

        # Explicit ray end (ns since epoch) — bounds the segment regardless of
        # touch state. Used by daily-profile levels to span only their day.
        if "x_stop_ts" in row.index:
            xs = row["x_stop_ts"]
            if xs is not None and not pd.isna(xs) and float(xs) > 0:
                x_stop = _ts_to_row(pd.Timestamp(float(xs)))

        if x_stop <= x_start:
            continue

        group = f"{tf}_{'T' if is_touched else 'U'}_{sty['color']}"
        short = sty.get("short_label", tf.upper())

        levels.append({
            "price": price,
            "x_start": x_start,
            "x_stop": x_stop,
            "color": sty["color"],
            "width": sty["width"],
            "style": sty.get("style", "solid"),
            "group": group,
            "label_text": f"{short} {price:,.0f}",
        })

    return levels
