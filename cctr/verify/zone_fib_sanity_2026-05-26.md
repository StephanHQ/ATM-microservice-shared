# Zone-Fib Verifier — backtest_zone_fib_sanity

**Snapshot dir**: `/tmp/finplot_verify_zone_fib_sanity/`
**Config**: `/Users/harasims/Documents/GitHub/ATM-microservice/services/nautilus_service/config/backtest_zone_fib_sanity.toml`
- Date range: 2024-08-01 → 2024-08-14 (BTCUSD-INVERSE.BYBIT)
- TR-bar params: tick_trend=44, tick_reversal=26 (`cctr_zone_fib_tr44x26`)
- Strategy label expected by exporter: `cctr_zone_fib_tr44x26`
**Date**: 2026-05-26

## Overall verdict: **fail**

7 of 8 snapshots have an empty price pane — no candles, no signal markers, no zones are drawn — so the run is not auditable. This is a snapshot-exporter / chart-config bug, not a strategy bug, but it blocks any pre-backtest visual audit.

## Per-snapshot findings

| Snapshot | Zones | Signals | Trades | Notes |
|---|---|---|---|---|
| snap_00_20240801T000024.png | ✗ fail | ⚠ uncertain | n/a | Candles render but the y-axis is enormous (~49 000–65 000) so the entire price action is a thin sliver at the very top of the pane. I can make out 1 down-triangle (short signal) and 2 small green dot markers but cannot judge whether they sit on TR-bar reversal wicks. No zones visible. |
| snap_01_20240802T203423.png | ✗ fail | ✗ fail | n/a | Price pane is **completely empty**. Only the y-axis ticks (63 700–64 800) and the volume pane render. No candles, no signal markers, no zones. |
| snap_02_20240804T170925.png | ✗ fail | ✗ fail | n/a | Price pane completely empty (y-axis 61 000–63 200). Volume pane fine. |
| snap_03_20240806T134254.png | ✗ fail | ✗ fail | n/a | Price pane completely empty (y-axis 57 100–59 800). Volume pane fine. |
| snap_04_20240808T101818.png | ✗ fail | ✗ fail | n/a | Price pane completely empty (y-axis 54 500–56 600). Volume pane fine. |
| snap_05_20240810T065146.png | ✗ fail | ✗ fail | n/a | Price pane completely empty (y-axis 56 700–58 400). Volume pane fine. |
| snap_06_20240812T032616.png | ✗ fail | ✗ fail | n/a | Price pane completely empty (y-axis 60 300–61 400). Volume pane fine. |
| snap_07_20240813T235831.png | ✗ fail | ✗ fail | n/a | Price pane completely empty (y-axis 57 500–59 000). Volume pane fine. |

Density check is not meaningful: only one snapshot showed any markers at all (3 markers total in snap_00), and we cannot tell whether that reflects a true low signal-density window or whether the other 7 windows had signals that simply did not get drawn.

## What I checked

- Zones anchored to structure (zone-fib spec) — could not assess; no zones rendered in any snapshot.
- Signal markers at TR-bar reversal points — could not assess except in snap_00, where the price sliver is too compressed to tell.
- Trade markers align with signal-bar+1 rule — expected absent (pre-backtest run, no trade CSVs).
- Signal density sanity — not meaningful given the rendering failure.

## Likely root causes (for the user / a finplot-fixer)

The pattern — y-axis labels render, volume pane renders, **but no candles** in 7/8 snapshots, and in the one that does render, the y-axis is comically wide — strongly suggests one of:

1. **The exporter is auto-scaling the y-axis to an artifact** (e.g., a single bad bar at a stale ~50 000 low, or an uninitialised default range), which collapses the real price action down to a 1-pixel-tall band. In snap_00 you can see this happening (range 49 000–65 000 for a ~500-USD spread). In snap_01–07 the y-axis range is in the correct ballpark for the window's price, but candles still do not render — suggesting the candle series itself is empty for those windows.
2. **The TR-bar candle source `trendreversal` is returning data only for the 2024-08-01 window and empty arrays after that.** The `_state.json` confirms `candle_source: trendreversal`, `interval: 44x26`. If the TR-bar cache for this label was only warmed for the first sub-window during the snapshot run, later snapshots would draw nothing.
3. **Per-snapshot lookback / window slicing bug** in the exporter — e.g., the price-series Redis range query uses the wrong window edges so the slice is empty.

This is consistent with the snapshot exporter's behaviour described in the verifier brief: it pulls candles from Redis streams and renders. If the stream's `trendreversal` data for `BTCUSD@44x26` was only populated for the first ~2 hours of the date range when the exporter ran, the symptom would be exactly this.

## Known gaps (NOT verifier findings)

- **Level overlays (NPOC, UO, SP, VWAP, dOpen, pdVAH, pdVAL) are NOT rendered** by the current snapshot exporter — they come from `IndicatorWorker` + MySQL which the exporter does not run. Absence of level lines is expected, not a bug.
- **Trade brackets are NOT expected** in this run — this is a pre-backtest audit, no `exports/*.csv` for this label exists yet, so `n/a` in the Trades column is the correct outcome, not a finding.

## Recommendation

**Do not backtest yet.**

Fix the snapshot rendering first — without visible candles, signal markers, and zones in at least 6 of the 8 windows we cannot perform the pre-backtest visual audit this verifier exists to do. Suggested next steps for the user:

1. Verify the TR-bar candle stream `BTCUSD@44x26` has data for the **entire** 2024-08-01 → 2024-08-14 range in Redis before re-exporting (e.g., `XLEN` on the candle stream + spot-check by timestamp).
2. Check the exporter's y-axis auto-scale logic for snap_00 specifically — the 49 000–65 000 range over a window where BTC moved ~500 USD is wrong by ~30x and looks like a stale-data or default-range bug.
3. After fixing, re-run the exporter:
   `cd services/finplot_service && .venv/bin/python src/app.py --export-snapshots ...`
4. Re-invoke this verifier on the fresh snapshots.

Only after a clean pass (or at worst an `uncertain` with specific eyeball items) should the backtest be launched via `bt-orchestrator`.
