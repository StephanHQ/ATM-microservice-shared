"""
zone_plotting.py — Zone→Reaction→Fib state-machine overlay for cctr_zone_fib.

Consumes the long-format event DataFrame emitted by RedisLiveThread.redis_zones_ready
(rows: ts, zone_id, event, side, zone_price, level_desc, ts_armed, reaction_extreme,
fib_lo, fib_hi, zp_flags, outcome). Groups by zone_id to reconstruct each zone's
lifetime, then renders onto the price axis:

  • dashed horizontal line at zone_price from ts_armed → ts_terminated
      green   = consumed (entry fired here)
      red     = timeout / opposite_break / retest_limit
      yellow  = in-progress (no terminated event yet)
  • semi-transparent fib-pullback band [fib_lo, fib_hi] from ts_fib_entered → ts_terminated
      drawn only if the zone reached AwaitingSignal
  • small text label at (ts_armed, zone_price) showing  "{level_desc}  zp({zp_flags})"

Render pattern: one native pg.PlotCurveItem per zone (dashed cosmetic-pen
horizontal line) and one QGraphicsRectItem per fib band, plus a pool of
pg.TextItem labels reused across paint cycles. Cap scales with detail
mode (MAX_VISIBLE_ZONES_OVERVIEW vs MAX_VISIBLE_ZONES_DETAIL).

Why native pg items instead of a batched QPicture? On macOS Cocoa Qt the
QPicture-based GraphicsObject.set_picture() flow does not reliably trigger
a paint event after the initial frames — the picture content updates but
Qt never asks the item to repaint. Native PlotCurveItem / QGraphicsRectItem
handle their own bounding-rect invalidation correctly across pan/zoom.
"""
from __future__ import annotations
import os
from typing import Any, Dict, List, Optional, Tuple

import numpy as np
import pandas as pd
import pyqtgraph as pg
from PyQt6.QtCore import Qt, QRectF, QTimer
from PyQt6.QtGui import QColor, QPen, QBrush

# Emergency kill switch — set FINPLOT_DISABLE_ZONES=1 to skip zone rendering
# entirely. Used for performance bisection: if disabling zones eliminates
# observed chart lag, the zone overlay is the cause.
_DISABLED = bool(int(os.environ.get("FINPLOT_DISABLE_ZONES", "0") or "0"))

# ── Colors ───────────────────────────────────────────────────────────
ZONE_CONSUMED_COLOR  = "#26d07c"   # green — zone became a trade
ZONE_FAILED_COLOR    = "#ef4a4a"   # red   — timeout / opposite_break / retest_limit
ZONE_INPROGRESS_COLOR = "#f0b000"  # amber — zone is still alive in the strategy
FIB_BAND_FILL         = QColor(0x40, 0xb0, 0xff, 60)   # translucent blue interior (fib_lo–fib_hi)
FIB_BAND_EDGE         = QColor(0x60, 0xc0, 0xff, 220)  # bright blue edges (fib_lo/fib_hi)
ANCHOR_SPAN_FILL      = QColor(0x80, 0x80, 0x80, 12)   # very faint grey — 0 %→100 % bracket
REACTION_EXTREME_COLOR = QColor(0xb0, 0xb0, 0xb0, 200) # grey dotted — where the move topped/bottomed (100 % anchor)

# Zoom-dependent detail. When the visible candle range is wider than
# DETAIL_VIEWPORT_CANDLES, we render only the basic zone line + fib band
# (fast overview). When zoomed in tighter, we add the anchor-span bracket,
# explicit fib edge lines, reaction-extreme line, and price labels.
DETAIL_VIEWPORT_CANDLES = 4000

Z_ZONE_LINE  = 70  # above candles (Z=0), triangles (Z=60), band items
Z_FIB_BAND   = 45
Z_ZONE_LABEL = 60

# Caps scale with detail mode. Overview mode renders ~2 items per zone
# (one PlotCurveItem for the zone-price line + one band rect), so 2000
# zones ≈ 4000 graphics items — fine for pyqtgraph on this dataset.
# Detail mode adds anchor-span + fib edges + reaction line + zone-arm
# label ≈ 8-9 items per zone, so we cap tighter there.
MAX_VISIBLE_ZONES_OVERVIEW = 2000
MAX_VISIBLE_ZONES_DETAIL   = 200
# Max display width for in-progress (non-terminated) zones. In a completed
# backtest, "in_progress" means the zone outlived the window — capping prevents
# the fib boxes and lines from spanning the entire chart.
MAX_INPROGRESS_BOX_CANDLES = 2000


def _ts_series_to_x(ts_series: pd.Series, candle_ns: np.ndarray, n_candles: int) -> np.ndarray:
    """Map timestamp series → integer candle-index x coords (matches the chart's
    sequential-x internal model used by finplot's overlay primitives)."""
    try:
        ts = pd.to_datetime(ts_series, utc=True, errors="coerce")
        if ts.dt.tz is not None:
            ts = ts.dt.tz_localize(None)
        ns = ts.values.astype("datetime64[ns]").astype(np.int64)
    except Exception:
        return np.zeros(len(ts_series), dtype=np.float64)
    idx = np.searchsorted(candle_ns, ns, side="right") - 1
    return np.clip(idx, 0, max(n_candles - 1, 0)).astype(np.float64)


_reconstruct_cache: Dict[tuple, pd.DataFrame] = {}


def reconstruct_zones(events_df: pd.DataFrame) -> pd.DataFrame:
    """Pivot the long-format event stream into one row per zone.

    Cached on (row count, id of the events_df buffer) so repeated calls
    with the same payload are O(1). This is the largest pandas hot path
    in the chart's idle profile (~2200 zones × ~20 small-DataFrame ops
    each per call) — the profile showed ~38 % of CPU in GC + memory churn
    that traced back here."""
    if events_df.empty:
        return pd.DataFrame()
    cache_key = (len(events_df), id(events_df))
    cached = _reconstruct_cache.get(cache_key)
    if cached is not None:
        return cached
    # Cap cache size — the cache key uses id(), so a long-running process
    # would otherwise leak entries as old DataFrames are GC'd.
    if len(_reconstruct_cache) > 8:
        _reconstruct_cache.clear()

    rows: List[Dict[str, Any]] = []
    for zone_id, grp in events_df.sort_values("ts").groupby("zone_id", sort=False):
        advanced = grp[grp["event"] == "advanced"]
        fib       = grp[grp["event"] == "fib"]
        terminated = grp[grp["event"] == "terminated"]

        # We only emit advanced/fib/terminated for zones that reached AwaitingPullback,
        # so the lack of an `advanced` row is unexpected — skip defensively.
        if advanced.empty:
            continue
        adv = advanced.iloc[0]

        ts_armed         = adv["ts_armed"] if pd.notna(adv["ts_armed"]) else adv["ts"]
        ts_advanced      = adv["ts"]
        # If the zone re-tested, multiple "fib" rows exist. Use the LAST one before
        # termination — that's the fib window active when the zone was consumed or
        # expired, which is the one a chart-reader cares about.
        if not fib.empty:
            last_fib = fib.iloc[-1]
            ts_fib_entered = last_fib["ts"]
            fib_lo = float(last_fib["fib_lo"])
            fib_hi = float(last_fib["fib_hi"])
            fib_level = str(last_fib.get("fib_level", "")) if "fib_level" in last_fib.index else ""
        else:
            ts_fib_entered = pd.NaT
            fib_lo = 0.0
            fib_hi = 0.0
            fib_level = ""
        if not terminated.empty:
            ts_terminated = terminated.iloc[0]["ts"]
            outcome       = terminated.iloc[0]["outcome"]
            # The terminated row carries the most recent fib window — prefer it over
            # the last "fib" event if it's populated (happens e.g. on retest_limit
            # termination, where the fib window from the LAST signal-attempt is what
            # we want to show).
            t_fib_lo = float(terminated.iloc[0]["fib_lo"])
            t_fib_hi = float(terminated.iloc[0]["fib_hi"])
            if t_fib_lo > 0.0 and t_fib_hi > t_fib_lo:
                fib_lo, fib_hi = t_fib_lo, t_fib_hi
        else:
            ts_terminated = pd.NaT
            outcome       = "in_progress"

        rows.append({
            "zone_id":         int(zone_id),
            "ts_armed":        ts_armed,
            "ts_advanced":     ts_advanced,
            "ts_fib_entered":  ts_fib_entered,
            "ts_terminated":   ts_terminated,
            "outcome":         outcome,
            "side":            adv["side"],
            "zone_price":      float(adv["zone_price"]),
            "reaction_extreme": float(adv.get("reaction_extreme", 0.0)),
            "fib_lo":          float(fib_lo),
            "fib_hi":          float(fib_hi),
            "fib_level":       fib_level,
            "level_desc":      adv["level_desc"],
            "zp_flags":        adv["zp_flags"],
        })
    if not rows:
        return pd.DataFrame()
    result = pd.DataFrame(rows)
    _reconstruct_cache[cache_key] = result
    return result


class ZoneOverlayRenderer:
    """Renders armed-zone lifetimes onto the price axis viewbox.

    Usage:
        renderer = ZoneOverlayRenderer(price_ax_viewbox)
        # When redis_zones_ready emits and candle_history is up to date:
        renderer.update(zones_dict, candle_ns_array, n_candles, x_view_range)
    """
    def __init__(self, ax_viewbox):
        self.vb = ax_viewbox
        self._line_items: List[pg.PlotCurveItem] = []
        self._band_items: List["pg.QtWidgets.QGraphicsRectItem"] = []
        # Solid edge lines at fib_lo and fib_hi + dotted line at reaction_extreme.
        self._fib_edge_items: List[pg.PlotCurveItem] = []
        self._reaction_items: List[pg.PlotCurveItem] = []
        # Diagonal dashed line from (ts_armed, zone_price) to
        # (ts_advanced, reaction_extreme) — shows which two pivots define
        # the 0%–100% measurement span for the fib window.
        self._pivot_connector_items: List[pg.PlotCurveItem] = []
        # Anchor-span bracket: faint background from zone_price (0 %) to
        # reaction_extreme (100 %), so the fib_lo/fib_hi sub-range is read
        # in context of the full reversal move.
        self._anchor_span_items: List["pg.QtWidgets.QGraphicsRectItem"] = []
        # Price labels at the right edge of each fib boundary.
        self._fib_price_labels: List[pg.TextItem] = []
        self._labels: List[pg.TextItem] = []
        self._label_x: List[float] = []
        self._max_visible_labels: int = 60
        self._last_fp: Optional[tuple] = None
        # Debounce label-visibility updates: every sigXRangeChanged emission
        # during a pan would otherwise call setVisible on hundreds of items
        # per frame, causing a paint-invalidation storm that flickers the
        # zone line/band items. We collapse repeated emissions into one
        # update 80 ms after the pan settles.
        self._label_timer = QTimer()
        self._label_timer.setSingleShot(True)
        self._label_timer.setInterval(80)
        self._label_timer.timeout.connect(self._apply_label_visibility)
        # NOTE: a viewport-debounced rebuild used to live here. It tore down
        # and recreated all zone items whenever the chart's X-viewport
        # crossed a "detail mode" threshold — which fired on every zoom and
        # during the post-load tug-of-war between finplot's init_zoom and
        # our explicit setXRange. Visible disappear/reappear cycles followed.
        # Removed: zone items render once per data update and stay until the
        # data fingerprint changes.
        self._last_zones_by_label: Optional[Dict[str, pd.DataFrame]] = None
        self._last_candle_ns: Optional[np.ndarray] = None
        self._last_n_candles: int = 0
        # Per-zone signal markers exposed to layout for scatter rendering.
        self.signal_markers: Optional[pd.DataFrame] = None
        # Vestigial flag — caller-side back-compat. Always treated as True
        # in the render loop since detail-mode branching is gone.
        self._last_detailed: Optional[bool] = True
        try:
            self.vb.sigXRangeChanged.connect(self._on_xrange_changed)
        except Exception:
            pass

    def clear(self):
        self.signal_markers = None
        # Remove per-zone curve + rect items from the viewbox.
        for pool in (self._line_items, self._band_items,
                     self._fib_edge_items, self._reaction_items,
                     self._anchor_span_items,
                     self._fib_price_labels, self._pivot_connector_items,
                     self._labels):
            for item in pool:
                try: self.vb.removeItem(item)
                except Exception: pass
            pool.clear()

    def update(
        self,
        zones_by_label: Dict[str, pd.DataFrame],
        candle_ns: np.ndarray,
        n_candles: int,
        x_view_range: Optional[Tuple[float, float]] = None,
        highs: Optional[np.ndarray] = None,
        lows: Optional[np.ndarray] = None,
        first_touch: bool = False,
        hide_level_descs: Optional[set] = None,
    ) -> None:
        if _DISABLED:
            self.clear()
            return
        # Merge all stream-label dataframes — multiple stream keys for the same symbol
        # would be unusual but the rendering doesn't care which one a zone came from.
        if not zones_by_label or n_candles == 0:
            self.clear()
            return

        # Cache inputs so the viewport-change debounce can rebuild without
        # waiting for the next Redis poll.
        self._last_zones_by_label = zones_by_label
        self._last_candle_ns = candle_ns
        self._last_n_candles = n_candles

        all_events = pd.concat(list(zones_by_label.values()), ignore_index=True)
        # Cheap fingerprint of the payload — total event count + per-stream
        # event counts + n_candles. If unchanged, skip the rebuild entirely
        # (saves the brief empty-frame that causes pan-flicker).
        fp = (
            int(len(all_events)),
            tuple(int(len(df)) for df in zones_by_label.values()),
            int(n_candles),
        )
        if fp == self._last_fp:
            return
        self._last_fp = fp

        zones = reconstruct_zones(all_events)
        if zones.empty:
            self.clear()
            return

        # Hide specific sweep types (e.g. sweep_top) — drops both the zone line
        # and its SFP/zp markers, since signal_markers is built from `zones` below.
        if hide_level_descs:
            zones = zones[~zones["level_desc"].isin(hide_level_descs)]
            if zones.empty:
                self.clear()
                return

        # Compute x-coordinates once, vectorised.
        zones = zones.copy()
        zones["x_armed"] = _ts_series_to_x(zones["ts_armed"], candle_ns, n_candles)
        # If a zone has no terminated row yet, draw it up to the rightmost candle.
        ts_term_filled = zones["ts_terminated"].fillna(
            pd.Timestamp(int(candle_ns[-1]), unit="ns", tz="UTC")
        )
        zones["x_term"] = _ts_series_to_x(ts_term_filled, candle_ns, n_candles)
        zones["x_fib"]  = _ts_series_to_x(
            zones["ts_fib_entered"].fillna(ts_term_filled), candle_ns, n_candles,
        )
        zones["x_advanced"] = _ts_series_to_x(zones["ts_advanced"], candle_ns, n_candles)

        # Parse zp_flags into boolean columns used by layout scatter markers.
        zp_col = zones["zp_flags"].fillna("").astype(str)
        zones["has_sfp"]      = zp_col.str.contains("sfp",      regex=False)
        zones["has_abs"]      = zp_col.str.contains("abs",      regex=False)
        zones["has_wall"]     = zp_col.str.contains("wall",     regex=False)
        zones["has_bigdelta"] = zp_col.str.contains("bigdelta", regex=False)
        # Divergence on the sweep (range_trading: "div_cvd" / "div_oi" flags).
        zones["has_div"]      = zp_col.str.contains("div",      regex=False)
        self.signal_markers = zones[["x_armed", "zone_price", "side",
                                     "has_sfp", "has_abs", "has_wall",
                                     "has_bigdelta", "has_div"]].copy()

        # Viewport pre-filter — after the layout fit-view fix the X-axis is in
        # candle-index coords, so this is safe. Drop zones whose lifespan
        # doesn't intersect the visible range (with a small pad).
        viewport_width = float(n_candles)
        if x_view_range is not None:
            x_lo, x_hi = float(x_view_range[0]), float(x_view_range[1])
            if x_hi > x_lo:
                pad = max(20.0, (x_hi - x_lo) * 0.05)
                mask = (zones["x_term"] >= x_lo - pad) & (zones["x_armed"] <= x_hi + pad)
                if mask.any():
                    zones = zones[mask]
                viewport_width = max(1.0, x_hi - x_lo)

        # Render all annotation items (line + band + fib edges + reaction
        # extreme) for every zone unconditionally. Previously this was gated
        # on a viewport-width "detail mode" with a rebuild on every transition,
        # but pan/zoom across the threshold caused visible tear-down +
        # recreate of every zone item — exactly the "verschwinden nach einer
        # zeit" symptom. With a flat cap and uniform render, items are
        # created once and stay put.
        self._last_detailed = True  # vestigial; kept for back-compat callers
        detailed = True

        if len(zones) > MAX_VISIBLE_ZONES_OVERVIEW:
            zones = zones.tail(MAX_VISIBLE_ZONES_OVERVIEW)

        # Tear down old per-zone items (lines + bands + fib edges + reaction
        # extreme lines + per-fib price labels) before adding new ones.
        for pool in (self._line_items, self._band_items,
                     self._fib_edge_items, self._reaction_items,
                     self._anchor_span_items,
                     self._fib_price_labels, self._pivot_connector_items):
            for item in pool:
                try: self.vb.removeItem(item)
                except Exception: pass
            pool.clear()

        n_lines = 0
        try:
            for _, z in zones.iterrows():
                x_term_draw = float(z["x_term"])
                if z["outcome"] == "in_progress":
                    x_adv = float(z["x_advanced"])
                    cap_start = max(x_adv, float(z["x_fib"]))
                    x_term_draw = min(float(z["x_term"]), cap_start + MAX_INPROGRESS_BOX_CANDLES)

                # End the ray at first touch: stop where price next returns to the
                # swept level (so sweep rays aren't drawn to the right edge forever).
                if first_touch and highs is not None and lows is not None:
                    xa = int(z["x_armed"]); zp = float(z["zone_price"])
                    hi = int(min(x_term_draw, xa + MAX_INPROGRESS_BOX_CANDLES, len(highs) - 1))
                    for i in range(xa + 1, hi + 1):
                        if lows[i] <= zp <= highs[i]:
                            x_term_draw = float(i)
                            break

                color_hex = {
                    # cctr_zone_fib zone lifetimes
                    "consumed":       ZONE_CONSUMED_COLOR,
                    "timeout":        ZONE_FAILED_COLOR,
                    "opposite_break": ZONE_FAILED_COLOR,
                    "retest_limit":   ZONE_FAILED_COLOR,
                    # range_trading sweep census: did the sweep become a trade?
                    # "no_entry" covers both no-divergence sweeps and — since the
                    # Phase-2 hoist — sweeps the strategy saw while already in a
                    # position. Those were invisible before; they are the whole
                    # point of the census, so they must not read as "failed".
                    "entered":        ZONE_CONSUMED_COLOR,
                    "no_entry":       ZONE_INPROGRESS_COLOR,
                }.get(z["outcome"], ZONE_INPROGRESS_COLOR)

                pen = QPen(QColor(color_hex))
                pen.setWidthF(1.5)
                pen.setStyle(Qt.PenStyle.DashLine)
                pen.setCosmetic(True)
                line_item = pg.PlotCurveItem(
                    x=np.array([float(z["x_armed"]), x_term_draw], dtype=np.float64),
                    y=np.array([float(z["zone_price"]), float(z["zone_price"])], dtype=np.float64),
                    pen=pen, connect="all", skipFiniteCheck=True,
                )
                line_item.setZValue(Z_ZONE_LINE)
                self.vb.addItem(line_item, ignoreBounds=True)
                self._line_items.append(line_item)
                n_lines += 1
        except Exception as _ze:
            import traceback; traceback.print_exc()

        # Pooled TextItems for labels — anchor=(0,1) means text sits above the line.
        needed = len(zones)
        while len(self._labels) < needed:
            t = pg.TextItem(anchor=(0, 1), color="#cccccc")
            t.setZValue(Z_ZONE_LABEL)
            self.vb.addItem(t, ignoreBounds=True)
            self._labels.append(t)
        while len(self._labels) > needed:
            t = self._labels.pop()
            self.vb.removeItem(t)
        # Cache x positions for the visibility-cull pass.
        self._label_x = []
        for t, (_, z) in zip(self._labels, zones.iterrows()):
            fib_tag = f" fib:{z['fib_level']}" if z.get("fib_level") else ""
            txt = f"{z['level_desc']}{fib_tag}  zp({z['zp_flags']})" if z["zp_flags"] else f"{z['level_desc']}{fib_tag}"
            t.setText(txt)
            t.setPos(z["x_armed"], z["zone_price"])
            self._label_x.append(float(z["x_armed"]))
        # Initial visibility pass based on current viewport.
        self._apply_label_visibility()

    def _on_xrange_changed(self, *_):
        """Pan/zoom emits many sigXRangeChanged ticks per second. Only the
        label-visibility pass runs on these — full item tear-down is NEVER
        done in response to viewport changes (that caused the disappearing
        symptom). Items render once and stay until the data fingerprint
        changes."""
        self._label_timer.start()

    def _apply_label_visibility(self):
        """Show only labels whose x_armed is inside the current viewport;
        if more than _max_visible_labels are in view, show none (zone
        density is too high to read anyway). Keeps Qt repaints cheap by
        cutting paintEvent recipients to a manageable count."""
        if not self._labels:
            return
        try:
            x_lo, x_hi = self.vb.viewRange()[0]
        except Exception:
            return
        in_range = [(i, x) for i, x in enumerate(self._label_x) if x_lo <= x <= x_hi]
        if len(in_range) > self._max_visible_labels:
            for t in self._labels:
                if t.isVisible():
                    t.setVisible(False)
            return
        visible_idx = {i for i, _ in in_range}
        for i, t in enumerate(self._labels):
            want = i in visible_idx
            if t.isVisible() != want:
                t.setVisible(want)
