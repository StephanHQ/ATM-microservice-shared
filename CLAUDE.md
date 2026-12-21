# ATM-microservice

Stephan's research on Bitcoin trading. Ideas are tested on tick data of Bybit's BTCUSD (inverse perpetual) since October 2019. Quick checks run in Python ([research/](research/)), full backtests in Rust on NautilusTrader ([services/nautilus_service/](services/nautilus_service/)). Nothing trades live.

**Goal:** an edge in Bitcoin that earns money after all costs: Calmar ratio of 2 or more, stable in later years, also with twice the slippage. Only Bitcoin: Stephan doesn't want other coins, so more cases have to come from other Bitcoin years.

**State on 2026-12-20:** no strategy here is proven to earn money after fees. One round trip costs $7.50 to $11 per $10,000. Before fees CCTR gains $1 to $2.64, zone-fib $1.63 and range trading $1.54. CCTR is answered: exits, levels, candle sizes, limit orders, higher timeframes, filters, trapped traders and liquidations have all been tested. Read [the study](experiments/analysis/2026-12-19_cctr_video_study.md) before you work on it again. Range trading is answered too, also with small, large and renewed ranges and with value areas of volume profiles (H040 to H042). The best lead is the failed trap (H037): +$103 ± 26 per trade, 202 trades. The second is a return into a weekly value area with at least four of five good signs (H043): +$19 ± 8, 2,142 trades. Neither is proven. Both rules are fixed, so don't tune them.

## Testing an idea

1. **Look it up:** `python3 research/check.py` lists every question tested so far and the next free number.
2. **Quick check:** about 20 lines in `research/ideas/<name>.py`, then `python3 research/check.py <name>`. The verdict comes in 5 to 30 seconds: after fees and funding, against random entries, with about 200 exits and a filter.
3. **DEAD means stop,** for every variant. Only a CANDIDATE gets a backtest in Rust, which takes hours.

The skill `test-idea` has the order of work, [the playbook](experiments/WORKFLOW.md) the rules. Don't write another simulator, candles or levels for a test. They are in `research/` and tested. If a building block is missing, add it there together with a test.

## Working here

- **The answer first,** in a few sentences, money in $ per $10,000. Documents come once, when a topic is closed.
- **No subagents,** unless Stephan asks for them.
- **Save time:** run independent commands at the same time, and everything over two minutes in the background. Search in [hypotheses.md](experiments/hypotheses.md) instead of reading it, it's long.
- **Several chats work in this folder at once.** Look at `git status` first. Commit only your own files, by name. Never use `git add -A`, `git stash`, `git checkout .` or `git reset --hard`. For bigger changes make a worktree.
- **Git:** `main` is the only long-lived branch. Commit to it and push only when Stephan asks for it.
- **All tests at once:** `scripts/test.sh`, or only a part: `rules`, `engine`, `research`, `links`.

## Where things are

| What | Where |
|---|---|
| Quick check, its building blocks and the ideas | [research/](research/) |
| All trades of an idea or a backtest on one page, also as an artifact | `python3 research/chart.py <name>`, 10 s. Don't build such a page by hand |
| Every trade of one variant in a CSV file, with prices, fees and funding | `python3 research/trade_list.py <name> "<variant>" --out experiments/trades/<file>.csv`. The two leads' files are there |
| Every tested question, one line each | [experiments/results.csv](experiments/results.csv), shown by `check.py` |
| The long story of the older questions, and the open decisions | [experiments/hypotheses.md](experiments/hypotheses.md) |
| All full backtests with strategy, version and trades | [experiments/exports/](experiments/exports/README.md) |
| The trader's rules (they count, not the code), and what the code follows | [docs/STRATEGY.md](docs/STRATEGY.md) |
| CCTR for readers: all slides of the video, the way into the program, the results | [docs/CCTR.md](docs/CCTR.md) |
| Range trading for readers. It's Stephan's own strategy, only CCTR comes from Chart Champions | [docs/RANGE_TRADING.md](docs/RANGE_TRADING.md) |
| Architecture, key files and commands. The README is for traders and quants, so technical details go here | [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) |
| Trading rules in Rust | [shared/strategy_core/src/strategies/](shared/strategy_core/src/strategies/) |
| Orders, fees, funding, backtest program | [services/nautilus_service/src/](services/nautilus_service/src/) |
| Known bugs and commands for the Rust part | [.claude/rules/backtest-engine.md](.claude/rules/backtest-engine.md), loads by itself when you open a Rust file |
| Chart app | [services/finplot_service/](services/finplot_service/), skill `finplot` |
| Tick data, on the SSD | `/Volumes/ATM_project/nautilus_catalog/` |
| Prices for the quick check (5 GB, built by itself in 5 minutes) | `~/.cache/atm-microservice` |

## Hard rules

- **Data:** use nothing after 2024-12-31. The trades of 2025 are recorded in far smaller pieces and void until Stephan decides how to read them. 2026 is sealed for the final test. Never delete or rewrite files in the catalog, adding new ones is fine.
- **No result without costs:** 0.055 % for market and 0.02 % for limit orders, plus funding. Runs up to run018 had no fees.
- **Never start the live node.** `docker compose up` without a service name starts it too. Redis alone: `docker compose up redis -d`.
- **After a change in `shared/strategy_core/`** also run the short backtest (`config/backtest_sanity.toml`, 90 s).
- **No new strategy setting without a number** (H0xx). Every extra setting makes it easier to fit the past.
- **Full backtests of CCTR and zone-fib need 11 GB of memory,** so only one at a time.
- **`.env` holds passwords.** Never print or commit it.

## Open decisions for Stephan

1. Test the sweeps of weekly and monthly levels on Bitcoin before October 2019 (H032)? It needs a download of public candles. Bitcoin has about 100 sweeps a year and a proof needs about 3,700, so it can show whether the result holds, but not prove it.
2. Do the blind test, whether a person picks better CCTR trades than the rules (H031)?
3. Merge the small trades of 2025 into larger ones, or leave that year out? The one test of the trap rule (H037) and of the good signs (H043) on new prices waits for it.
4. Recalculate the stored levels? Those of 2022 are partly wrong ([point 9](.claude/rules/backtest-engine.md)). It takes 70 minutes and overwrites files in the catalog. Only the older CCTR, zone-fib and the untouched POCs in the chart window use them.
