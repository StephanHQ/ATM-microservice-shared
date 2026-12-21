# CVD divergence in finplot (range_sfp) — investigation + fix plan

## Problem

In the finplot `range_sfp_1m` profile, the yellow **divergence triangles only ever show OI
divergences, never CVD**. range_trading trades on CVD divergence (`div_sources = ["cvd","oi"]`,
entry labels like `sfp_bot+tent_bull_div_cvd`), so CVD should be visible.

Root cause (verified): **there is no CVD time-series available to finplot for a backtest of
the 1m bars.** It is a data-pipeline gap, not a finplot logic bug.

## What was verified (2026-06-17)

- finplot's CVD comes from the **catalog** via
  [`common/data.py _load_cvd_obv_column`](services/finplot_service/common/data.py) →
  `_catalog.read_custom_data("CvdObvSnapshot", symbol, t0, t1, columns=["interval_ms", "cvd"])`,
  then filters `df["interval_ms"] == interval_ms` (60000 for "1m").
- For the backtest window (2024-08-01 → 14):
  - `load_cvd_series("BTCUSD","1m",…)` → **0 rows**.
  - `read_custom_data("CvdObvSnapshot",…)` raw (no interval filter) → **0 rows**, even scanned
    over **2019–2026** → 0 rows.
  - `load_open_interest(…)` → **3744 rows** (so OI works; OI is not a `custom/` type).
- Catalog `custom/` dir on disk (`/Volumes/ATM_project/nautilus_catalog/data/custom/`) contains
  **only `MarketProfileSnapshot`** — no `CvdObvSnapshot` directory at all.
- `grep CvdObvSnapshot` across repo source: appears **only** in finplot's reader
  (`common/data.py`). Nothing writes it to the catalog.
- The `historical_aggregator` ([main.rs](services/nautilus_service/src/historical_aggregator/main.rs),
  `profile.rs`, `session.rs`) produces **only** market-profile + session data — **no CVD/OBV**.
- CVD exists only as a **live redis stream** from the `cvd_obv` actor
  ([actors/cvd_obv.rs](services/nautilus_service/src/actors/cvd_obv.rs),
  `actors/fsm/cvd_obv.rs`), published via `RedisMsg::CvdObv` in
  [redis_publisher.rs](services/nautilus_service/src/redis_publisher.rs) to
  `cvd_obv:{iid}:{interval_ms}ms`. The existing stream holds **current live data (ts 2026-06)**,
  NOT the backtest period.
- The 1m bar stream `bar:BTCUSD-INVERSE.BYBIT:1-MINUTE` payload is **OHLCV only**
  (`ts_ms, open, high, low, close, volume`) — no `cum_delta`/`cvd`. (The TR-bar stream
  `trendreversal:*` DOES carry `cum_delta`/`obv`, but range_sfp uses 1m time bars.)
- range_trading's bars ARE CVD-enriched in-engine (`[bar_strategy] with_tick_enrichment = true`
  in `config/backtest_range_sfp_sanity.toml`), so the engine HAS per-bar CVD — it's just never
  exposed to finplot.

## Key insight for the fix

finplot's divergence renderer already handles CVD-from-candles:
[`layout.py _refresh_divergence_only`](services/finplot_service/src/layout.py) builds its
indicator dict with `if "cum_delta" in candles.columns: indicators["CVD"] = …` **before**
falling back to the (missing) catalog pane. So **if the 1m `bar:` stream carried a `cum_delta`
(and `obv`) column, CVD divergence would work with little/no finplot change.**

## Recommended approach — publish per-bar CVD from the backtest (Option 1)

Expose the engine's enriched CVD on the 1m bar stream (or a parallel stream) so finplot reads it.

### Investigation steps (do first, in the new chat)
1. **Does the backtest already publish a `cvd_obv` stream for the backtest period?** Check
   whether `backtest_runner` runs the `cvd_obv` actor. Inspect:
   `redis-cli`/python: `XRANGE cvd_obv:BTCUSD-INVERSE.BYBIT:60000ms` first entry ts — is it
   2024-08 or 2026-06? (Earlier it was 2026-06 = live only.) Grep `backtest_runner.rs` for
   `cvd_obv` / `CvdObv` actor registration.
2. **Where does range_trading's per-bar CVD live?** Trace `with_tick_enrichment` in
   [bar_strategy.rs](services/nautilus_service/src/strategies/bar_strategy.rs) — find the bar
   struct field holding cum_delta/cvd and confirm it's available at publish time.
3. **Who publishes the `bar:` stream?** The `[[actors.bar_publisher]]` actor (see `node.toml`)
   vs the bar_strategy. Determine the cleanest emit point that has the enriched CVD. The
   bar_publisher likely emits plain engine-aggregated OHLCV (no enrichment), so the enriched
   value may only exist inside bar_strategy.

### Implementation (after investigation)
- **Rust:** extend the published bar payload (or add a `cvd_obv` backtest stream) with
  `cum_delta` + `obv` per 1m bar:
  - `RedisMsg::Bar` in [redis_publisher.rs](services/nautilus_service/src/redis_publisher.rs)
    gains optional `cum_delta`/`obv` fields (XADD them), **or** add a `RedisMsg::CvdObv` emit
    per bar from `bar_strategy.rs` keyed to backtest timestamps.
  - Emit from wherever the enriched bar is available (likely `bar_strategy.rs`).
  - Mind the existing stream-clearing in `backtest_runner.rs` (clears `bar:`/`signal:`/`zone:`
    on `--no-resume`) — add the new stream to the clear set if a separate stream is used.
- **finplot:**
  - If `cum_delta` is added to the `bar:` payload → update
    [`common/redis_streams.py`](services/finplot_service/common/redis_streams.py) `_BAR_COLS` /
    `bar_df` to parse it; then `_refresh_divergence_only` picks up CVD automatically.
  - If a backtest `cvd_obv` redis stream is used instead → point the CVD pane loader at redis
    for backtest (today it only reads the catalog).

### Alternative (Option 2) — aggregator writes `CvdObvSnapshot`
Add CVD/OBV snapshot generation to `historical_aggregator` so the catalog gains
`CvdObvSnapshot` for the period. Bigger (offline precompute over 6.5y, new custom-data writer),
but makes CVD available to finplot the same way OI is, for any backtest. Only worth it if CVD
is wanted catalog-wide, not just for ad-hoc backtests.

## Verification (either option)
1. `load_cvd_series`/the chosen reader returns non-zero rows for 2024-08.
2. Relaunch: `scripts/bt/view.sh range_sfp_1m --no-backtest` (or rerun the backtest if the
   publish path requires it).
3. Yellow triangles now show **CVD** divergences (labels like `1/3/10% cvd,oi`), confirmed
   against entry signals labeled `…div_cvd`. **User eyeballs.**

## Context: finplot-side work already completed (do NOT redo)
- **Divergence pivot-pairing bug fixed** in
  [`fib_zigzag.py compute_divergence_pivots`](services/finplot_service/src/fib_zigzag.py): now
  compares each pivot to the **immediately preceding** same-type pivot (`last_h`/`last_l`),
  not the two-back `prev_*` (which skipped the adjacent pivot and dropped the first pair).
- **Multi-scale labels**: `compute_divergence_pivots_multi` now **aggregates** per
  `(bar_idx, side)` — shows all zigzag scales (`deviation_pcts`, e.g. "1/3/10") + unioned
  channels; label rendered as `1/3/10% cvd,oi` in `_refresh_divergence_only`. (`_fmt_dev` helper.)
- These mean the divergence math + display are correct; **only the CVD data source is missing.**

## Profile state (range_sfp_1m, strategy_profiles.toml)
`fib_zigzag=false`, `divergence=true`, `zigzag_dev=1.0`, `range_lines=false`,
`confirmed_range_lines=true`, `sweep_first_touch=true`, `zones=false`,
`user_indicators=[cvd, open_interest]` (the cvd pane is currently empty — see above).
