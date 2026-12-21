---
paths:
  - "services/nautilus_service/**"
  - "shared/**"
  - "scripts/bt/**"
---

# Working on the backtest engine (Rust)

```
Catalog (Parquet) → BacktestEngine (NautilusTrader)
  → data actors (TickFanout, MarketProfile, SessionTemplate) publish candles and levels on the message bus
    → strategy wrapper builds a Context → pure trading rules return Decisions (LongEnter, LongExitTp, ...)
      → orders → fills → positions → Redis stream (signals) and CSV files
```

**A strategy lives in two places.** The trading rules in [shared/strategy_core/src/strategies/](../../shared/strategy_core/src/strategies/) know nothing about NautilusTrader. The wrapper in [services/nautilus_service/src/strategies/cctr.rs](../../services/nautilus_service/src/strategies/cctr.rs) turns their decisions into orders, for all CCTR strategies. Wrong entry: read the rules. Wrong order, partial close or fill: read the wrapper.

| What | File |
|---|---|
| CCTR as the trader teaches it, without settings | [cctr_trader.rs](../../shared/strategy_core/src/strategies/cctr_trader.rs), its levels: [key_levels.rs](../../shared/strategy_core/src/modules/key_levels.rs) |
| Older CCTR with many settings | [cctr.rs](../../shared/strategy_core/src/strategies/cctr.rs) |
| Tests of orders, fees and funding in the real engine | [engine_tests.rs](../../services/nautilus_service/src/engine_tests.rs) |
| Backtest program | [backtest_runner.rs](../../services/nautilus_service/src/backtest_runner.rs) |
| Event types in the catalog | [historical_events](../../shared/historical_events/src/lib.rs) |
| Redis streams | [redis_publisher.rs](../../services/nautilus_service/src/redis_publisher.rs) |

## Checking a change

1. `cargo check` while you work, then `scripts/test.sh rules engine`. Both parts run at the same time.
2. The short backtest over 2 weeks: `config/backtest_sanity.toml` (90 s), or `config/backtest_cctr_trader_sanity.toml` (10 s) for `cctr_trader`. Always after a change in `shared/strategy_core/`, the wrapper or an actor.
3. If levels changed, compare the event counts in `agg_meta/BTCUSD-INVERSE_BYBIT.json`. Only the aggregator may change them.
4. A full backtest only if it answers a question that the quick check can't (skill `bt`).

## Bugs that cost weeks

Check these again whenever you touch something near them.

1. **Partial close:** for `LongExitTp` and `ShortExitTp` with `exit_size_pct < 1.0` the wrapper must call `submit_partial_close()` (market order, reduce only), not `close_all_positions()`. Otherwise the first target closes everything, and no one notices. Each first target needs two fills in the log. Range trading has its own version in `bar_strategy.rs`. Its orders have to name their position, or the exchange refuses them and the whole position stays open. That was so in every run up to run035, and the test `bar_strategies_close_in_parts` guards it now.
2. **Invalidated levels stay until the candle closes.** Removing them tick by tick kills a level before the strategy sees the candle that touched it. They wait in `pending_*_invalidations` and go in `apply_pending_invalidations()`, after `Cctr::update`.
3. **`query_custom_data_dynamic` gets `None` as instrument filter.** The filter looks at file paths, and those of `custom/<EventType>/` don't contain the instrument. With a filter it returns nothing, without an error.
4. **The Redis stream of the signals keeps 10,000,000 entries** in backtests. With 50,000 the first 100,000 signals were cut off, and 77 % of the trades had no label. Live needs far fewer. Ask before you change one of these limits.
5. **A profit without fees is no result.** Until mid-June 2026 both fees were empty, which means zero, and six weeks of "profits" came from that. After a change to instrument, venue or fill model, look at `trade_exits`: trades with a `pnl_pct` between 0 and 0.04 must show a loss in `pnl_usd`. The test `every_fill_pays_its_fee` guards it.
6. **A waiting entry order is withdrawn when its trade is over,** so when price has reached its stop or target. Such orders used to fill later. In two weeks 17 of them made 70 % of zone-fib's profit. The first three tests in `engine_tests.rs` guard it.
7. **`break_pct` of range trading never ends a range,** although its description says so. It only ends up in a label. With ranges that do end there the strategy loses as well (H041, `research/ideas/range_sizes.py`).
8. **The stored value area is wrong.** `vah` and `val` in `DailyProfileEvent` and `MarketProfileSnapshot` hold the middle 40 % of the volume, counted from the lowest price, and not the 70 % around the POC. Until 2024 the POC lies outside of it on 44 % of the days. It comes from `profile_stats` in `historical_aggregator/profile.rs` and `stats` in `actors/fsm/market_profile.rs`. No strategy reads these areas. The right ones until 2024 are in `DailyVolumeProfile`, which the chart window draws (`scripts/write_daily_profiles.py`). They are the same as in `key_levels.rs` and the quick check.
9. **The stored levels from 2021-12-07 to 2022-12-19 are partly wrong.** In that year many trade files start exactly at midnight. The aggregator asks for the files of a day up to the next midnight, so it reads such a file twice, once with the day before. 24 % of the daily POCs and 16 % of the 4-hour POCs are wrong there, and a fifth of the untouched POCs and single prints were touched before they existed. In the other years 3 % of the POCs are off, because from $29,500 on a few prices land one $0.50 row too low (`floor(price / price_tick)` with decimal numbers). Only `cctr` and `cctr_zone_fib` read these levels. Without that year both make $1.06 to $1.35 per $10,000 before fees, so they still lose. Both errors are still in the code: `query_files` in `historical_aggregator/main.rs` gets `day_end`, which already belongs to the next day.
10. **Any change in `historical_aggregator/profile.rs` or `session.rs`, even a comment, makes the next backtest recalculate all levels by itself** and overwrite the stored ones. The catalog holds a fingerprint of both files, and `ensure_aggregated` in `backtest_runner.rs` compares it. So don't touch them unless Stephan wants the levels recalculated (70 minutes). Points 8 and 9 have to be fixed first then.

## Speed of the hot path

- Levels are kept in a `BTreeMap` and read with `range` around the price. Walking through all of them on every candle took half of the run time.
- `ahash::AHashSet` for lookups of invalidated levels, not the slow standard `HashSet`.
- `chunk_days = 7` keeps the memory in check. Don't change it without a test over all years.

## The older CCTR (`cctr`)

It trades reversal candles of $44 and $26, twice the trader's size. On each candle: find the reversal (colour change and tail), collect confirmations (level, divergence, sweep, absorption, open interest), set the tier from the kind of level (Daily, Intraday, Micro), which decides the size of the targets, wait for the next candle, enter. `tick_sl_guard` watches stop and target on every tick, after the first target the stop goes to the entry.

Two conditions were taken out because they had no effect: `should_suppress_bare_level` and the outer `at_lv || confl || sfp.is_some() || !need_confl`. Don't put them back without a number (H0xx). It differs from the trader's rules in candle size, entry, stop, levels and direction of the divergence. For anything about CCTR as taught, use `cctr_trader`. The table at the end of [STRATEGY.md](../../docs/STRATEGY.md) compares both with the spec.

## Conventions

- **Hedging mode:** every entry is its own position. The number of trades is the number of LongEnter and ShortEnter decisions.
- **Inverse contract:** `quantity` is in USD, profit and loss in BTC. The CSV files convert it with the fill price.
- **`label`** in a decision sums up the confirmations in words. It travels through the Redis stream and is matched to the positions in `write_per_trade_csvs`.
- **Versions:** result files end with `run_id, strategy, strategy_version, engine_version`. The version is the last commit that touched the strategy code, built in by [build.rs](../../services/nautilus_service/build.rs). Commit before you build.
- **Costs:** 0.055 % for market and 0.02 % for limit orders (`taker_fee_pct`, `maker_fee_pct` under `[instrument]`), and funding with `model_funding = true`. Total profit, drawdown and Calmar include both, the results of single trades only the fees.

## Adding data to the catalog

Only ever add files, never rewrite or delete any. These two fetch from Bybit what is missing:

```bash
cd services/nautilus_service
cargo run --release --bin open_interest_fetcher -- --catalog /Volumes/ATM_project/nautilus_catalog
cargo run --release --bin funding_fetcher -- --catalog /Volumes/ATM_project/nautilus_catalog
```

`historical_aggregator` calculates the levels (`--catalog`, `--instrument-id`, `--start`, `--end`). The catalog has them already, so ask Stephan before you run it, and read points 8 to 10 above.

Open interest starts on 2020-08-03, the runner warns about earlier days. `open_interest = false` under `[data]` turns it off, to compare with live (which has none) or with runs up to run025.
