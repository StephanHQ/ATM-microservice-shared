# Backtest results

<!-- Written by `scripts/bt/bt.sh index`. Edits by hand are lost. -->

One folder per run. `manifest.json` in it names the strategy, its version, all settings and the
files. Every row of every CSV ends with `run_id`, `strategy`, `strategy_version` and
`engine_version`, so a file still says where it came from after it has been copied elsewhere.

**Version** is the date and commit of the strategy code. `2026-12-19-75035e8` can be restored with
`git checkout 75035e8`. `-dirty` means the code also had edits that were not committed, and
`unrecorded` that nobody noted the version. Neither can be restored exactly.

**Before fees** is what the average trade made, as a share of its position. Bybit takes 0.075 to
0.11 % per round trip, so a strategy needs clearly more than that.

**Void** and **invalid** runs are kept for the record. Don't use their numbers.

**Runs before mid-June 2026 charged no trading fees**: run011 to run018, and all from May to
2026-06-06 under "Other runs". Their profits are not real.

**Runs up to run028** differ from later ones in more ways. Don't compare them directly:
- Funding costs are only in run019 to run022.
- `cctr` and `cctr_zone_fib` left entry orders waiting after the trade they belonged to was over.
- Up to run025 there was no open interest, and every bar of these two carried the OBV of the bar
  before.
- The trade lists of `cctr_zone_fib` and `range_trading` have no direction, label or stop, also up to
  run032.
- `range_trading` closed nothing at its targets inside the range, also up to run035. The exchange
  refused those orders.

## Numbered runs

| Run | Strategy | Version | Nautilus | Period | Trades | Before fees | PnL (USD) | Max drawdown | Status | Notes |
|---|---|---|---|---|--:|--:|--:|--:|---|---|
| [run036](run036/) | cctr_zone_fib<br>`cctr_zone_fib_tr44x26` | `2026-12-19-7bc4dbd` | 0.60.0 | 2024-08-01 to 2024-08-14 | 59 | +0.036 % | 4,661 | 5.8% | done | The same trades as run031, now with direction and stop in the trade list. |
| [run035](run035/) | range_trading<br>`range_sfp_1m` | `2026-12-19-7bc4dbd` | 0.60.0 | 2024-08-01 to 2024-08-14 | 21 | -0.336 % | -9 | 0.0% | done | The same trades as run032, now with direction and stop in the trade list. |
| [run034](run034/) | cctr_trader<br>`cctr_trader_tr22x13` | `2026-12-19-19eb48a` | 0.60.0 | 2019-10-01 to 2024-12-31 | 86,422 | +0.019 % | -7,844 | 24.0% | done | H019 and H024: the trader's CCTR over the whole history. |
| [run033](run033/) | cctr_trader<br>`cctr_trader_tr22x13` | `2026-12-19-19eb48a` | 0.60.0 | 2024-08-01 to 2024-08-14 | 1,620 | +0.019 % | -14,672 | 25.0% | done | H024: the trader's CCTR with the retest, 2 weeks. |
| [run032](run032/) | range_trading<br>`range_sfp_1m` | `2026-12-19-9931180` | 0.60.0 | 2024-08-01 to 2024-08-14 | 21 | -0.336 % | -9 | 0.0% | done | 2 weeks range after the funding fix. |
| [run031](run031/) | cctr_zone_fib<br>`cctr_zone_fib_tr44x26` | `2026-12-19-9931180` | 0.60.0 | 2024-08-01 to 2024-08-14 | 59 | +0.036 % | 4,661 | 5.8% | done | 2 weeks zone-fib after the order and funding fixes. |
| [run030](run030/) | cctr<br>`cctr_tr44x26` | `2026-12-19-9931180` | 0.60.0 | 2024-08-01 to 2024-08-14 | 433 | +0.017 % | -30,802 | 58.0% | done | 2 weeks CCTR after the order and funding fixes. |
| [run029](run029/) | cctr_trader<br>`cctr_trader_tr22x13` | `2026-12-19-9931180` | 0.60.0 | 2024-08-01 to 2024-08-14 | 718 | +0.009 % | -7,272 | 12.4% | done | H019: CCTR as the trader explains it, 2 weeks. |
| [run028](run028/) | cctr_zone_fib<br>`cctr_zone_fib_tr44x26` | `2026-12-19-e6a01b5` | 0.60.0 | 2024-08-01 to 2024-08-14 | 76 | +0.134 % | 15,734 | 29.7% | done | Sanity check with open interest and the corrected OBV. |
| [run027](run027/) | range_trading<br>`range_sfp_1m` | `2026-12-19-e6a01b5` | 0.60.0 | 2024-08-01 to 2024-08-14 | 21 | -0.336 % | -9 | 0.0% | done | Sanity check with open interest and the corrected OBV. |
| [run026](run026/) | cctr<br>`cctr_tr44x26` | `2026-12-19-e6a01b5` | 0.60.0 | 2024-08-01 to 2024-08-14 | 615 | +0.023 % | -34,059 | 65.8% | done | Sanity check with open interest and the corrected OBV. |
| [run025](run025/) | cctr_zone_fib<br>`cctr_zone_fib_tr44x26` | `2026-12-19-22ee54f` | 0.60.0 | 2024-08-01 to 2024-08-14 | 69 | +0.097 % | 10,340 | 30.8% | done | Sanity check of the merged main branch. |
| [run024](run024/) | range_trading<br>`range_sfp_1m` | `2026-12-19-22ee54f` | 0.60.0 | 2024-08-01 to 2024-08-14 | 7 | -0.374 % | -3 | 0.0% | done | Sanity check of the merged main branch. |
| [run023](run023/) | cctr<br>`cctr_tr44x26` | `2026-12-19-22ee54f` | 0.60.0 | 2024-08-01 to 2024-08-14 | 613 | +0.022 % | -34,730 | 65.8% | done | Sanity check of the merged main branch. |
| [run022](run022/) | range_trading<br>`range_sfp_1m` | `2026-07-17-fcafbf3-dirty` | 0.56.0 | 2019-10-02 to 2025-01-01 | 2,026 | -0.001 % | -230 | 1.0% | done | SFP discovery episode census. Sealed holdout. Local build and replay repairs SHA256 73071016a066d4727165598a59ba8f018891f392d5e8c96230439a83991c7dcb. Uncommitted edits are in experiments/reproduction/2026-12-17/patches. |
| [run021](run021/) | cctr<br>`cctr_tr44x26` | `2026-07-17-fcafbf3-dirty` | 0.56.0 | 2019-10-01 to 2025-01-01 | 47,542 | +0.013 % | -2,906,550 | 1,126.7% | done | CCTR baseline. 2019-10-01 through 2024-12-31 UTC. Verified Bybit funding. Local build and replay repairs SHA256 73071016a066d4727165598a59ba8f018891f392d5e8c96230439a83991c7dcb. The account fell below zero on 2021-01-10 and kept trading, so drawdown and Calmar mean nothing here. Uncommitted edits are in experiments/reproduction/2026-12-17/patches. |
| [run020](run020/) | range_trading<br>`range_sfp_1m` | `2026-07-17-fcafbf3-dirty` | 0.56.0 | 2024-08-01 to 2024-08-14 | 7 | -0.374 % | -3 | 0.0% | done | Range SFP sanity. Stock config window. Verified Bybit funding. Local build and replay repairs SHA256 73071016a066d4727165598a59ba8f018891f392d5e8c96230439a83991c7dcb. Uncommitted edits are in experiments/reproduction/2026-12-17/patches. |
| [run019](run019/) | cctr<br>`cctr_tr44x26` | `2026-07-17-fcafbf3-dirty` | 0.56.0 | 2024-08-01 to 2024-08-14 | 612 | +0.027 % | -30,934 | 68.1% | done | CCTR sanity. Stock config window. Verified Bybit funding. Local build and replay repairs SHA256 73071016a066d4727165598a59ba8f018891f392d5e8c96230439a83991c7dcb. Uncommitted edits are in experiments/reproduction/2026-12-17/patches. |
| [run018](run018/) | cctr<br>`cctr_tr88x52` | `2026-05-19-252f7f9-dirty` | 0.56.0 | 2025-01-01 to 2026-04-30 | 10,818 | +0.001 % | 101,155 | 41.0% | **void** | H010 TR sweep 88x52 OOS. No trading fees were charged. 2025 data has far more and smaller fills than other years, see hypotheses.md. |
| [run017](run017/) | cctr<br>`cctr_tr60x35` | `2026-05-19-252f7f9-dirty` | 0.56.0 | 2025-01-01 to 2026-04-30 | 15,555 | +0.005 % | 448,611 | 39.5% | **void** | H010 TR sweep 60x35 OOS. No trading fees were charged. 2025 data has far more and smaller fills than other years, see hypotheses.md. |
| [run016](run016/) | cctr<br>`cctr_tr30x18` | `2026-05-19-252f7f9-dirty` | 0.56.0 | 2025-01-01 to 2026-04-30 | 20,081 | +0.008 % | 661,998 | 33.5% | **void** | H010 TR sweep 30x18 OOS. No trading fees were charged. 2025 data has far more and smaller fills than other years, see hypotheses.md. |
| [run015](run015/) | cctr<br>`cctr_tr22x13` | `2026-05-19-252f7f9-dirty` | 0.56.0 | 2025-01-01 to 2026-04-30 | 21,873 | +0.009 % | 781,241 | 30.4% | **void** | H010 TR sweep 22x13 OOS. No trading fees were charged. 2025 data has far more and smaller fills than other years, see hypotheses.md. |
| [run014](run014/) | cctr<br>`cctr_tr44x26` | `2026-05-19-252f7f9-dirty` | 0.56.0 | 2019-10-01 to 2026-04-30 | 52,884 | +0.017 % | 1,378,639 | 45.8% | **void** | Option A Hour+ATR filter FULL 6.5y. No trading fees were charged. 2025 data has far more and smaller fills than other years, see hypotheses.md. |
| [run013](run013/) | cctr<br>`cctr_tr44x26` | `2026-05-19-252f7f9-dirty` | 0.56.0 | 2025-01-01 to 2026-04-30 | 17,792 | +0.005 % | 84 | 0.0% | **invalid** | H003 slippage stress (three_tier + 150ms latency, OOS 2025-2026). No trading fees were charged. Did not measure slippage, see hypotheses.md H003. |
| [run012](run012/) | cctr<br>`cctr_tr44x26` | `2026-05-19-252f7f9-dirty` | 0.56.0 | 2025-01-01 to 2026-04-30 | 17,798 | +0.006 % | 441,574 | 14.8% | **void** | H001 walk-forward test 2025-2026 OOS. No trading fees were charged. 2025 data has far more and smaller fills than other years, see hypotheses.md. |
| [run011](run011/) | cctr<br>`cctr_tr44x26` | `2026-05-19-252f7f9-dirty` | 0.56.0 | 2019-10-01 to 2024-12-31 | 45,372 | +0.013 % | 595,186 | 43.6% | done | H001 walk-forward train 2019-2024. No trading fees were charged. May 2026 code. run021 is the same period on the December code. |

## Other runs

| Run | Strategy | Version | Nautilus | Period | Trades | Before fees | PnL (USD) | Max drawdown | Status | Notes |
|---|---|---|---|---|--:|--:|--:|--:|---|---|
| [adhoc-20260718-213957-cctr_tr44x26](adhoc-20260718-213957-cctr_tr44x26/) | cctr<br>`cctr_tr44x26` | `unrecorded` | 0.60.0 | 2024-08-01 to 2024-08-14 | 613 | – | -34,730 | 65.8% | **incomplete** | Commit fcafbf3 was checked out, with unknown edits. The files with the single trades are missing. |
| [adhoc-20260717-122146-range_sfp_1m](adhoc-20260717-122146-range_sfp_1m/) | range_trading<br>`range_sfp_1m` | `unrecorded` | 0.56.0 | 2024-08-01 to 2024-08-14 | 7 | -0.374 % | -3 | 0.0% | done | Commit 6aa628c was checked out, with unknown edits. |
| [adhoc-20260616-122405-cctr_zone_fib_tr44x26](adhoc-20260616-122405-cctr_zone_fib_tr44x26/) | cctr_zone_fib<br>`cctr_zone_fib_tr44x26` | `unrecorded` | 0.56.0 | 2024-08-01 to 2024-08-14 | 49 | -0.633 % | -25,120 | 48.3% | done | Commit 20a19c9 was checked out, with unknown edits. |
| [adhoc-20260615-203106-cctr_zone_fib_tr44x26](adhoc-20260615-203106-cctr_zone_fib_tr44x26/) | cctr_zone_fib<br>`cctr_zone_fib_tr44x26` | `unrecorded` | 0.56.0 | 2024-06-01 to 2024-12-31 | 314 | – | -22,489 | 68.7% | **incomplete** | Commit 20a19c9 was checked out, with unknown edits. The files with the single trades are missing. |
| [adhoc-20260606-215304-cctr_tr44x26](adhoc-20260606-215304-cctr_tr44x26/) | cctr<br>`cctr_tr44x26` | `unrecorded` | 0.56.0 | 2024-08-01 to 2024-08-14 | 678 | +0.011 % | 11,051 | 22.3% | done | No trading fees were charged. Commit 20a19c9 was checked out, with unknown edits. |
| [adhoc-20260520-165055-cctr_zone_fib_tr44x26](adhoc-20260520-165055-cctr_zone_fib_tr44x26/) | cctr_zone_fib<br>`cctr_zone_fib_tr44x26` | `unrecorded` | 0.56.0 | 2019-10-01 to 2026-04-30 | 3,440 | +0.011 % | 52,771 | 19.1% | **void** | No trading fees were charged. 2025 data has far more and smaller fills than other years, see hypotheses.md. Commit 252f7f9 was checked out, with unknown edits. |
| [adhoc-20260520-110243-cctr_zone_fib_loose_timeouts](adhoc-20260520-110243-cctr_zone_fib_loose_timeouts/) | cctr_zone_fib<br>`cctr_zone_fib_loose_timeouts` | `unrecorded` | 0.56.0 | 2024-08-01 to 2024-08-14 | 38 | -0.017 % | 1,606 | 4.8% | done | No trading fees were charged. Commit 252f7f9 was checked out, with unknown edits. |
| [adhoc-20260520-105922-cctr_zone_fib_tight_div](adhoc-20260520-105922-cctr_zone_fib_tight_div/) | cctr_zone_fib<br>`cctr_zone_fib_tight_div` | `unrecorded` | 0.56.0 | 2024-08-01 to 2024-08-14 | 196 | +0.042 % | 12,954 | 5.8% | done | No trading fees were charged. Commit 252f7f9 was checked out, with unknown edits. |
| [adhoc-20260520-105855-cctr_zone_fib_tight_zone](adhoc-20260520-105855-cctr_zone_fib_tight_zone/) | cctr_zone_fib<br>`cctr_zone_fib_tight_zone` | `unrecorded` | 0.56.0 | 2024-08-01 to 2024-08-14 | 175 | +0.066 % | 7,520 | 10.2% | done | No trading fees were charged. Commit 252f7f9 was checked out, with unknown edits. |
| [adhoc-20260520-105625-cctr_zone_fib_wide](adhoc-20260520-105625-cctr_zone_fib_wide/) | cctr_zone_fib<br>`cctr_zone_fib_wide` | `unrecorded` | 0.56.0 | 2024-08-01 to 2024-08-14 | 249 | +0.062 % | 18,311 | 9.9% | done | No trading fees were charged. Commit 252f7f9 was checked out, with unknown edits. |

## Older runs without trade files

[history.csv](history.csv) has the totals of every run recorded on the first laptop up to
2026-07-18, including the many whose trade files were overwritten by a later run. Those before
mid-June have no trading fees either.
