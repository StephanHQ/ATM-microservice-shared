> Copied from the SSD on 2026-12-19, unchanged below this block. Since then: all branches are
> merged into `main`, the July work from the old laptop is committed, the configs use relative
> output paths, and run019–run022 exist (see [the results](../exports/README.md)). Since that day
> backtests also get open interest (problem 4), from 2020-08-03 on, and count funding (problem 5).
>
> Not known at the time: the May runs in section 3 (Run10 to run018 and the zone-fib run) **charged no
> trading fees**. With them they all lose. CCTR stands for "CC Trend Rev", and its 44-26 candles are
> $22/$13. See [the study of the trader's video](2026-12-19_cctr_video_study.md).

# Handoff: Stephan's BTC trading research (NautilusTrader), state on 16 Dec 2026

You are picking up a research project that Claude reviewed with Stephan (the owner) on 16 Dec 2026. Nothing was changed or run in that review; it only read the code, the data and the history. Below is everything found, what is verified and what is open. Stephan decides direction and business questions; technical choices are yours to make and explain. He likes short, plain answers, and quant terms when talking about results.

## 1. Where everything is

- **Code (GitHub, private):** `StephanHQ/ATM-microservice`. Branches: `main` (last commit 27 Apr 2026), `nautilus` (21 May), `feat/risk-circuit-breakers` (newest, 17 Jul 2026, head `fcafbf3`). Rust on NautilusTrader 0.56 (crates bundled under `services/nautilus_service/vendor/`), Python charts (finplot), Redis.
- **Read-only clone on the external SSD:** `/Volumes/ATM_project/claude-scratch/atm-microservice-read` (branch `feat/risk-circuit-breakers`, `main` and `nautilus` fetched). Keep its working tree clean: `scripts/bt/bt.sh` refuses to run on a dirty tree.
- **Data (SSD):** `/Volumes/ATM_project/nautilus_catalog`, 182 GB, Bybit BTCUSD inverse perpetual only.
  - `data/trades/BTCUSD-INVERSE.BYBIT`: every trade, 2019-10-01 → 2026-06-15 (165 GB).
  - `data/book/inverse/BTCUSD`: order-book snapshots 2023-02-01 → 2025-08-20 (9.6 GB), only 8 summary numbers per snapshot, not full depth.
  - `data/custom/`: pre-computed levels (naked POCs, single prints, untouched opens, daily profiles, profile snapshots), 2019-10 → 2026-04-30 (3.3 GB). `data/custom.old_fsm587d30d7_20260618_131814/` is an older version (4.6 GB).
  - `quarantine/trades/...`: one duplicate file for 2019-10-01, moved out on 17 Jul 2026 (its README explains why).
  - The configs already point to this path, so the old computer used this same SSD.
- **Research notes:** in the repo, `experiments/hypotheses.md`, `experiments/WORKFLOW.md`, `experiments/design/sfp_research_plan.md` (with a dated progress log at the end), `experiments/analysis/run011_vs_run012_walkfwd.md`, `experiments/runs/run0xx.json`, `experiments/configs/run0xx.toml`, `docs/STRATEGY.md` (the CCTR spec). Copies of the July planning notes also sit in `/Volumes/ATM_project/Lawbot_RU/docs/claude_plans/` (files `i-have-nautilius-trader-fancy-unicorn*.md` and `phase-2-des-sfp-programms-dreamy-valley.md`).
- **Not available anywhere on this Mac:** the 27 uncommitted work-in-progress files, the May trade exports (`experiments/exports/run011`, `run012`) and the chart profile loader. Configs write to `/Users/harasims/Documents/GitHub/ATM-microservice/...`, a user account on another computer; that working copy may still exist there. `/Volumes/ATM_project/ATM-microservice` and `~/Development/ATM-microservice` contain only an empty `.git` folder; leave them alone.
- **Other, minor:** `StephanHQ/ATM-python` (older Python version, 2025: RSI and SMA strategies plus seven strategy files that hold only a name), `StephanHQ/Quant-trader` and `StephanHQ/Silvertick` (README-only ideas, Oct 2026). `/Volumes/ATM_project/_von_interner_platte_2026-11-14/nautilus_env` is a Python 3.13 env with nautilus_trader 1.229.0; this project does not use it.

## 2. The strategies

- **CCTR (Counter-Current Trend Reversal), main strategy** (`shared/strategy_core/src/strategies/cctr.rs`). From a trader's teaching slides (`cctr/IMG_83xx.jpg`, spec in `docs/STRATEGY.md`): 2-candle wick rejection, enter at the open of the next candle the other way, stop beyond the wick, 50% at the 5-min average candle range, stop to break-even, rest at the 10-min range or a nearby level. Runs on trend-reversal bars of $44 trend / $26 reversal (dollar thresholds, not ticks). 1% equity risk per trade. The slides' rule "only trade at a level" was switched off in Run10: confirmations (CVD divergence, SFP, absorption, OI trap) only label trades, they do not gate them.
- **CCTR zone-fib** (`cctr_zone_fib.rs`, hypothesis H016): waits for a reaction away from a level and a pullback into 0.618–0.7168 Fibonacci, then the CCTR signal.
- **Range trading** (`range_trading.rs`): 1-min bars; zigzag (1%, depth 10) sets range top and bottom; a bar that pokes beyond the boundary and closes back inside, with CVD or OI divergence, is faded; stop 0.1% beyond the wick; take-profit ladder at swing points inside the range, rest at the opposite boundary; break-even after the first exit.
- **Others:** `divergence_test` (marks divergences, never trades), `ema_cross`, `rsi_reversal`, `pivot_breakout` (file `move_threshold.rs`), `hour_flip` (engine test stub). CCTR-Swing exists only as a design (`experiments/design/swing_variant.md`).

## 3. Results so far (all CCTR unless stated)

Start 1 BTC, 1% risk, compounding. CAGR, drawdown and Calmar are measured in BTC (returns on top of holding BTC); dollar figures grow with the BTC price and with compounding.

| Run | Period | P&L | Win rate | Calmar (BTC) | Max DD (BTC) | Trades |
|---|---|---|---|---|---|---|
| Run10 | 2019-10 → 2026-04 | $1.02M | 64% | 1.22 | 44% | ~63,000 |
| run011 (train) | 2019-10 → 2024-12 | $595k | 65.2% | 1.43 | 43.6% | 45,372 |
| run012 (test) | 2025-01 → 2026-04 | $442k | 61.4% | 17.19 | 14.8% | 17,798 |
| run013 (slippage) | as run012 | $84 | – | invalid (bug) | – | 17,792 |
| run014 (hour + ATR filter) | 2019-10 → 2026-04 | $1.38M | – | 1.31 | 45.8% | 52,884 |
| run015–018 (bar size 22×13, 30×18, 60×35, 88×52) | 2025-01 → 2026-04 | $781k / $662k / $449k / $101k | – | 13.29 / 10.22 / 6.27 / 1.29 | 30–41% | 10,818–21,873 |

- Edge per trade about 0.02R (R = average loss). Breakeven win rate 63.7% vs actual 65.2% (train), 60.1% vs 61.4% (test): the whole edge is about 1.5 points of win rate.
- By period (measured in July from run012's trades): Jan–Aug 2025 $48.61/trade, t = 4.20; Sep 2025–Apr 2026 $1.13/trade, t = 0.11. Feb–Apr 2026 lost money. Rough annual Sharpe from those t-stats (Claude's estimate, assumes independent trades): about 5, then about 0.1.
- Run10 by half-year, $ per trade: 2021-H1 +24, 2024-H1 +26, 2024-H2 −5, 2025-H1 +41 (best, +$286k), 2025-H2 +23, 2026-H1 −3. Longs fail at bull-market tops, shorts hold up better.
- The SFP label carries no information: $26.07 vs $24.47 per trade, t = 0.085; minimum detectable effect about $53 vs a $25 edge.
- CCTR zone-fib, 1–14 Aug 2024: 38 trades, $1,606, $42/trade (plain CCTR same days: 676 trades, $11,867, $17.55/trade).
- Range trading: one run only, 1–14 Aug 2024 with $100 positions: 7 trades, −$3.37. No alpha estimate exists. The July work built a complete sweep record for that window: 358 sweeps; 77 closed back inside, 149 closed just beyond the boundary (within 0.2%), 132 broke through by more than 0.2%. Design flaw found: the range only ever widens, so after one volatility spike the strategy produces no signals.

**Verdict so far:** no alpha is demonstrated. At best a regime-dependent, negatively skewed mean-reversion premium, significant for eight months in data now flagged as distorted and indistinguishable from zero since September 2025.

## 4. Known problems (verified)

1. **2025 data:** Bybit's trade archive switched to one row per single-contract fill from about May 2025 (rows up 146–780×, e.g. 69.3M rows on 2025-08-14). Volume and OHLC still match Bybit's official daily kline exactly, so the data is real, not fabricated. It distorts tick-driven machinery, so run012–018 and the walk-forward "pass" (H001) count as void. Do not dedup on (ts, price, size, side): that deletes real fills. How to treat these fills (for example merging them back into parent trades) is an **open decision for Stephan**.
2. **Overfitting sign:** the bar-size sweep peaks exactly at the setting Stephan had already tuned (44×26) and falls off on both sides. About 18 runs were done with inherited parameters, with no deflated Sharpe or probability-of-overfitting correction.
3. **run013 invalid:** `ThreeTierFillModel` builds a synthetic book of 100 contracts ($100 of liquidity) and hard-codes slippage probability 0 (`backtest_runner.rs:331`). The slippage test (H003) was never validly run.
4. **Open interest was never in any backtest** (found 16 Dec): `open_interest: None` is hard-set in `services/nautilus_service/src/strategies/cctr.rs:324`, `actors/indicator.rs:96` and `actors/tr_strategy_actor.rs:61`; the OI indicator then reads 0. Every OI confirmation (CCTR "trapped traders", range-strategy OI divergence) had no data. Only CVD-based ones worked.
5. **Funding is silently skipped** (found 16 Dec): with `model_funding = true` the loader queries `FundingRateEvent` with `unwrap_or_default()`, and the catalog has no `FundingRateEvent` data. Whether the May runs paid funding is unknown. Fetch funding first (`src/funding_fetcher.rs`) before any re-run.
6. **Not reproducible:**
   - All eight runs recorded commit `252f7f9` with `git_dirty: true`. run014's hour filter (`skip_long_hours`) is not in `252f7f9`; it first appears in `97ef242` (21 May).
   - Until `fcafbf3` (17 Jul) the `.gitignore` rule `core.*` kept two required vendored files out of git (`vendor/nautilus-common-0.56.0/src/msgbus/core.rs`, `vendor/nautilus-execution-0.56.0/src/client/core.rs`), so no earlier commit compiles from a clean checkout.
   - Since the runs, `1ff8087` (21 May) changed how trend-reversal bars are built, and the 2019-10-01 duplicate file left the catalog (17 Jul).
   - Treat the May numbers as history, not a baseline.
7. **Other open points from the July notes:** the sweep record in range trading now records all sweeps (phase 2 done, commit `f5f40b5`); phase 3 (event study with forward returns, near-miss and placebo controls, block bootstrap, clustered errors by range episode) never started. The order book has never been switched on in any run (`--book-catalog` defaults to None). Bybit renamed `ob500` to `ob200` on 2025-08-21; the downloader still asks for `ob500`, which is why the local book ends on 2025-08-20.

## 5. Re-running on this Mac (Apple M1, 16 GB RAM)

- Not installed: Rust (cargo/rustup) and Redis. Docker is installed. Free space: about 14 GB on the internal disk, 96 GB on the SSD. Put the Rust toolchain and build output on the SSD.
- Redis is needed: the backtest sends trade-level output through Redis, and the trade CSVs are written from it. A `redis:7-alpine` container is enough (`docker-compose.yaml` has one).
- Build: `cargo build --release` in `services/nautilus_service` (its own crate, not a workspace member) and `cargo check -p strategy_core` at the repo root. All path dependencies are in the clone.
- Edit output paths in the configs (`csv_path`, `census_path` point to `/Users/harasims/...`). `catalog_path` is fine as it is.
- Run with `scripts/bt/bt.sh run <config>` from a clean tree; it snapshots the config into `experiments/configs/` and writes `experiments/runs/<id>.json`. Do this in a separate working copy, not the read-only clone, or the clone becomes dirty.
- Time: 16 months took 2.6 h (9,451 s) on the old computer; the full 6.5 years is about 12–13 h, probably more on this M1. The 2025 days are the memory risk. Runs resume after a crash (`chunk_days`, checkpoints).
- Mac cautions: the SSD's USB adapter sometimes drops out and Docker dies with it, so use the resume feature and check after long runs. Docker has about 6 GB of memory. A disk guard on the Mac stops Docker when the internal disk falls under 2 GB.

## 6. Proposed next steps (none approved yet; Stephan was asked and had not answered)

1. Set up: Rust on the SSD, Redis in Docker, build.
2. Two short test runs to prove the build and data on this Mac: `config/backtest_sanity.toml` (CCTR) and `config/backtest_range_sfp_sanity.toml` (range trading, 1–14 Aug 2024).
3. Fetch funding rates. Decide whether to feed open interest (Bybit's API offers open-interest history; check how far back it goes) or drop OI from the strategies.
4. One overnight CCTR run on the clean period 2019-10-01 → 2024-12-31 from committed code: the first trustworthy baseline. Report it in BTC and R terms, with per-period t-stats, not only dollar P&L.
5. 2025 onward only after Stephan decides how to treat the single-contract fills.
6. For the SFP question, follow `experiments/design/sfp_research_plan.md` phase 3, with the hold-out period sealed before looking.

## 7. Rules

- Never delete or rewrite data in the catalog; move to quarantine with a README, as done for 2019-10-01.
- Do not commit or push to `StephanHQ/ATM-microservice` without asking Stephan. Never force-push.
- Never print secrets (Bybit API keys live in an `.env` the repo does not hold).
- Say plainly what is measured and what is estimated.
