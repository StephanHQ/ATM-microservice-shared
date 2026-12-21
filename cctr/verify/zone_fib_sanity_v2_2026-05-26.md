# Zone-Fib Verifier — backtest_zone_fib_sanity (v2, post-fix re-verification)

**Snapshot dir**: `/tmp/finplot_verify_zone_fib_sanity_v2/`
**Config**: `/Users/harasims/Documents/GitHub/ATM-microservice/services/nautilus_service/config/backtest_zone_fib_sanity.toml`
- Date range: 2024-08-01 → 2024-08-14 (BTCUSD-INVERSE.BYBIT)
- TR-bar params: tick_trend=44, tick_reversal=26 (`cctr_zone_fib_tr44x26`)
- Strategy label expected by exporter: `cctr_zone_fib_tr44x26`
**Date**: 2026-05-26

## Overall verdict: **uncertain**

TR-bar candle rendering is now fixed across all 8 snapshots (the v1 empty-pane bug is resolved); signals appear in 2 of 8 windows at plausible reversal wicks, but **zero zones are rendered in any snapshot**, which leaves the central zone-fib audit (whether zones anchor to structure) un-assessable for this run.

## Per-snapshot findings

| Snapshot | Zones | Signals | Trades | Notes |
|---|---|---|---|---|
| snap_00_20240801T000024.png | n/a | ✓ pass | n/a | TR bars render cleanly. One down-triangle (short signal) at ~64430 sits at the top of a swing-high rejection wick; two green dot markers below at ~64200/64240 look like TP/exit levels. Signal placement is consistent with a wick-fade short. No zones present in this window. |
| snap_01_20240802T203423.png | n/a | ✓ pass (no signals — quiet drift) | n/a | TR bars render. Window shows V-bottom and lower-high recovery — no signals, no zones. Looks like a window the strategy correctly stayed out of. |
| snap_02_20240804T170925.png | n/a | ✓ pass (no signals — trending) | n/a | TR bars render. Clean stair-step downtrend then base — no signals, no zones. Featureless directional move, plausibly no setup. |
| snap_03_20240806T134254.png | n/a | ✓ pass (no signals — recovery) | n/a | TR bars render. Range followed by uptrend breakout — no signals, no zones. |
| snap_04_20240808T101818.png | n/a | ✓ pass (no signals — chop) | n/a | TR bars render. Tight consolidation/chop with visible flat-print clusters — no signals, no zones. |
| snap_05_20240810T065146.png | n/a | ✓ pass | n/a | TR bars render. One down-triangle (short signal) at ~60400 just before a small dip, with two green dot markers below at ~60290/60370. Signal sits at a swing-high before reversal — placement is consistent with the wick-fade pattern, though the subsequent move recovered. |
| snap_06_20240812T032616.png | n/a | ✓ pass (no signals — range) | n/a | TR bars render. Ranging then sell-off — no signals, no zones. |
| snap_07_20240813T235831.png | n/a | ✓ pass (no signals — downtrend) | n/a | TR bars render. Top + downtrend + recovery — no signals, no zones. |

**Signal density**: 2 signals across 8 windows (~2000 TR bars total). This is the opposite of "high signal density" — if anything it's sparse for a 2-week sample. Not flagged as suspicious; could be expected for the zone-fib variant's tighter gating.

**Zones**: Zero zones drawn in any of the 8 snapshots. See "Zone-rendering gap" below.

## What I checked

- Zones anchored to structure (zone-fib spec) — **un-assessable**; no zones rendered.
- Signal markers at TR-bar reversal points — assessed where present (snap_00, snap_05); both signals sit at plausible swing-high rejection wicks for shorts, with TP-dot markers in the correct direction (below entry).
- Trade markers align with signal-bar+1 rule — n/a; pre-backtest run, no trade CSVs expected.
- Signal density sanity — not flagged; 2/2000 is sparse, not excessive.

## Zone-rendering gap (the reason this is `uncertain` not `confident-pass`)

The TR-bar fix worked — candles, volume, and signal markers now render correctly. But the **core thing this verifier exists to audit — whether zones form around structure correctly — is invisible in this run**. Two possible explanations, and the user needs to decide which before backtesting:

1. **No zones formed in this 2-week window.** Possible given the zone-fib variant's strict gates (`zigzag_threshold=5.0`, `reaction_zigzag_depth=30`, `zone_arm_timeout_bars=100`). If zigzag pivots of ≥$5 percent magnitude on the higher-zz didn't print in this window, no zones get armed. The sparseness of signals (2 in 8 windows) is at least consistent with "strategy is quiet here".
2. **Zone events exist in Redis but the exporter is not rendering them** — e.g., a missing subscription to the zone-event stream key, a mismatched strategy label, or a payload-shape mismatch between what the strategy emits and what the chart loader expects. The verifier brief explicitly lists "Zones (when zone events exist for the config's strategy label)" as something the exporter renders, so absence in 8/8 snapshots in a 2-week window deserves a quick check.

Recommended quick check (one-liner): `redis-cli XLEN cctr:zones:cctr_zone_fib_tr44x26` (or equivalent stream name for this strategy). If `XLEN` returns 0, explanation (1) is confirmed. If `XLEN > 0`, the exporter has a zone-rendering gap to investigate before this verifier can confirm zone correctness.

## Known gaps (NOT verifier findings)

- **Level overlays (NPOC, UO, SP, VWAP, dOpen, pdVAH, pdVAL) are NOT rendered** by the current snapshot exporter — they come from `IndicatorWorker` + MySQL which the exporter does not run. Absence of level lines is expected, not a bug.
- **Trade brackets are NOT expected** in this run — this is a pre-backtest audit, no `exports/*.csv` for `cctr_zone_fib_tr44x26` exists yet. `n/a` in the Trades column is the correct outcome, not a finding.

## What's clearly improved vs. v1

- TR-bar candles render in all 8 windows (v1: 7/8 empty price panes).
- Y-axis auto-scale is sensible in all 8 windows (v1: snap_00 had a ~30x compressed scale).
- Signal markers + TP dots draw correctly where signals exist (v1: only partially visible in 1 window, un-judgeable).
- Volume pane stable across all 8 windows.

## Recommendation

**User eyeball needed.**

Specifically:

1. Run `redis-cli XLEN` (or the appropriate command) on the zone-event stream for `cctr_zone_fib_tr44x26` to determine whether the zero-zones result is "strategy didn't form any" (acceptable, proceed) or "exporter isn't reading them" (must fix first).
2. If zones exist in Redis but aren't rendering: dispatch a finplot-fixer task to add/fix zone-overlay rendering before backtesting — that's the central thing this verifier was built to audit.
3. If zones genuinely didn't form in this window: consider widening to a 1-month sanity range (or relaxing one threshold experimentally per `experiments/hypotheses.md`) to verify the zone-fib state machine actually produces zones somewhere, before committing to a full backtest of a strategy whose central feature we've never seen on a chart.
4. Signal placement (snap_00, snap_05) looks correct on the wick-fade side — that part is not blocking. The risk being managed here is "zones are silently never forming and we backtest a degenerate strategy".

Do **not** auto-promote this to `bt-orchestrator` yet. After the zone-stream check (and any fix), re-run the exporter and re-invoke this verifier.
