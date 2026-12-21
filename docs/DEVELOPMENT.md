# The technical part

For everyone who wants to run or change the code: the architecture, the files and the commands. What the project is about and what came out of it is in the [README](../README.md).

## Architecture

**What a microservice architecture is:** instead of one big program, there are several small ones, called services. Each has one job, runs on its own and talks to the others over the network. That makes it possible to change or restart one part without touching the rest, and to write each part in the language that suits it.

**How it applies here:** the engine that does the calculations is separate from the app that draws the charts. I can change the chart without rebuilding the engine, and a long backtest keeps running when I restart the chart.

| Service | Job | Written in |
|---|---|---|
| `nautilus_service` | The engine: builds candles and indicators, runs the strategies and the backtests | Rust |
| `finplot_service` | My chart app: shows candles, indicators, signals and trades | Python |
| `redis` | The message bus: passes the engine's candles, indicator values and signals on to the chart | ready-made |
| `catalog_service`, `indicator_keys_service` | Two small helpers that tell the chart which indicators exist and how they're named | Rust |
| `prometheus`, `alertmanager`, `grafana` | Monitor the engine | ready-made |

All services are defined in `docker-compose.yaml`. For daily work only Redis runs in Docker, and the backtests and the chart app start directly on the Mac (see [Build & Run](#build--run)).

**Inside the engine, a backtest runs like this:**

```
Catalog (Parquet, 6.5y BTC data)
  → BacktestEngine (Nautilus-Trader)
    → DataActors (TickFanout, MarketProfile, SessionTemplate)
      → publish custom events via msgbus
        → CctrStrategy
          → Decisions (LongEnter / LongExitTp / ShortEnter / ...)
            → OrderManager → Portfolio → fills
              → Redis Stream (signals) + CSV exports
```

**Strategy logic lives in two places:**
- Pure logic: `shared/strategy_core/src/strategies/cctr.rs` — framework-agnostic, generates `Decision`s from `Context`/`CandleView`
- Nautilus wrapper: `services/nautilus_service/src/strategies/cctr.rs` — subscribes to msgbus, dispatches orders

## Tech Stack

| Layer | Tech |
|---|---|
| Strategy engine | Rust + [Nautilus-Trader](https://nautilustrader.io) |
| Market data catalog | Parquet (Apache Arrow) via Nautilus catalog |
| Backtest runner | `services/nautilus_service/src/backtest_runner.rs` |
| Visualization | Python / PyQt6 / pyqtgraph (`services/finplot_service`) |
| Signal bus | Redis Streams |
| Containerization | Docker Compose |

How Nautilus compares with LEAN/QuantConnect and Deltix: [Trading engines compared](ENGINE_COMPARISON.md).

## Key Files

| Concern | File |
|---|---|
| CCTR as the trader teaches it | `shared/strategy_core/src/strategies/cctr_trader.rs` |
| CCTR, older version with many more settings | `shared/strategy_core/src/strategies/cctr.rs` |
| Range trading | `shared/strategy_core/src/strategies/range_trading.rs` |
| Order submission / partial close | `services/nautilus_service/src/strategies/cctr.rs`, for range trading `bar_strategy.rs` next to it |
| Backtest runner CLI | `services/nautilus_service/src/backtest_runner.rs` |
| Catalog event types | `shared/historical_events/src/lib.rs` |
| Aggregator (pre-computes SPs, UOs, NPOCs) | `services/nautilus_service/src/historical_aggregator/main.rs` |
| Backtest configs | `services/nautilus_service/config/backtest_*.toml` |
| Finplot chart app | `services/finplot_service/src/app.py` |
| Fib-zigzag signal detection | `services/finplot_service/src/fib_zigzag.py` |
| Quick check: is an idea worth more work? | `research/check.py`, ideas in `research/ideas/` |
| Chart page with all trades of an idea or a backtest | `research/chart.py`, template `research/chart.html` |
| Every trade of one variant in a CSV file, with prices, fees and funding | `research/trade_list.py`, the two leads in `experiments/trades/` |
| Answers to all questions so far | `experiments/results.csv` |
| Strategy spec (canonical) | `docs/STRATEGY.md` |
| Playbook for testing ideas | `experiments/WORKFLOW.md` |

## Build & Run

### Quick check of an idea (seconds)

A full backtest takes hours. So every idea goes through a quick check first. I write about 20 lines that find the entries, and the check says whether they earn anything after fees and funding. It compares them with random entries, tries about 200 exits and lets a model look for a filter.

```bash
pip install -r research/requirements.txt
python3 research/check.py                  # every question tested so far, one line each
python3 research/check.py sweeps           # one idea, about 10 s
python3 research/check.py run034           # the entries of a finished backtest, about 20 s
python3 research/chart.py sweeps           # all its trades on one page with candles, levels and stops, about 5 s
python3 research/trade_list.py value_area_signs "week, 4 or 5 signs, to the POC" --out experiments/trades/value_area.csv
                                           # every trade of one variant in a CSV file, with prices and costs
```

The first run builds a cache of all prices from the catalog (5 GB, about 5 minutes). The [playbook](../experiments/WORKFLOW.md) has the steps from the idea to the backtest and says when to stop.

### Tests

```bash
scripts/test.sh                            # trading rules, engine, quick check and links, all at the same time
```

### Fetching the data

The data comes free from Bybit. Each program only fetches what the catalog doesn't have yet, so run it again to add new days. Without `--end` they fetch up to yesterday.

```bash
cd services/nautilus_service
cargo build --release --bin catalog_builder --bin open_interest_fetcher --bin funding_fetcher
CATALOG=/Volumes/ATM_project/nautilus_catalog
./target/release/catalog_builder --end 2024-12-31 --catalog $CATALOG          # every trade, from Bybit's daily files
./target/release/open_interest_fetcher --end 2024-12-31 --catalog $CATALOG    # open interest every 5 minutes, since 3 Aug 2020
./target/release/funding_fetcher --end 2024-12-31 --catalog $CATALOG          # funding rates every 8 hours
```

### Backtest (single config)

```bash
cd services/nautilus_service
cargo build --release --bin backtest_runner
RUST_LOG="warn" ./target/release/backtest_runner --config config/backtest_2y.toml --no-resume
```

- Build: ~2–3 min
- 6.5y full run: ~2–3 h on M-series Mac
- Smoke test (2 weeks, ~30 s): `config/backtest_sanity.toml`

### Finplot visualization

```bash
# Start Redis first
docker compose up redis -d

# Launch chart (restores last window position/size)
bash scripts/run_finplot_native.sh --preset-h016
```

## Finplot Features

- **TR bar candlestick chart** ($44 trend / $26 reversal bars)
- **CCTR zone overlays** — fib retracement zones from swing pivots
- **Fib-zigzag CCTR signals** — multi-level deviation scan (0.5 % → 30 %)
  - Uses percent-reversal zigzag: a pivot is only confirmed when price reverses ≥ deviation% from the running extreme
  - Runs deviation levels: 0.5, 1, 2, 3, 7, 10, 15, 20, 25, 30 %
  - One signal per bar/side — keeps the highest deviation that fired
  - Labels show the strongest swing level: `N3 7.0%`, `N3 25.0%`, etc.
- **Window geometry persistence** — position and size saved on close, restored on reopen
- Trade overlays, level rendering, analytics panel

## Strategy Summary (CCTR)

`cctr_trader` follows the trader's rules: a market order when the signal candle closes, the stop right behind its tail, half off at the average 5-minute range and the rest at the 10-minute range.

The older `cctr` is a wick-fade reversal on trend-reversal bars:

1. Detect bullish/bearish reversal pattern (color flip + wick quality)
2. Compute confluence (level proximity, divergences, SFP, absorption, OI trap)
3. Set tier from level types (Daily / Intraday / Micro) → drives TP sizing
4. Wait for confirmation bar → enter Long/Short
5. Manage via `tick_sl_guard` (tick-level SL/TP), `break_even` after TP1, optional trailing SL

See `docs/STRATEGY.md` for the full spec and known spec ↔ code gaps.
