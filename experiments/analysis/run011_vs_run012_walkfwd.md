# H001 Walk-Forward Verdict

> **Void.** Neither run charged trading fees (found 2026-12-19), and run012 covers the 2025 trades that
> differ from all other years. With fees of 0.11 % per trade both lose. See [hypotheses.md](../hypotheses.md).

**Date**: 2026-05-19
**Git SHA**: 252f7f9 (clean strategy files; dirty tree includes unrelated WIP)
**Train run**: run011 (2019-10-01 → 2024-12-31, 5y 3m)
**Test run** : run012 (2025-01-01 → 2026-04-30, 1y 4m)

## Top-line comparison

| Metric | Train (in-sample) | Test (out-of-sample) | Ratio |
|---|---|---|---|
| Period length | 5y 3m | 1y 4m | — |
| Round-trips | 45,372 | 17,798 | — |
| Round-trips / month | 720 | 1,112 | 1.54× |
| **Total PnL ($)** | 595,186 | 441,574 | — |
| Win rate | 65.2% | 61.4% | -3.8pp |
| Avg Winner ($) | 315.88 | **773.90** | **2.45×** |
| Avg Loser ($) | -554.76 | **-1,165.07** | 2.10× |
| Expectancy ($/trade) | 13.12 | **24.81** | **1.89×** |
| Max Drawdown ($) | 93,876 | 85,514 | 0.91× |
| **Max Drawdown (%)** | **43.6%** | **14.8%** | **0.34×** |
| CAGR (BTC) | 0.621 | 2.539 | 4.09× |
| **Calmar** | **1.43** | **17.19** | **12.05×** |

## Verdict

**`oos_ratio = 12.05` — passes the ≥ 0.7 threshold by an enormous margin.**

Per [WORKFLOW.md](../WORKFLOW.md) walk-forward protocol: **✓ Genuine edge candidate. Proceed to multi-asset (H002) and slippage stress (H003).**

## Important caveats — do not over-celebrate

The OOS Calmar of 17 looks too good. It IS legitimate math, but understanding **why** it's so high is critical before we conclude anything for real-money deployment.

### 1. Test period favorability is extreme

From earlier Run10 per-half-year analysis, the 2025-2026 window contains the historically best half-year for this strategy:

| Half | $PnL (Run10) | Long $Exp | Short $Exp |
|---|---|---|---|
| 2025-H1 | **+$286k** ★ | +43.73 | +37.74 |
| 2025-H2 | +$148k | +3.94 | +42.52 |
| 2026-H1 | -$14k | -7.29 | +0.50 |

So **64% of the test PnL ($283k of $441k) likely came from the single best half-year ever observed**. If the next 18 months looks more like 2026-H1 than 2025-H1, real performance reverts to mediocre.

### 2. Per-trade size scaled with BTC price

`risk_pct = 0.01` sizes each trade as 1% of equity. Since the strategy was profitable through 2024 and equity grew, position sizes (and therefore $-per-trade winners and losers) grew accordingly. The 2.45× Avg Winner and 2.10× Avg Loser between train and test reflect compounding, not a fundamental edge increase.

That said, **expectancy in $ also grew 1.89×**, which suggests the strategy IS finding more edge per trade in 2025-2026 — but only when the regime is favorable.

### 3. DD% looks smaller because the period is shorter

Max DD of 14.8% over 16 months vs 43.6% over 63 months. With more time, the test would likely see a larger DD too — we're comparing a 16-month single-shot to a 63-month worst-case. **Don't trust the DD% improvement as durable.**

### 4. The 2026-H1 leak

By the end of the test period, the strategy is BLEEDING (2026-H1 = -$14k from Run10's full-period breakdown). If the test had run 6 more months into 2026-H2, the OOS Calmar would shrink. We're catching a snapshot at a flattering moment.

### 5. Win rate dropped 3.8pp OOS

From 65.2% in train to 61.4% in test. Average winner doubled (compounding + bigger $ moves at higher BTC), but win RATE went down. The strategy is taking **bigger but less frequent winners** OOS. That's fine for total PnL, but suggests the entry-quality patterns the strategy learned in train don't translate perfectly.

## Honest interpretation

The strategy has **genuine signal that survives out-of-sample** — that is the binary question H001 was designed to answer, and the answer is yes.

But the 12× Calmar ratio overstates the durability. A fairer characterization:

- ✓ Edge exists OOS (the binary question)
- ✓ Both directions profitable in trending periods
- ⚠ Edge is highly **regime-dependent** — collapses in 2026-H1 (already visible)
- ⚠ Long-side is more fragile than Short (matches H005, H014 hypotheses)
- ⚠ Test period was unusually favorable; expect real-life Calmar of 2-4, not 17

## What this changes about next steps

Was queued: H002 multi-asset, H003 slippage stress, H004 stripped strategy, H005 asym sizing, H007 hour filter, H010 TR-param sweep, H014 regime detector.

**Updated priority based on H001 result:**

1. **H003 slippage stress** (PROMOTED, run next) — we now know there IS edge to test. Confirming it survives 3-tier slippage is the most consequential remaining test before considering real money. Config already prepared: [backtest_slip_stress.toml](../../services/nautilus_service/config/backtest_slip_stress.toml).

2. **H014 bull-top regime detector** (PROMOTED to P0) — the 2026-H1 leak in test is the single biggest concern. If we can detect "bull-top distribution" regime and block Longs there, we kill the OOS bleed before it grows. Empirically supported by Run10 half-year breakdown.

3. **H002 multi-asset** stays P0 but blocked-on-aggregator-data. Schedule overnight aggregator runs starting tonight (ETH first, then SOL/DOGE/XRP).

4. **H010 TR-param sweep** stays P1 but lower confidence — 2025-H1 at $95k BTC was the BEST period, so the "44×26 breaks at high prices" theory is refuted.

5. **H007 direction-specific hour filter** stays P1 — separate axis, still worth testing.

## Reproduction

```bash
# Train
./scripts/bt/bt.sh run services/nautilus_service/config/backtest_wf_train.toml \
  --id run011 --note "H001 walk-forward train 2019-2024" --allow-dirty

# Test
./scripts/bt/bt.sh run services/nautilus_service/config/backtest_wf_test.toml \
  --id run012 --note "H001 walk-forward test 2025-2026 OOS" --allow-dirty
```

Both configs are identical except the date range. No parameter tuning between them.

## Files

- Train CSVs: [experiments/exports/run011/](../exports/run011/)
- Test CSVs: [experiments/exports/run012/](../exports/run012/)
- Train run JSON: [experiments/runs/run011.json](../runs/run011.json)
- Test run JSON: [experiments/runs/run012.json](../runs/run012.json)
- Configs (snapshot): [experiments/configs/run011.toml](../configs/run011.toml), [experiments/configs/run012.toml](../configs/run012.toml)
