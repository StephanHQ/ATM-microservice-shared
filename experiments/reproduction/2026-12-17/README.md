# December 2026 BTCUSD replay archive

The 17 December research was based on `fcafbf319eb11a6132edec4bd277b0f211459351`. This branch combines the working replay code, the range bar-export instrumentation, and the SFP progress entry.

- [Core replay patch](patches/research-replay.patch) is the exact local diff used for runs 019–022. It restores the missing bar helper, reads every matching custom-event file, assigns boundary events to one slice, starts the clock on the first replay day, and adapts the launcher to the Mac's `mktemp`.
- [SFP capture patch](patches/sfp-capture.patch) includes the replay changes and the optional engine-bar and held-level export used for the discovery panel. The instrumented replay matched the original range census and equity CSV.
- [Preregistration](sfp-preregistration.md) and [analysis specification](sfp-analysis-spec.md) capture the discovery and matching choices. The 2026 holdout is sealed. The 2025 strategy sample awaits a decision on single-contract fills.
- [Workspace scripts](workspace-scripts/) and [configs](configs/) preserve the setup used on the SSD, including its mount path and local Redis ports. The orchestration scripts contain process IDs from that session. The two archived lockfiles record the exact dependencies from the workspace and standalone service builds.
- [Funding input](inputs/bybit-btcusd-funding-2019-10-01_2024-12-31.csv) contains the 5,757 Bybit rates verified against Nautilus. Funding was recorded as a cash adjustment. The baseline excludes open interest because the exchange's five-minute history skips the beginning of the replay window.

## Results

- [CCTR baseline](results/baseline-summary.json) reconciled 636,997,765 ticks. Realized equity first crossed zero on 10 January 2021, and 44,507 positions closed after that crossing. The simulated account used for sizing stayed at 1 BTC because automatic balance updates were never registered. The runner bypassed the risk engine, and its liquidation guard calculated from the initial 1 BTC plus unrealized P&L. The full-period compounding metrics are invalid for a capital-constrained account.
- [SFP discovery](results/sfp-study-summary.json) tested 2,842 matched sweep and near-miss pairs across 1,239 episodes. Eighteen of 54 cells passed the adjusted discovery gate at 5–30 minutes. The [grid results](results/sfp-discovery-results.csv) include clustered errors and placebo contrasts.

The source tick catalog remains at `/Volumes/ATM_project/nautilus_catalog`. The isolated catalog, logs, trade exports, and forward-path panel are in `/Volumes/ATM_project/atm-btc-research` on the SSD. The published archive contains compact research evidence, run configs, and the verified funding input.
