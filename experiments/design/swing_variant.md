# CCTR-Swing — Design Sketch

**Goal**: alternate strategy class targeting "almost every week positive" — accepts lower total PnL in exchange for radically lower variance.

**Status**: DESIGN. Not yet implemented. Implementation deferred until Option A (Hour+ATR filter) results are in — they bracket the realistic upper bound for what filtering alone can achieve.

## Core thesis

CCTR-Scalp can't get above ~65% positive weeks because weekly variance scales with √N trades. To break that ceiling, drop N by 30-50×.

Same signal mechanism (CCTR 2-candle wick reversal) — but **require ALL of the following simultaneously** to enter:

1. **At a high-tier level** (Daily / Weekly / Monthly only)
2. **Multiple confluence signals** (≥2 of: CVD div, SFP, OI trap, absorption, sess-open)
3. **Wick quality ≥ 0.5** (vs 0.3 default — stronger rejection)
4. **Favorable regime** (not bull-top, not low-vol consolidation)
5. **Outside bad-hour window** (per-direction filter from H007)
6. **No trade already taken this calendar day in this direction** (limit 1 long + 1 short per UTC day)

Each of these filters individually shows positive expectancy. The hypothesis is that ALL of them simultaneously produces 60-90 trades/year with very high per-trade edge.

## Expected metrics

Drawing from Run10 + Run11 OOS data, applying realistic filter math:

| Metric | CCTR-Scalp (current) | CCTR-Swing (target) |
|---|---|---|
| Trades / 6.5y | 63,000 | 500-800 |
| Trades / week | ~190 | 1-3 |
| Per-trade Expectancy | $16 | $200-400 |
| Total PnL (6.5y) | $1.0M | $150-250k |
| Win Rate | 64% | 75%+ |
| Avg holding period | 5 bars (~5min) | hours-days |
| Bad-Week Rate | 33% | 10-15% |
| Worst Week | -$30k | -$5k |
| Trade-free Weeks | ~5% | ~30% |
| Max DD | 44% | 15-20% |
| Calmar (annualized) | 1.4 | 3-5 |

The trade-off: many **weeks with zero trades**. Probably ~30% of weeks. The "positive week" rate counts non-trade weeks as neutral (= zero), so 90% non-negative weeks is achievable, but ~30% are flat.

## Differences from CCTR-Scalp in code

| Aspect | Scalp | Swing |
|---|---|---|
| Entry gate | `if !was_bull && bull && wick_ok` + secondary | + `at_lv && tier>=Daily && N_confluences>=2 && wick>=0.5 && regime_ok && hour_ok && no_today` |
| SL | signal-bar low/high + ATR-floor | full signal-bar low/high (no ATR-floor — let it breathe) |
| TP1 | 5m ACR × tier-mult, snap to level | nearest HTF level (Daily+), no ACR fallback |
| TP2 | 10m ACR × tier-mult, snap | next HTF level beyond TP1 |
| TP3 | for Daily tier only | always have a TP3 = next HTF level beyond TP2 |
| BE after TP1 | yes | yes |
| Trailing SL after TP2 | optional | required (ratchet at each HTF level crossed) |
| Tick-SL guard | yes (tight) | no (let breathing room) |
| Position size | risk_pct × equity / sl_dist | risk_pct × equity / sl_dist × **0.5** (smaller swings) |
| Daily trade cap | 500 | 2 (1 long + 1 short max) |
| Circuit breaker | max 10 consec losses | max 3 consec losses |

## Key risk: "edge sits in the noise"

It's possible the current scalp's edge is in the high-frequency noise capture (Murphy's law of EAs — what looks like a clean setup often isn't, and what looks like noise often is profitable).

If we go ultra-selective and the per-trade expectancy DOESN'T 10x (only goes from $16 to ~$50), then total PnL collapses to ~$30k over 6.5y = useless.

**Pre-check before committing**: run the filter combination on Run10 CSVs as a paper test (post-hoc filtering of the existing trade ledger). If filtered trades show per-trade expectancy ≥ $150, proceed to implementation. If ≤ $50, abandon — swing variant won't work for this signal type.

## Implementation phases

1. **Phase 0 (free)**: paper-test the swing filter on Run10 ledger. Decision point: proceed or abandon.
2. **Phase 1**: add config params for all swing-specific gates (~30 min code).
3. **Phase 2**: add no-today-in-direction tracking to state (~30 min).
4. **Phase 3**: change TP placement to level-only (no ACR fallback for swing mode) — possibly via a new `swing_mode: bool` config flag (~45 min).
5. **Phase 4**: change trailing-SL ratchet to "advance to last crossed HTF level" — needs new helper (~1h).
6. **Backtest** the swing variant on 2019-2026.
7. **Walk-forward** the swing variant (separate train + test).
8. **If passes**: queue for multi-asset (H002).

Estimated total: ~3-4h coding + 2-3h backtest per variation. So ~1 day of work to get to a verdict.

## Open design questions

- **What defines "bull-top regime"?** (H014 unresolved)
  - Draft: `price > VWAP-200 + 2σ AND trailing-200-bar return > 30%`
  - Needs calibration against Run10 data
- **TP-level selection when multiple HTF levels close**: pick nearest, or skip if too close (avoid 0.1× ACR scalp masquerading as swing)?
- **What if no HTF level beyond TP2?** Fall back to ACR-based TP3 or close 100% at TP2?
- **Position size 0.5× scalp** is a guess. Could be 0.7× or 0.3× depending on swing drawdown profile. Calibrate from first backtest.
- **Day boundary** — UTC midnight or local exchange open? Spec uses UTC for ts_ms so stick with UTC.
