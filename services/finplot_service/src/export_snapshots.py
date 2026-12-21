"""
export_snapshots.py — headless PNG exporter for the finplot chart.

Drives the ChartWidget synchronously (bypasses the polling worker threads)
to render N evenly-spaced snapshots across a date range, then writes each
to disk via pyqtgraph.ImageExporter. Used by the zone-fib-verifier agent
to audit strategy behaviour before launching a backtest.

Invoked from app.py when --export-snapshots is on the command line:

  python src/app.py --export-snapshots \\
      --asset BTCUSD-INVERSE.BYBIT \\
      --interval 44x26 \\
      --date-from 2024-08-01 --date-to 2024-08-14 \\
      --n 8 --output-dir /tmp/snaps \\
      [--strategy cctr_zone_fib_tr44x26] \\
      [--bars-window 300] \\
      [--width 1920] [--height 1080]

We render via pyqtgraph's ImageExporter (scene -> QImage), which works in
QT_QPA_PLATFORM=offscreen without needing a real display.
"""

from __future__ import annotations

import argparse
import os
import sys
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import List, Optional, Tuple

import numpy as np
import pandas as pd

from PyQt6.QtCore import Qt, QRectF
from PyQt6.QtWidgets import QApplication
from PyQt6.QtGui import QImage, QPainter
import pyqtgraph as pg
from pyqtgraph.exporters import ImageExporter


# ──────────────────────────────────────────────────────────────────────
# CLI
# ──────────────────────────────────────────────────────────────────────

def parse_args(argv: List[str]) -> argparse.Namespace:
    p = argparse.ArgumentParser(prog="finplot-export-snapshots", add_help=True)
    p.add_argument("--export-snapshots", action="store_true",
                   help="enable headless snapshot export mode")
    p.add_argument("--asset", required=True,
                   help="e.g. BTCUSD-INVERSE.BYBIT — venue suffix is parsed off")
    p.add_argument("--interval", required=True,
                   help="TR-bar interval like 44x26 or time-bar like 1-MINUTE")
    p.add_argument("--date-from", required=True,
                   help="ISO date (YYYY-MM-DD or full ISO timestamp)")
    p.add_argument("--date-to", required=True,
                   help="ISO date (YYYY-MM-DD or full ISO timestamp)")
    p.add_argument("--n", type=int, default=8,
                   help="number of snapshots to export (default 8)")
    p.add_argument("--output-dir", required=True,
                   help="directory to write snap_<idx>_<ts>.png into")
    p.add_argument("--strategy", default=None,
                   help="strategy id to filter signals/trades by")
    p.add_argument("--bars-window", type=int, default=300,
                   help="approx. number of candles to show per snapshot (default 300)")
    p.add_argument("--width", type=int, default=1920)
    p.add_argument("--height", type=int, default=1080)
    p.add_argument("--warmup-seconds", type=float, default=3.0,
                   help="seconds to let the event loop spin before exporting")
    return p.parse_args(argv)


def _split_asset(asset: str) -> str:
    """Map '<symbol>-<product>.<venue>' to '<symbol>' which is what AppState expects.

    Also exports NAUTILUS_INSTRUMENT_ID so common/redis_streams.instrument_id()
    short-circuits and uses the exact id the user passed (defensive — in case
    the convention shifts).
    """
    os.environ["NAUTILUS_INSTRUMENT_ID"] = asset
    # The bare symbol is the part before the first '-' (or the whole string
    # if no dash — degenerate case).
    return asset.split("-", 1)[0]


def _parse_iso(s: str) -> datetime:
    # Accept YYYY-MM-DD and full ISO 8601.
    try:
        if len(s) == 10:
            return datetime.fromisoformat(s + "T00:00:00").replace(tzinfo=timezone.utc)
        dt = datetime.fromisoformat(s.replace("Z", "+00:00"))
        if dt.tzinfo is None:
            dt = dt.replace(tzinfo=timezone.utc)
        return dt
    except ValueError as e:
        raise SystemExit(f"export_snapshots: bad date '{s}': {e}")


# ──────────────────────────────────────────────────────────────────────
# Data load
# ──────────────────────────────────────────────────────────────────────

def _load_candles(symbol: str, interval: str) -> pd.DataFrame:
    """Synchronously pull all TR-bars (or time-bars) for the asset from Redis."""
    from common import redis_streams as rs

    tr = rs.parse_tr_interval(interval)
    if tr is not None:
        tt, trev = tr
        return rs.tr_bar_df(symbol, tt, trev)

    parsed = rs.parse_interval(interval)
    if parsed is None:
        raise SystemExit(f"export_snapshots: cannot parse interval '{interval}'")
    step, agg = parsed
    return rs.bar_df(symbol, step, agg)


def _load_signals(symbol: str) -> pd.DataFrame:
    from common import redis_streams as rs
    return rs.all_signals_df(symbol)


def _load_zones(symbol: str) -> dict:
    from common import redis_streams as rs
    out = {}
    for key in rs.list_zone_streams(symbol):
        try:
            parts = key.split(":")
            if len(parts) < 4:
                continue
            suffix, label = parts[2], parts[3]
            df = rs.zone_events_df(symbol, suffix, label=label, count=20_000)
            if not df.empty:
                out[f"{suffix}:{label}"] = df
        except Exception as e:
            print(f"[export_snapshots] zone fetch err {key}: {e}", file=sys.stderr)
    return out


# ──────────────────────────────────────────────────────────────────────
# Snapshot loop
# ──────────────────────────────────────────────────────────────────────

def _pump(app: QApplication, seconds: float) -> None:
    """Spin the Qt event loop for `seconds` to let painting/layout settle."""
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        app.processEvents()
        # Brief sleep to avoid pegging a core.
        time.sleep(0.01)


def _candle_index_for_ts(candle_ns: np.ndarray, ts_ns: int) -> int:
    if candle_ns is None or candle_ns.size == 0:
        return 0
    i = int(np.searchsorted(candle_ns, ts_ns, side="left"))
    return max(0, min(i, candle_ns.size - 1))


def _export_scene_png(ax, out_path: Path, width: int, height: int) -> int:
    """Render the GraphicsLayout's scene to a PNG via pyqtgraph's ImageExporter.

    Exports the full scene (price pane + volume + indicator panes) rather
    than a single PlotItem, so the user sees the same layout as the live UI.
    """
    scene = ax.scene()
    # Find the GraphicsLayout (parent of all PlotItems) to export the
    # composite, not just the price plot.
    layout_item = None
    try:
        for it in scene.items():
            # GraphicsLayoutWidget's central item is a GraphicsLayout.
            if isinstance(it, pg.GraphicsLayout):
                layout_item = it
                break
    except Exception:
        pass
    target = layout_item if layout_item is not None else ax

    exporter = ImageExporter(target)
    # Override default size — ImageExporter defaults to current widget size.
    exporter.parameters()['width']  = width
    exporter.parameters()['height'] = height
    exporter.parameters()['antialias'] = True
    ok = exporter.export(str(out_path))
    if not ok:
        return 0
    return out_path.stat().st_size if out_path.exists() else 0


def run(argv: List[str]) -> int:
    args = parse_args(argv)

    symbol = _split_asset(args.asset)
    d_from = _parse_iso(args.date_from)
    d_to   = _parse_iso(args.date_to)
    if d_to <= d_from:
        raise SystemExit("export_snapshots: --date-to must be after --date-from")

    out_dir = Path(args.output_dir).expanduser().resolve()
    out_dir.mkdir(parents=True, exist_ok=True)

    # Force offscreen rendering BEFORE QApplication is constructed.
    os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

    # Import here so the QT_QPA_PLATFORM env var is honoured.
    from state import AppState
    from layout import ChartWidget

    app = QApplication.instance() or QApplication(sys.argv[:1])

    # Build a minimal headless AppState. We avoid touching the persisted
    # state file so the user's normal session isn't disturbed.
    state = AppState()
    state.symbol = symbol
    state.candle_source = "trendreversal" if "x" in args.interval.lower() else "nautilus"
    state.interval = args.interval
    state.set_date_range(d_from.replace(tzinfo=None), d_to.replace(tzinfo=None))
    state.show_signals = True
    state.show_trades  = True
    state.show_tp_sl   = True
    state.show_volume  = True
    state.auto_refresh = False
    state.active_strategy = args.strategy
    state.charts_active = True

    print(f"[export_snapshots] asset={args.asset} symbol={symbol} interval={args.interval} "
          f"range=[{d_from.date()} .. {d_to.date()}] n={args.n}")

    candles = _load_candles(symbol, args.interval)
    if candles is None or candles.empty:
        raise SystemExit(
            f"export_snapshots: no candle data in Redis for symbol={symbol} "
            f"interval={args.interval}. Verify a backtest has been run.")
    print(f"[export_snapshots] loaded {len(candles)} bars "
          f"[{candles['ts'].min()} .. {candles['ts'].max()}]")

    signals = _load_signals(symbol)
    if not signals.empty and args.strategy and "strategy_id" in signals.columns:
        signals = signals[signals["strategy_id"] == args.strategy]
    print(f"[export_snapshots] loaded {len(signals)} signals "
          f"(strategy filter={args.strategy!r})")

    zones_map = _load_zones(symbol)
    print(f"[export_snapshots] loaded zones from {len(zones_map)} streams")

    # Build the chart widget. resize() to the requested image size so the
    # initial layout matches what we're going to export.
    chart = ChartWidget(state)
    chart.resize(args.width, args.height)
    chart.show()

    # Push candles synchronously through the same code path the
    # DataWorker uses. candles_changed=True forces a full redraw.
    chart.update_data({
        "candles":           candles,
        "candles_changed":   True,
        "signals":           pd.DataFrame(),
        "trades":            pd.DataFrame(),
        "completed_trades":  pd.DataFrame(),
        "summary":           pd.DataFrame(),
        "equity_curve":      pd.DataFrame(),
    })

    # Push live overlays.
    if not signals.empty:
        chart.update_redis_signals(signals)
    if zones_map:
        total_zone_events = sum(len(df) for df in zones_map.values())
        print(f"[export_snapshots] pushing zones_map: streams={len(zones_map)} "
              f"total_events={total_zone_events} n_candles={chart._n_candles}")
        # Store the zones on the chart so _refresh_zones can reach them.
        chart.update_redis_zones(zones_map)
        # WHY the explicit renderer.update() with x_view_range=None:
        # _refresh_zones() gets viewRange() from pyqtgraph, which may still
        # reflect finplot's init_zoom_periods=200 tail-window at this point
        # (the vb.state update from a prior setXRange may not be visible yet
        # because no event-loop tick has run). With the tail-window active,
        # the viewport filter silently drops all zones whose x_armed falls
        # before (n_candles - 200). Those zones never get graphics items, and
        # the fingerprint is then cached as "N zones in tail-window" — so all
        # subsequent per-snapshot _refresh_zones() calls are no-ops.
        # Fix: call renderer.update() directly with x_view_range=None so the
        # viewport filter is bypassed entirely. All zones get graphics items.
        # Per-snapshot setXRange() then determines which items are VISIBLE in
        # each exported image (Qt clips the scene to the viewport rect).
        zr = chart._zone_renderer
        if zr is not None and chart._candle_ns is not None and chart._n_candles > 0:
            zr._last_fp = None  # invalidate fingerprint to force a rebuild
            zr.update(
                chart._last_zones_map,
                candle_ns=chart._candle_ns,
                n_candles=chart._n_candles,
                x_view_range=None,  # no viewport filter — render ALL zones
            )
            print(f"[export_snapshots] zone renderer pools after full-range push: "
                  f"lines={len(zr._line_items)} bands={len(zr._band_items)} "
                  f"fib_edges={len(zr._fib_edge_items)} labels={len(zr._labels)}")
        else:
            print(f"[export_snapshots] zone renderer not ready: "
                  f"zr={'OK' if zr else 'NONE'} "
                  f"candle_ns={'OK' if chart._candle_ns is not None else 'NONE'} "
                  f"n_candles={chart._n_candles}",
                  file=sys.stderr)

    # Let Qt finalise the initial layout + the QTimer.singleShot(200,...)
    # deferred fit-view that _plot_candles schedules.
    _pump(app, args.warmup_seconds)

    if chart._candle_ns is None or chart._n_candles == 0:
        raise SystemExit(
            "export_snapshots: chart's candle index never populated — "
            "did update_data run? Check stderr for plot errors.")

    candle_ns = chart._candle_ns
    n_bars = chart._n_candles
    print(f"[export_snapshots] chart has {n_bars} candles "
          f"({candle_ns[0]} .. {candle_ns[-1]})")

    # Build the list of target timestamps. Linspace across requested range,
    # then clamp each to the actual candle-data range so we never request
    # a window outside what's loaded.
    target_ns = np.linspace(
        int(pd.Timestamp(d_from).value),
        int(pd.Timestamp(d_to).value),
        args.n,
    ).astype(np.int64)

    half = max(50, args.bars_window // 2)
    snapshots: List[Tuple[Path, int]] = []

    for i, t_ns in enumerate(target_ns):
        idx = _candle_index_for_ts(candle_ns, int(t_ns))
        lo = max(0, idx - half)
        hi = min(n_bars - 1, idx + half)
        if hi - lo < 20:
            # Window collapsed (out-of-range target) — fall back to a
            # symmetric window around the middle of the loaded data.
            print(f"[export_snapshots] snap {i}: target_ts={pd.Timestamp(t_ns)} "
                  f"falls outside candles; clamping to last loaded bar")
            hi = n_bars - 1
            lo = max(0, hi - 2 * half)

        # Compute the Y bounds from the visible OHLC slice directly.
        # enableAutoRange(YAxis) is unreliable here: the candle item's
        # boundingRect comes from its picture cache (which may cover the
        # whole dataset on first render), so auto-range can snap the Y to
        # the dataset-wide min/max instead of the visible window.
        y_lo = y_hi = None
        try:
            ohlc = chart._prepared_ohlcv
            if ohlc is not None and not ohlc.empty:
                lo_i = int(max(0, lo))
                hi_i = int(min(len(ohlc) - 1, hi))
                if hi_i >= lo_i:
                    sl = ohlc.iloc[lo_i:hi_i + 1]
                    if not sl.empty:
                        y_lo = float(sl['low'].min())
                        y_hi = float(sl['high'].max())
        except Exception:
            y_lo = y_hi = None

        try:
            chart.ax_price.vb.setXRange(float(lo), float(hi), padding=0.0)
            if y_lo is not None and y_hi is not None and y_hi > y_lo:
                pad = (y_hi - y_lo) * 0.05
                chart.ax_price.vb.setYRange(y_lo - pad, y_hi + pad, padding=0.0)
            else:
                chart.ax_price.vb.enableAutoRange(pg.ViewBox.YAxis, True)
        except Exception as e:
            print(f"[export_snapshots] snap {i}: setXRange failed: {e}",
                  file=sys.stderr)
            continue

        # The candle item caches its rendered QPicture and only regenerates
        # when the visible rect leaves the cache. After a programmatic
        # setXRange in offscreen mode the cache-invalidation path is racy —
        # force a regen by marking the item dirty and repainting now, so the
        # picture's geometry matches the new viewport before we export.
        try:
            cand_item = getattr(chart._lv_candles, 'item', None)
            if cand_item is not None:
                cand_item.dirty = True
                cand_item.repaint()
        except Exception:
            pass

        # Re-push trade markers + zones now that the x-range changed
        # (their viewport filters cache the prior range).
        if chart._trade_renderer is not None:
            try:
                chart._trade_renderer._last_pushed_range = None
                chart._trade_renderer._push_visible_markers()
            except Exception:
                pass
        try:
            chart._refresh_zones()
        except Exception:
            pass

        # Pump the event loop so the new viewport actually paints.
        _pump(app, 0.4)

        ts_iso = pd.Timestamp(candle_ns[idx]).strftime("%Y%m%dT%H%M%S")
        out_path = out_dir / f"snap_{i:02d}_{ts_iso}.png"
        size = _export_scene_png(
            chart.ax_price, out_path,
            width=args.width, height=args.height,
        )
        if size > 0:
            print(f"[export_snapshots] wrote {out_path}  ({size} bytes, "
                  f"bars [{lo}..{hi}], ts~{pd.Timestamp(candle_ns[idx])})")
            snapshots.append((out_path, size))
        else:
            print(f"[export_snapshots] FAILED to write {out_path}",
                  file=sys.stderr)

    chart.close()
    print(f"[export_snapshots] done — {len(snapshots)}/{args.n} snapshots written "
          f"to {out_dir}")
    return 0 if len(snapshots) == args.n else 1


if __name__ == "__main__":
    # Strip leading '--export-snapshots' if present so the rest of the
    # CLI parses cleanly.
    args = [a for a in sys.argv[1:] if a != "--export-snapshots"]
    sys.exit(run(args))
