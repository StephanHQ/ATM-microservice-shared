---
name: bt
description: Runs, records and compares full backtests in Rust (hours). Use it for "/bt run", "/bt status", "/bt compare", or when a full backtest is wanted. New trading ideas go through the skill test-idea first, which answers in seconds.
---

# Full backtests in Rust

Has the idea passed the quick check (`python3 research/check.py <idea>`)? If not, do that first. It takes seconds instead of hours. The rules for periods, versions and comparisons are in [the playbook](../../../experiments/WORKFLOW.md#rules-for-backtests-in-rust).

## Run

1. Commit the strategy code. `bt.sh` refuses uncommitted changes there, because nobody could restore that version.
2. First the short run: 2 weeks, `config/backtest_cctr_trader_sanity.toml` (10 s) or `config/backtest_sanity.toml` (90 s).
3. `scripts/bt/bt.sh run <config> [--note "..."]` builds the program, gives the next run number, copies the config and starts the run in the background. CCTR and zone-fib need 11 GB of memory, so only one of those at a time.
4. Wait without polling, with one background command: `while kill -0 <pid>; do sleep 20; done; scripts/bt/bt.sh finalize <run_id>`. `finalize` records the result and stores the trades.
5. `python3 research/check.py <run_id>` judges the entries.
6. Commit `experiments/`, naming the files. Report one line and the path of the result.

## Status and compare

- `scripts/bt/bt.sh status` lists all runs. The table with strategy and version is in [exports/README.md](../../../experiments/exports/README.md).
- `scripts/bt/bt.sh summarize <run_id>` writes `summary.json`, with results by tier, direction and year. To compare two runs, read both files and answer in the chat. A document only if Stephan wants one.
- Runs with another engine version, other fees or other data are not comparable.

## Hard rules

- Never overwrite a finished `runNNN.json`. A repeated run gets a new number.
- Never stop a running backtest without asking.
- If a run crashes, record it as crashed, keep the log and don't start it again by itself.
- Results that were labelled for fewer than 95 % of the trades say nothing about tiers.

Comparison reports, walk-forward pairs, runs over several coins, chart checks and the screenshot audit can be given to agents. That is described in [agents.md](agents.md), for the case that Stephan asks for agents.
