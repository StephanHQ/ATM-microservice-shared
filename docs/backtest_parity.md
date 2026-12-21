# Backtest / Live Parity

This document catalogues every known divergence between the backtest path
(`backtest_runner.rs` + `BacktestEngine`) and the live trading path
(`nautilus_service` running against a real exchange).

---

## Fixed divergences

### 1 — OMS type mismatch

**What was wrong:** `OmsType::Hedging` was hardcoded in `backtest_runner.rs`.
Bybit's live inverse-perp account uses netting; in hedging mode every
round-trip opens a separate position record, so `positions_closed()` and
`total_positions` count differ from live.

**What changed:**

- `BacktestSimCfg` gained an `oms_type: String` field (default `"hedging"`).
- `backtest.toml` `[backtest]` section now has `oms_type = "hedging"`.
- At startup the string is matched to `OmsType::Netting` or `OmsType::Hedging`.

**Metric semantics per mode:**

| Mode | `positions_closed()` | per-trade P&L |
|------|----------------------|---------------|
| Hedging (default) | one record per round-trip | exact per position |
| Netting | net-position rolls only | requires aggregating consecutive fills by direction change |

**How to verify:** Run with `oms_type = "netting"` and confirm `total_positions`
differs from the hedging run for the same date range.

---

### 2 — Custom data warmup replay at chunk boundaries

**What was wrong:** `BacktestEngine::run(Some(cs_ns), ...)` was called with
`cs_ns` (chunk start nanoseconds) for the very first chunk. Any NPOC /
UntouchedOpen events loaded with `custom_start = None` (i.e. the full
historical backfill) were silently filtered out by the engine because their
`ts_event` preceded `cs_ns`. Strategies therefore started the first chunk with
no active market-profile levels.

**What changed:**

- `LoadedChunk` gained `run_start_ns: UnixNanos` and `warmup_count: usize`.
- For chunk 0, `run_start_ns = UnixNanos::from(0u64)` so the engine dispatches
  all loaded history before advancing to the first bar.
- A log line is emitted after chunk 0:

  ```
  warmup_state_replay: N historical events applied before first bar
  ```

**How to verify:** Run a backtest whose `start_date` is after the earliest
available data. The log line should appear and show `warmup_count > 0`.

---

### 3 — Latency model: JitterLatencyModel (log-normal jitter)

**What was wrong:** `StaticLatencyModel` added identical latency to every order,
producing unrealistically smooth fill timing. Real Bybit latency has a
log-normal tail with P99 around 200 ms during high-volatility periods.

**What changed:**

- `LatencyCfg` gained `jitter_mu`, `jitter_sigma`, `jitter_seed`.
- A new `JitterLatencyModel` struct implements the `LatencyModel` trait.
  Uses Box-Muller transform with `RefCell<StdRng>` for interior mutability.
  Formula: `latency_ms = exp(mu + sigma × N(0,1))`.
- `build_latency_model()` handles `model = "jitter"`.
- Default params: `mu = 3.9` (≈ 49 ms median), `sigma = 0.6` (P99 ≈ 200 ms).

**How to verify:** Run with `latency.model = "jitter"` and two runs with the
same `jitter_seed` — fill timestamps should be identical. Omit `jitter_seed`
for non-deterministic behaviour.

---

### 4 — Slippage 2/3-tick config mismatch

**What was wrong:** `SlippageCfg` contained `prob_2_tick` and `prob_3_tick`
fields that appeared in analytics (`avg_slippage_ticks = p1 + 2p2 + 3p3`), but
`ProbabilisticFillModel` only performs binary 0/1-tick slippage via
`is_slipped()`. The 2/3-tick buckets never fired, inflating
`cumulative_slippage_btc` by ≈ 73% (0.52 ticks estimated vs 0.30 actual max).

**What changed:**

- Removed `prob_2_tick` and `prob_3_tick` from `SlippageCfg` and `backtest.toml`.
- Analytics formula simplified: `avg_slippage_ticks = prob_1_tick`.
- Added a `"three_tier"` model option that uses `ThreeTierFillModel`
  (50 contracts at best, 30 at +1 tick, 20 at +2 ticks):
  `avg_slippage_ticks = (0×50 + 1×30 + 2×20) / 100 = 0.70`.

**How to verify:** Regression test `smoke_slippage_analytics_prob_only_counts_1tick`
asserts the corrected ratio (0.30 / 0.52 ≈ 0.577) matches exactly.

---

### 5 — Per-trade size effect on slippage

**What was wrong:** `prob_slippage` was static regardless of order notional.
A 1 M-contract order received the same fill probability as a 100-contract order.

**What changed:**

- `BacktestSimCfg` gained `size_slippage_factor_per_100k: f64` (default `0.5`).
- `build_fill_model()` receives `trade_qty` and `size_factor`.
- For `"probabilistic"`:

  ```
  notional_usd  = trade_qty × 1.0   (BTCUSD-INVERSE: 1 contract = $1 face)
  extra_prob    = (notional_usd / 100_000) × size_factor
  effective_p1  = clamp(base_p1 + extra_prob, 0, 1)
  ```

At the default `trade_size = 100` ($100 notional) the extra probability is
≈ 0.0005 — negligible but structurally correct for large-size parameter sweeps.

---

### 6 — Liquidation simulation

**What was wrong:** The backtest never liquidated positions even when cumulative
loss exceeded the maintenance margin, producing unrealistically large drawdowns
that cannot occur on a real exchange.

**What changed:**

- New actor `LiquidationGuardActor` in `src/actors/liquidation_guard.rs`.
  Pattern: `StrategyCore` + `nautilus_strategy!` macro + `DataActor`.
- Subscribes to `TradeTick` for the instrument; on each tick computes:

  ```
  equity_btc = initial_balance_btc + Σ unrealized_pnl_btc
  maintenance_req_btc = maintenance_margin_pct × Σ (qty / mark_price)
  ```

  Calls `close_all_positions()` when `equity_btc < maintenance_req_btc`.

- Inverse-perp PnL formula used:
  - Long:  `upnl = qty × (1/entry − 1/mark)`
  - Short: `upnl = qty × (1/mark − 1/entry)`

- `BacktestStats` gained a `liquidations: u64` field printed in the run summary.
- `backtest.toml` `[backtest]` section controls `maintenance_margin_pct` (default
  `0.005` = 0.5 %, matching Bybit BTCUSD-INVERSE cross-margin) and
  `liq_buffer_ticks` (default `1.0`).

---

## Regression smoke tests

`services/nautilus_service/tests/parity_smoke.rs` — runs in `cargo test`, no
catalog or Redis required.

| Test | What it checks |
|------|---------------|
| `smoke_engine_runs_without_errors` | 500 synthetic ticks processed; iterations == tick count |
| `smoke_fill_model_is_deterministic` | Identical seed → identical `total_events` and `total_orders` across two runs |
| `smoke_slippage_analytics_prob_only_counts_1tick` | New slippage formula is lower and in the correct ratio (0.30/0.52) vs old |
| `smoke_three_tier_avg_slippage_constant` | `(0×50 + 1×30 + 2×20)/100 == 0.70` |
| `smoke_atomic_counter_shared_safely` | `Arc<AtomicU64>` increments from two threads sum correctly |

---

## Remaining known divergences

These divergences are intentionally kept. Each has a rationale; they are tracked
here so they are not mistakenly "fixed" in ways that introduce new problems.

| Divergence | Rationale for keeping |
|---|---|
| **Tick fanout code path** | Live: `TickFanoutActor` parses `TradeTick` once and distributes via a `ParsedTick` watch channel. Backtest: engine dispatches `TradeTick` directly; strategy takes the `parse_inline` path. Registering `TickFanoutActor` in backtest creates a re-entrancy problem (engine is single-threaded; the watch channel would never be polled from inside `on_data()`). The inline parse path is functionally identical; only per-tick allocation savings are absent. |
| **Mark price source** | Backtest uses the most recent `TradeTick.price` as a mark-price proxy. Live uses the exchange's dedicated mark-price WebSocket subscription, which can differ from last trade price during periods of thin liquidity. |
| **Risk engine bypassed** | `bypass: true` in backtest `RiskEngineConfig` skips all pre-trade risk checks. Live always passes through the full risk engine. Keeping bypass avoids mis-firing rate-limit or notional-cap checks against synthetic data. |
| **Funding rate timing** | Backtest uses catalog events at exact 8-hour UTC boundaries. Live uses the WebSocket `fundingInfo` subscription, which can arrive seconds before or after the canonical mark time. The difference in PnL attribution is sub-pip for the contract sizes used. |
| **OMS type default** | Default is `"hedging"` for clean per-round-trip P&L in analytics. Live Bybit accounts are netting. Set `oms_type = "netting"` in `backtest.toml` to run a live-parity check. |
| **Account balance initialisation** | `LiquidationGuardActor.initial_balance_btc` is hardcoded to `1.0` BTC (matching `starting_balances` in `SimulatedVenueConfig`). Live equity is read from the exchange account endpoint. If `starting_balances` changes, `initial_balance_btc` must be updated manually. |
