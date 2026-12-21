# Hypotheses Queue

> ## ⚠️ READ FIRST — the results of May and early June 2026 had no trading fees (found 2026-12-19)
>
> The backtest created the instrument with maker and taker fee empty, which means zero. The line that
> sets them came with `f5f40b5` (2026-07-17, in use since mid-June). So Run10 ($1.02M, 64 % won), **run011 to run018**, the zone-fib
> runs of May and the `cctr` run of 2026-06-06 show what the strategies earn **without any fees**.
>
> | | as reported | with Bybit's 0.11 % for a market order in and out |
> |---|--:|--:|
> | run011: result per trade | +0.013 % | −0.097 % |
> | run011: trades won | 65.2 % | 57.6 % |
> | run011: share that must win to break even | 63.7 % | 69.7 % |
>
> run011 moved positions of $6.0 billion. The fees would have been about $6.6M, its profit was $595k.
> run021 is the same period with fees, and its account is empty on 2021-01-10.
> **Every number below that comes from those runs is too good by about 0.11 % per trade**, also the tables
> by half-year in H010 and the ideas built on them (H005 to H009, H014).

> ## ⚠️ READ FIRST — 2025 trades are far finer-grained than the rest (root cause found 2026-07-17)
>
> **The 2025 trades are real. Do not re-ingest, quarantine or dedup them.** Volume and daily OHLC match
> Bybit's official kline exactly (ratio 1.00), and Bybit's own source file for 2025-08-14 has the same
> 69,292,676 rows as the catalog. The first version of this banner (2026-07-16) called the data
> fabricated; that was wrong.
>
> What changed is granularity: from roughly April 2025 until 2025-12-12, Bybit's archive reports trades
> as many more rows (146–780× as many) for the same volume. Tick-driven logic (`tick_sl_guard`,
> absorption and trade-size features) therefore fires far more often on those days.
>
> **H001 and every run over that window stay void** — run012, run013, run014, run015–018.
> run011 (train, 2019-10→2024-12) is not affected.
>
> **Open decision:** whether to merge those rows back into larger trades. It would have to be applied to
> all 6.7 years. Details: "Phase 1 root-cause finding" in
> **[design/sfp_research_plan.md](design/sfp_research_plan.md)**.

**New questions don't start here.** They are small files in [research/ideas/](../research/ideas/), answered in seconds ([the playbook](WORKFLOW.md)). `python3 research/check.py` lists every question with its result, also the ones below. This file has the long story of the older questions and the open decisions. It is long, so search it instead of reading it: `grep -n -A 25 "^### H026" experiments/hypotheses.md`.

Every question needs an expected result and a limit for "passed", both written down before the first result.

State: `queued` | `running` | `done-positive` | `done-negative` | `dropped` | `void-bad-data`

There is no profitable baseline. Run10 (BTC inverse, 2019-2026, $1.02M PnL, Calmar 1.22, 44% DD) used to be it, but it
had no fees and spans the affected 2025 window.

---

## The older CCTR: is there an edge at all?

### H001: Walk-forward holds
**Question**: Does train-period Calmar persist into out-of-sample?
**Predicted outcome**: oos_ratio = test.calmar / train.calmar between 0.7 and 1.0
**Pass criterion**: oos_ratio ≥ 0.7
**Runs**: run011 (train), run012 (test)
**State**: **void-bad-data** (was `done-positive` 2026-05-19; voided 2026-07-16)
**Priority**: P0
**Result**: ~~oos_ratio = **12.05** — passes by an enormous margin.~~ **VOID.** Neither run had any fees. And run012's test window
(2025-01→2026-04) contains the fine-grained 2025 trades; run011's train window does not. Train Calmar
**1.43** → test **17.19** is not an edge — **the strategy makes spectacular money exactly where the
trades are fine-grained and loses money in 2026, where they are normal again** (2026 bleeds −$14k:
Feb −$4,556, Mar −$3,023, Apr −$15,268). **Pre-registered prediction (2026-07-16): re-run run012's
exact window on repaired tape and Calmar collapses from 17.19 toward 1.43 or below.** (Note 2026-07-17:
the tape turned out not to need repair, so the equivalent test is a re-run with the 2025 rows merged,
if that is decided.) Until that re-run lands, this repo has never had an OOS pass. Re-open as `queued`
once the granularity decision is made.
- Train Calmar 1.43 → Test Calmar 17.19
- Train PnL $595k (5y3m) → Test PnL $441k (1y4m)
- Train DD 43.6% → Test DD 14.8%
- Caveats: test period contained the best half-year ever (2025-H1 = $286k). 2026-H1 already showed bleed (-$14k). Edge is regime-dependent.
- Full verdict: [experiments/analysis/run011_vs_run012_walkfwd.md](analysis/run011_vs_run012_walkfwd.md)

### H002: Edge generalizes across assets
**Question**: Does the same config produce positive Calmar on ≥3 of {BTC, ETH, SOL, DOGE, XRP}?
**Predicted outcome**: BTC and ETH yes; SOL likely; DOGE/XRP unsure
**Pass criterion**: ≥3 assets with OOS Calmar > 1.0
**Runs needed**: 5 (one per asset, OOS period only)
**State**: **blocked-on-aggregator-data**
**Priority**: P0
**Blocker**: Only BTC has `agg_meta` + pre-computed custom events (NPOCs, UOs, SPs). The 4 alt-assets have raw trades but NO custom-event parquets. Backtesting without these events tests a different (weaker) strategy — not a valid generalization test.
**BNB removed** from the list: no catalog data exists (`/Volumes/ATM_project/nautilus_catalog/data/trades/` has no BNB folder).
**Asset coverage** (confirmed):
| Asset | Trade files | Period |
|---|---|---|
| BTCUSD-INVERSE | 3339 | 2019-10 → 2026-04 |
| ETHUSD-INVERSE | 2312 | 2020-01 → 2026-04 |
| SOLUSDT-LINEAR | 1883 | 2021-06 → 2026-04 |
| DOGEUSDT-LINEAR | 1943 | 2021-06 → 2026-04 |
| XRPUSDT-LINEAR | 1926 | 2021-05 → 2026-04 |

**Pre-req runs** (once H001 passes):
- `agg_eth`: run `historical_aggregator` on ETH inverse (~4-6h)
- `agg_sol`: same for SOL (~3-4h)
- `agg_doge`: same for DOGE (~3-4h)
- `agg_xrp`: same for XRP (~3-4h)
Total aggregator compute: ~14-18h, can run sequentially overnight across 2 nights.
Then 5 multi-asset backtests, ~2-3h each = 10-15h.
**Net**: H002 is a 3-day project, not a single overnight run. Don't start aggregators until H001 walk-forward verdict is in — if H001 fails, the whole multi-asset effort is wasted.

**Cross-asset comparison metric**: use `expectancy_in_R = expectancy_usd / abs(avg_loser_usd)` instead of raw $ (inverse vs linear PnL units differ).

### H003: Edge survives realistic slippage
**Question**: Does PnL stay positive when slippage model triples?
**Predicted outcome**: PnL drops 30-50%, Calmar drops to ~0.8
**Pass criterion**: total_pnl > 0 AND Calmar > 1.0 on OOS period **AND stressed PnL is within 5x of
baseline** (added 2026-07-16 — without this clause the criterion certifies catastrophic bugs as passes;
see below)
**Runs needed**: 1 (re-run H001's test config with stress slippage)
**State**: **UNTESTED** — run013 is VOID, do not finalize it
**Priority**: P0
**Notes**: See [WORKFLOW.md](WORKFLOW.md) for the override values.

> ⚠️ **run013 did not measure slippage — it is marked `invalid`. DO NOT `bt.sh finalize run013`.**
> It reports pnl $84.36 > 0 and Calmar 2.07 > 1.0, which **satisfies the old pass criterion**, so
> finalizing it would mark H003 done-positive on the back of a bug.
>
> Two defects: (1) `ThreeTierFillModel::get_orderbook_for_fill_simulation`
> (`vendor/nautilus-execution-0.56.0/src/models/fill.rs:683-737`) builds a synthetic book of
> **50@best + 30@±1tick + 20@±2ticks = 100 contracts total** and is the only model there with no
> `unlimited_liquidity()` backstop — on inverse BTCUSD 1 contract = $1, so `risk_pct=0.01` sizing
> truncates to ~$100. (2) `backtest_runner.rs:331` calls `ThreeTierFillModel::new(1.0, 0.0, seed)` —
> **`prob_slippage` hardcoded to 0.0**, and the arm drops `trade_qty`/`size_slippage_factor` that the
> `probabilistic` arm consumes, so run013 ran with **less** slippage than its baseline.
>
> Proof it is size truncation, not slippage: vs run012, `avg_winner` ÷3210 and `avg_loser` ÷3161 —
> **both shrank by the same factor**. Adverse slippage makes losers *bigger*.
>
> **Re-run with `model = "probabilistic"` (`prob_no_slip 0.60→0.20`)** — what WORKFLOW.md actually
> prescribes, and the only arm that scales with order size. Also waits on the 2025 granularity
> decision, since run013's window is the affected one. See [design/sfp_research_plan.md](design/sfp_research_plan.md) Phase 1.6.

---

## The older CCTR with liquidations

### H013: Liquidations as best confluence (DEFERRED — data acquisition required)
**Question**: STRATEGY.md spec calls liquidations the "best confluence". Adding a `near_recent_liquidation` boolean (e.g., ±60s, ±$50 from current price) — does Calmar improve materially?
**Predicted outcome**: +10-20% Calmar IF the spec hypothesis is right; null if not
**Pass criterion**: OOS Calmar improvement ≥10% AND no DD% regression
**Runs needed**: 2 (with-liq, without-liq, same OOS period)
**State**: first look **negative** (H034, 2026-12-19): on 47 days, CCTR signals with a liquidation lose as much as the others. The full history would have to be bought.
**Priority**: P1 (once data is available)
**Data gap**: We have only `liquidations_BTC_2024-05-11.jsonl` (1 day, 81 events). Need 6.5y to backtest. Tardis.dev has Bybit's liquidations since November 2020 (from October 2021 on at most one per second, so their amounts are too low), and the first day of each month is free.
**Scaffolding plan** (once data acquired):
1. `MarketLiquidationEvent` struct in `shared/historical_events/src/lib.rs`
2. `liquidation_importer` CLI binary: jsonl → parquet → `catalog/data/custom/MarketLiquidationEvent/`
3. `LiquidationActor` subscribes to custom event, maintains rolling window
4. `Context::liquidation_levels()` accessor
5. `near_level_with_tier`: add liquidation match (tier = Daily for confluence weight)
6. Validate heuristic detector (if built) against May 11, 2024 ground truth — precision/recall ≥ 0.7

---

## Zone-fib

### H016: Zone → reaction → fib-pullback entry (NEW STRUCTURAL VARIANT)
**Question**: The canonical CCTR spec ([docs/STRATEGY.md](../docs/STRATEGY.md) Hard Rule #4) fires entries at the open of the 2nd candle right at a level — i.e. direct touch. The trader-author's actual hand-traded process is allegedly different: a level is a *zone of interest*, you wait for a reaction away in the favored direction (new swing pivot), then a pullback into the 0.618–0.7168 Fibonacci of that reaction, *then* you look for the CCTR reversal candle in that fib window. Does this deferred-entry variant produce a higher-quality trade with less whipsaw, and is the loss in setup count more than offset by win-rate / expectancy?
**Predicted outcome**: Trades 3–10× fewer setups but with materially higher avg-winner / avg-loser ratio. Expect lower MaxDD and higher Calmar; PnL likely similar or modestly lower in absolute terms — but on a much smaller MaxDD denominator.
**Pass criterion to proceed to walk-forward**: 2y Calmar ≥ baseline × 0.5 AND trade count ≥ 50 AND MaxDD ≤ baseline × 0.8. Anything less is statistically uninteresting at this small scale; we just iterate on params.
**Walk-forward pass criterion**: `oos_ratio ≥ 0.7` per [WORKFLOW.md](WORKFLOW.md) — same bar as H001.
**Runs needed**: 1 sanity + 1 full + param sensitivity sweep (~6 runs across reaction_zigzag_depth ∈ {30, 50, 100}, fib bounds, anchor_mode) + walk-forward + multi-asset.
**State**: on hold since 2026-12-19, see the evidence (registered as strategy `cctr_zone_fib`, configs `backtest_zone_fib_sanity.toml` / `backtest_zone_fib_2y.toml`)
**Evidence so far** (2026-12-19): The [full run of 2026-05-20](exports/adhoc-20260520-165055-cctr_zone_fib_tr44x26/) had no fees. Its 3,179 trades up to the end of 2024 gained 0.016 ± 0.014 % each, and one round trip costs 0.075 to 0.11 %. In 2024 they lost 0.039 % even without fees. H017 and H018 would have to make each trade about 0.1 % better. The quick check says **dead** for the entries of that run: since July 2022 they make −$12.74 ± 1.65 per $10,000 after costs, and neither another exit nor a filter saves them. That version went short in 83 % of the trades, the one of today is more balanced. Write its entry as an idea for the quick check before spending hours on a full run.
**Priority**: P1
**Confluence model** (locked in with user):
- **Zone-intrinsic property** (≥1 of these qualifies a touched level as an "armed zone"):
  - **SFP of a prior pivot** — touch bar swept out a prior swing extreme and closed back inside
  - **High absorption** — large delta but price stalled (`bull_absorption` / `bear_absorption` on touch bar)
  - **Resting wall** — L2 book level of size ≥ 5 × median book volume at zone price
  - **Big delta candle in zone** — touch bar `|delta|` ≥ 3 × rolling-avg-bar-volume × 0.5 (liquidation fuel)
- **Bi-anchor divergence** (≥1 of CVD or OI div, computed between two anchor snapshots):
  - **prior pivot ↔ zone touch** — compare orderflow at the last swing pivot vs. the touch bar
  - **zone touch ↔ fib pullback entry** — compare orderflow at the touch bar vs. the bar that wicks into the fib window
**State machine** (per [shared/strategy_core/src/strategies/cctr_zone_fib.rs](../shared/strategy_core/src/strategies/cctr_zone_fib.rs)):
`Armed → AwaitingPullback{reaction_extreme} → AwaitingSignal{fib_lo, fib_hi} → Pos::WaitLong/Short`
Then the standard CCTR exit machinery takes over verbatim (TP1, BE, TP2, optional TP3 + trailing SL).
**Post-entry behaviour**: 100 % reused from `Cctr` via the shared `Pos` enum + exit code in [cctr.rs](../shared/strategy_core/src/strategies/cctr.rs). Only the entry trigger differs.
**Refactor pre-step done**: pure data types (TimeACR/TimeOI/TimeVolume/SwingLevel/SlCooldownEntry/TfTier/FeeConfig/CctrPending/Pos/find_bar_offset) extracted into [cctr_common.rs](../shared/strategy_core/src/strategies/cctr_common.rs) and shared between both variants.

**H016-A: 2024-H2 stress test**
**Question**: Does zone-fib hold positive expectancy in 2024-H2, the worst CCTR half-year on record (base CCTR expectancy = −$5.01/trade)?
**Predicted outcome**: Zone-fib's deferred-entry structure filters the low-quality setups that broke base CCTR in this choppy regime → expectancy > 0 on same window
**Pass criterion**: expectancy > 0 AND trade count ≥ 100 AND Calmar > 1.0
**Config**: `backtest_zone_fib_h2_2024.toml` (2024-06-01 → 2024-12-31)
**State**: queued

**First diagnostic sweep (2024-08-01 → 2024-08-14, 13 days)**:

| Config | Round-trips | PnL ($) | Calmar | MaxDD ($) | Expectancy |
|---|---|---|---|---|---|
| baseline CCTR (touch entry) | 676 | 11,867 | 768 | 16,490 | 17.55 |
| `wide` (all gates loose) | 249 | 18,310 | 16,886 | 7,975 | 73.54 |
| `tight_zone` (only zone-intrinsic at default) | 175 | 7,519 | 250 | 7,260 | 42.97 |
| `tight_div` (only div floor at default) | 196 | 12,953 | 3,560 | 4,305 | 66.09 |
| `tight_timeouts` (only timeouts at 30/20 default) | **0** | 0 | NaN | 0 | NaN |
| `loose_timeouts` (timeouts 100/50, all other defaults tight) | 38 | 1,606 | 21.5 | 2,783 | 42.27 |

**Binding constraint = timeouts.** A `zz_d30` pivot itself needs ~30 bars to confirm, consuming the entire 30-bar arm-timeout budget so no zone ever transitions to AwaitingPullback. Defaults updated: `zone_arm_timeout_bars = 100`, `pullback_timeout_bars = 50`.

**With realistic defaults**: 38 trades vs CCTR's 676 (5.6 % the setup count) but 2.4× expectancy and 5.6× smaller MaxDD — matches H016's predicted shape on a small sample. Next: 2-year run for a statistically meaningful read.

---

### H017: A level between the two pivots picks better zone-fib trades
**Question**: Zone-fib (H016) enters after a divergence between an earlier swing pivot and the fib entry. Are those trades better when a real S/R level lies between the two prices, as in the trader's template?
**Predicted outcome**: Fewer trades, higher expectancy, smaller MaxDD. Total PnL may fall.
**Pass criterion**: compared with the same run without the gate, expectancy at least 20 % higher AND MaxDD ($) not larger AND at least 100 trades.
**Param** (this experiment authorizes it): `require_level_between` (default `false`) — skip the entry unless a cached level lies strictly between the two pivots.
**Runs needed**: 2 (gate off, gate on), 2020-08-03 → 2024-12-31. Open interest starts on the first day, the much finer 2025 trades begin after the last.
**State**: queued. No run has used the gate yet.
**Priority**: P2 (after H016's full run)
**Notes**: The code came without an entry here. This one was written from the code on 2026-12-19, before any result. The thresholds are a proposal: confirm or change them before the first run, not after. If it fails, remove the param.

---

### H018: Real levels as exit steps beyond TP1
**Question**: After TP1, the rest of a zone-fib trade aims for TP2, a distance taken from the 10-minute average candle range. Does that rest earn more when it is closed in steps at the next real S/R levels instead?
**Predicted outcome**: Higher average winner at a similar win rate, because price tends to react at those levels.
**Pass criterion**: compared with the same run without the steps, average winner at least 10 % higher AND total PnL higher AND MaxDD ($) not larger.
**Params** (this experiment authorizes them):
- `tp_ladder_levels` (default `0` = off, test with `2`) — number of levels beyond TP1 to use.
- `tp_ladder_fracs` (default `[0.5, 0.25, 0.15]`) — share of the original position closed at TP1 and at each step. The last 10 % trails.
**Runs needed**: 2 (steps off, steps on), same period as H017.
**State**: queued. It was blocked until 2026-12-19, because the whole position was closed at TP2 and no step beyond it was ever reached. Fixed in `1463698`.
**Priority**: P2 (after H017)
**Notes**: As for H017: written from the code on 2026-12-19, thresholds to be confirmed before the first run, remove the params if it fails. Test it without the H017 gate, so each run answers one question.

---

## CCTR as the trader teaches it, and what follows from it

### H019: CCTR exactly as the trader explains it
**Question**: Does CCTR earn money after costs when it is built the way the trader explains it in the video of 2021-12-08? All runs so far tested something else: candles twice as big ($44/$26 instead of $22/$13), entry one candle late with a waiting limit order, stop 1.5 five-minute ranges away instead of just behind the tail, almost any price accepted as a level, and the CVD divergence read the wrong way round.
**Rules under test**: candles of $22 (trend) / $13 (reversal). Signal: the candle changes direction and has a tail of at least 30 % on its open side. It lies within 0.05 % of a level from the trader's list, and either the sellers (buyers) pushed harder than at the last swing while price went no further, or the last swing was swept and price closed back inside. Market order at the open of the next candle, stop 0.01 % beyond the tail. Half off at one average 5-minute range, then stop to entry, rest off at one average 10-minute range.
**Predicted outcome**: The entries are a little better than random ones, but the edge is smaller than the fees, because the stop is only about 0.08 % away and one taker fee is 0.055 %.
**Pass criterion**: average result per trade after fees above zero with t ≥ 3 (errors grouped by day) in the years after the video (2021-12-09 → 2024-12-31), and above zero in the years before it.
**State**: **done-negative** (2026-12-19). Written before any result.
**Priority**: P0
**Result**: 61,801 trades after the video, 55 a day. They gain 0.015 ± 0.001 % before fees and lose **0.085 %** after them (t −98). Before the video: 18,298 trades, +0.015 ± 0.016 % before and −0.084 % after fees (t −5.1). The entries are better than random ones, but by 1/10 of what one round trip costs. Details of H019 to H024: [the study](analysis/2026-12-19_cctr_video_study.md).

### H020: Let the winners run
**Question**: CCTR only describes the entry. If every tenth trade wins very big, does an exit that lets winners run earn more than the trader's targets?
**Why it needs its own test**: a random entry also reaches 10 times its risk before the stop in about 1 of 11 cases. Big winners alone prove nothing; they have to come more often than that, and often enough to pay the fees of all the small losers.
**Exits under test** (fixed list, nothing is tuned): (a) half off at one 5-minute range, stop to entry, rest trails two 5-minute ranges behind the best price; (b) nothing off early, stop to entry after one 5-minute range, then trails three; (c) fixed target at 10 times the risk; (d) the trader's rule for bigger levels: half off at one 5-minute range, stop stays behind the tail, rest trails three. Every trade ends after 24 hours.
**Predicted outcome**: trades that reach 10 times the risk are about as frequent as for random entries at the same time of day. No exit turns the entries positive after fees.
**Also on our own entries** (added 2026-12-19, before any result for them): the same exits on the 45,372 entries of run011, whose 65.2 % winners raised the question. Stop and 5-minute range as recorded in that run. Predicted: big winners as rare as for random entries, net result below zero with every exit.
**Pass criterion**: share of trades that reach 10 times the risk beats the random twin by at least 3 standard errors AND the best exit passes H019's criterion with t ≥ 3.5 (higher, because four exits are tried).
**State**: **done-negative** (2026-12-19). Written before any result.
**Priority**: P0
**Result**: The first half of the criterion holds, the second does not. After the video 11.6 % of the trades reach 10 times their risk, random entries 10.8 % (+0.8 ± 0.2 points; before the video 16.6 % against 13.7 %). To pay the fees it would have to be 22 %. Every exit loses: −0.087 to −0.091 % per trade after the video, −0.084 to −0.101 % before it. On run011's own entries 7.3 % reach 10 times the risk, random ones 7.1 %, and every exit loses 0.08 to 0.09 % per trade.

### H021: Do levels and divergence make the entries better?
**Question**: The trader only takes a signal at a level, together with a CVD divergence or a sweep of the last swing. Does each of these conditions improve the entries, compared with taking every CCTR candle?
**Predicted outcome**: small improvement from the sweep and from the trader's divergence, little from most levels.
**Pass criterion** (per condition): average move after entry, minus that of the random twin, higher than without the condition by at least 2 standard errors, before AND after the video.
**State**: **done-negative** (2026-12-19). Written before any result.
**Priority**: P0
**Result**: No condition helps in both periods. Gain in the 5 minutes after the entry minus that of random entries, before | after the video, in 0.01 %: every CCTR candle +2.88 | +0.47; at a level +3.07 | +0.41, without one +2.82 | +0.49; the trader's divergence +3.43 ± 0.72 | +0.93 ± 0.20, so it only passes after the video; the divergence of our older code +1.98 | −0.20; sweep +2.64 | +0.33; all H019 rules together +2.98 | +0.34.

### H022: The same signal on bigger candles
**Question**: With $22/$13 candles the stop is about 0.08 % away and one round trip costs 0.075 to 0.11 %, so fees eat more than the whole risk. Bigger candles make the stop bigger and the fees smaller in comparison. Does the CCTR candle still say something about the next move when the candles are 2, 4, 8 or 16 times as big?
**Rules under test**: the H019 signal and fill, candle size as the same share of price as in the video (0.044 % / 0.026 %) times 1, 2, 4, 8, 16. Stop behind the tail. Exits in multiples of the risk: fixed targets at 2, 5, 10 and 20 times the risk, and a stop that trails 3 times the risk behind the best price. No level or divergence filter, no tuning.
**Predicted outcome**: the advantage over random entries gets smaller as candles get bigger. Nothing is left after fees in the years after the video.
**Pass criterion**: average result per trade after fees above zero with t ≥ 3.5 in BOTH periods (before and after 2021-12-09) for the same size and the same exit.
**State**: **done-negative** (2026-12-19). Written after the first look at H019's entries, before any result for other sizes.
**Priority**: P0
**Result**: All five sizes lose with all five exits in both periods. Best exit per size, net per trade before | after the video: 1× −0.050 % | −0.087 %, 2× −0.054 % | −0.083 %, 4× −0.061 % | −0.081 %, 8× −0.081 % | −0.078 %, 16× −0.117 % | −0.080 %. After the video the lead over random entries stays between 0.006 and 0.02 % for every size up to 8×, at 16× there is none. Fees shrink compared with the risk, but the gain per trade does not grow with the candle.

### H023: Limit order instead of market order for the entry
**Question**: The market order costs 0.055 %. Does a limit order at the open of the second candle (0.02 %) save more than it loses by missing the trades that run away at once?
**Rules under test**: H019 signal. Post-only limit order at the close price of the signal candle, or one tick better than the market if price is already through it. Cancelled after 60 seconds, or at once when price touches the stop. It only counts as filled when price trades through it.
**Predicted outcome**: The trades that get filled are the worse ones. What the fee saves is lost again.
**Pass criterion**: average result per filled trade after fees above zero with t ≥ 3 in both periods.
**State**: **done-negative** (2026-12-19). Written before any result.
**Priority**: P1
**Result**: As predicted. 57 % | 72 % of the orders are filled (before | after the video), and those are the bad ones: they move −0.009 % | −0.004 % before fees, while the missed ones would have gained 0.14 % | 0.09 %. Net −0.079 % | −0.073 % per trade, with the H019 rules −0.119 % | −0.072 %.

### H024: The retest after the sweep
**Question**: In the trader's own trades the signal is often not at the high itself. The short of 2021-12-04 goes like this: a high is swept, price breaks the last small low, comes back up about 66 % of that drop (the "CC" level), and the CCTR candle there is the entry. H019 does not take that trade, because it only looks for a divergence or sweep at the current swing. Are these retests better than the other signals?
**Rules under test** (for shorts, longs mirrored): the last swing high swept the one before it and price is back below that one, or it shows the trader's divergence against it. The drop after it broke the low in between. The current swing came back up 50 to 79 % of that drop. Then the H019 candle, entry and stop. Swings on two fixed scales: $26 (two reversals), which the example needs, and half a 5-minute range as in H019. Each of them anywhere, and only at a level from H019's list. Exits: the trader's, and (a) to (d) from H020. With $22/$13 candles.
**Predicted outcome**: no better than the other signals before fees, negative after fees.
**Pass criterion**: average result per trade after fees above zero with t ≥ 3.5 (four sets with five exits) in the years after the video AND above zero in the years before it.
**State**: **done-negative** (2026-12-19). Written after H019 to H023, before any result for retests.
**Priority**: P0
**Result**: No better than the other signals. After the video 44,657 retests gain 0.016 % before fees and lose 0.086 % after them, at a level 0.085 %; before the video −0.052 % and −0.079 %. All 4 sets lose with all 5 exits in both periods. `cctr_trader` takes these retests since `19eb48a`. Its official run over the whole history is run034: 86,450 trades, +0.019 % before fees and −0.091 % after them, a loss in every year.

### H025: The long trade, closed by hand
**Question**: Both of the trader's targets are very near. The second part of a trade may run longer and is closed by hand, which none of our tests model (raised by Stephan, 2026-12-19). Do CCTR entries earn money when nothing is taken off early and the trade may run for days?
**What is known already**: H020 and H022 held trades for up to 24 hours, with targets of up to 20 times the risk. New here are farther targets, holding for days, and closing for a reason a person would see on the chart.
**Exits under test** (fixed list, nothing is tuned). The stop stays behind the tail and every trade ends after 7 days at the latest. The whole position runs: taking half off early is just the average of this and the near target.
- Target at 5, 10, 20, 50 and 100 times the risk.
- No target, closed after 1, 3 and 7 days.
- Closed at the next daily, weekly or monthly level in the direction of the trade, at least one 10-minute range away.
- Closed at the next weekly or monthly level that is at least 1 % away.
- Closed when a CCTR signal with all rules of H019 appears against the trade.
- Closed when the chart with candles 8 times as big turns against the trade.
- Stop trails one average daily range (14 days) behind the best price.
- For comparison only, nobody can trade it: closed at the very best price before the stop.
**Entries**: every CCTR candle, the H019 rules, the H019 rules at a weekly or monthly level (where the trader lets trades run), the retests of H024, and the entries of run011.
**Predicted outcome**: A target twice as far is reached about half as often, so the gain before fees hardly grows with the distance, and no exit is above zero after fees. The perfect exit earns about the same with random entries.
**Pass criterion**: average result per trade after fees above zero with t ≥ 3.5 (errors grouped by 4 weeks, because long trades overlap) after the video AND above zero before it, for the same entries and the same exit.
**State**: **done-negative** (2026-12-19). Written before any result for trades longer than 24 hours or closed for these reasons.
**Priority**: P0
**Result**: As predicted. All 65 combinations of entries and exits lose after fees in both periods. After the video the H019 entries gain 0.016 to 0.026 % before fees, against 0.015 % with the trader's near targets, and lose 0.082 to 0.093 % after them. The entries of run011 lose 0.076 to 0.131 %. Before the video the results are between −0.030 and −0.148 %. 100 times the risk is reached by 1.22 % of the trades, by random entries in 1.21 %, and 2.5 % would be needed. The perfect exit gains 0.528 %, with random entries 0.507 %. To pay the fees, closing by hand would have to catch 14 to 21 % of that, averaged over all trades. The best exit here catches 5 %. Checked with a second, slow calculation: 3,250 of 3,250 trades identical.

### H026: CCTR in the direction of a higher timeframe
**Question**: CCTR only looks at the next minutes. How far a trade runs depends on the higher timeframe (raised by Stephan, 2026-12-19). Does CCTR earn money when it is only taken in the direction of a higher timeframe and the trade may run for days? And what does the CCTR entry add to such a strategy?
**Higher timeframes under test** (fixed list, only finished candles are used):
- Trend: price is higher (lower) than 1 day, 7 days or 28 days ago, so only longs (shorts).
- Sweep: within the last 24 hours a finished 4-hour candle went through the previous day's high or low and closed back inside, trade in the direction it closed. The same with the high or low of the previous week or month.
**Entries**: the H019 rules, and every CCTR candle.
**Exits under test**:
- CCTR's own stop behind the tail: the trader's two targets, targets at 10, 50 and 100 times the risk, closed after 1 and 7 days.
- A stop that fits the higher timeframe, one average daily range (14 days) away: closed after 1 and 7 days.
**Compared with**: the same signals against the higher timeframe, and random entries on the same side 1 to 30 minutes later.
**Predicted outcome**: With the tight stop the direction hardly matters, because the average trade is stopped out long before a trend of days can help, so it still loses about as much as the fees. With the wide stop the result depends on the higher timeframe alone. The CCTR entry adds less than 0.01 %.
**Pass criterion**: average result per trade after fees above zero with t ≥ 3.5 (errors grouped by 4 weeks) after the video AND above zero before it, for the same direction, entries and exit. CCTR counts as useful in it only if it also beats the random entries by at least 3 standard errors in both periods.
**State**: **done-negative** (2026-12-19). Written before any result with a higher timeframe.
**Priority**: P0
**Result**: As predicted. With CCTR's own stop all 60 versions lose in both periods: −0.058 to −0.117 % per trade after the video, −0.031 to −0.165 % before it. The direction does matter for how far a trade runs: after a sweep of the previous week's or month's high or low 2.71 % of the trades reach 50 times the risk in its direction, 1.88 % against it. 4.8 % would be needed. The average trade is over after about 4 hours, even if it may run for 7 days. With a stop of one average daily range 4 of 20 versions are above zero in both periods, none of them with t ≥ 3.5. The best are those sweeps of weekly and monthly levels held for 7 days, +0.83 ± 0.47 % after the video and +0.58 ± 1.20 % before it. There CCTR adds −0.008 to +0.020 % to random entries in the same direction (t 2.0 at best). Checked with a second, slow calculation: 200 random signals, no difference.

### H027: Many CCTR entries inside one plan of the higher timeframe
**Question**: The higher timeframe gives the plan, and CCTR gives many entries for it. Most of them take the two quick targets, a few stay open and ride the plan (raised by Stephan, 2026-12-19). Do the quick targets pay for the failed tries, so that the few runners are the profit?
**Plans**: the five directions of H026. For the two kinds of sweeps a plan is one sweep with all CCTR entries of the next 24 hours in its direction.
**Entries**: the H019 rules, stop behind the tail.
**Exits under test**: half off at one average 5-minute range, then the stop goes to the entry. The other half (a) takes the second target at one average 10-minute range, (b) rides the plan for 7 days, (c) does half of each.
**Compared with**: one single trade per sweep. Market order when the 4-hour candle closes, stop one average daily range away, closed after 7 days.
**Predicted outcome**: The quick targets do not pay for the failed tries. About 70 of 100 entries are stopped out and cost their risk plus fees, which is more than the few runners bring. The sum per plan is negative, also where the single trade is positive.
**Pass criterion**: result per plan after fees above zero with t ≥ 3.5 (errors grouped by 4 weeks) after the video AND above zero before it, AND better than the single trade of the same plan.
**State**: **done-negative** (2026-12-19). Written before any result for this combination. Known from H026: the two quick targets alone lose in all five directions.
**Priority**: P0
**Result**: As predicted. Of 100 entries in the direction of a sweep of the previous week's or month's high or low, after the video and with exit (c), 66.5 are stopped before the first target. They cost 12.7 % of one position together. The 32.5 that reach the first or both targets bring 2.3 %, and the one that stays for 7 days 2.5 %. The sum is −7.9 %, so −0.079 % per entry (t −9.1). It would take four such runners instead of one. All 15 versions (five directions, three exits) lose: 0.075 to 0.096 % per entry after the video, 0.062 to 0.135 % before it. Per plan, 19.5 entries lose 1.54 ± 0.21 % of one position since the video and 0.51 ± 0.07 % before it (with fewer entries per plan). One single trade per plan with the wide stop makes +0.65 ± 0.46 % and +0.47 ± 0.88 %: by year −1.14 % (2022), +0.62 % (2023), +1.73 % (2024). That is not proven. All 1,959 single trades were calculated a second time with separate code, no difference.

### H028: The trader's remaining rules
**Question**: Which of the trader's rules does `cctr_trader` still leave out (asked by Stephan, 2026-12-19), and would one of them, or all together, make the entries pay for their fees?
**What is known already**: Time of day, volume, delta, open interest, round numbers and the 66 % level of bigger moves were inputs of the model in the study that picks the best signals. Its best tenth still loses 0.057 to 0.084 % per trade. They were never tested one by one, and the other rules below were not tested at all.
**Entries**: what `cctr_trader` takes, so the H019 rules and the retests of H024, with $22/$13 candles and the trader's two targets.
**Rules under test**, each alone (fixed list, nothing is tuned). "$100" means 0.2 % of the price, as at the time of the video.
- Which trades are taken:
  1. None when the next level ahead is less than $100 away.
  2. Only in the first hour of a session (from 00:00, 08:00 and 13:30 UTC).
  3. Volume dried up: in the last 5 minutes less than half of the usual volume (average of the last 4 hours).
  4. High volume: in the last 5 minutes more than twice the usual volume.
  5. Absorption: in the last 5 minutes the aggressive orders against the trade outweigh the others by 20 % of the volume or more, but price went less than half a 5-minute range against it.
  6. Trapped traders: open interest rose by 0.5 % or more in 30 minutes, while price moved less than one 5-minute range.
  7. Weak move into the level: price came one 5-minute range or more against the trade in 30 minutes, while open interest fell by 0.5 % or more.
  8. More levels: also round numbers, the 66 % level of the last bigger move, and the POC of the previous week and month.
- How a trade is managed:
  9. Rule 1, and a level that is nearer than a target takes its place: the first level ahead for the first target, the next one for the second.
  10. The stop follows behind every further CCTR candle in the direction of the trade: (a) with the trader's two targets, (b) with half off at the first target, while the rest runs until it is stopped, for up to 7 days.
- 11. Rules 1, 8, 9 and 10a together: everything the trader teaches that needs neither judgement nor missing data.
- The second half, closed the way the trader does it by hand (added after the results of rules 1 to 11, before any result for these). Half off at the first target, then the stop goes to the entry. The rest has no target and ends after 24 hours at the latest:
  12. Closed when the CVD turns: the aggressive orders of the last 5 minutes are, in sum, against the trade.
  13. Closed when the order book turns: 60 % or more of the orders waiting at the ten best prices on each side are against the trade (average of 10 seconds).
  14. The order book at the entry instead: only trades where 60 % or more of these orders are on the side of the trade.
  The order book data starts on 2023-02-01, so rules 13 and 14 have to pass in 2023 and in 2024 instead of before and after the video.
  15. Last, the fib levels of the last bigger move (61.8, 70.2 and 78.6 %) as more levels, with divergence or sweep. Added after the results of rules 1 to 14, before its own.
**Predicted outcome**: No rule changes the average trade by more than 0.02 %. It would have to be 0.085 %. All of them lose after fees.
**Pass criterion**: average result per trade after fees above zero with t ≥ 3.5 (errors grouped by day) after the video AND above zero before it, with at least 200 trades in each period.
**State**: **done-negative** (2026-12-19). Rules 1 to 11 were written before any result, rules 12 to 14 after the results of 1 to 11 and before their own.
**Priority**: P0
**Result**: Every rule loses after fees in both periods. After the video the average trade makes −0.082 to −0.090 %, against −0.086 % without any of the rules. The best change is +0.003 % (rule 6). Before the video it is −0.039 to −0.083 %, against −0.067 %. There the prediction was wrong for rules 7, 9 and 11, which were 0.021 to 0.028 % better. Nothing of that is left since the video. The order book, 2023 | 2024: rule 13 −0.090 | −0.091 %, rule 14 −0.085 | −0.089 %, without them −0.087 | −0.089 %. Rule 15, before | after the video: −0.069 | −0.086 %. Checked with a second, slow calculation: 750 of 750 trades identical.

### H029: Take only the best sixth of the signals
**Question**: The trader takes 16 to 20 trades a day, the rules find about 91 signals. So the trader leaves out about five of six (raised by Stephan, 2026-12-19). Does CCTR earn money when only the best ones are taken?
**What is known already**: No single rule of the trader is good enough as a filter (H028). A model that sees everything loses with its best tenth of all CCTR candles. New here: several confirmations at the same time, and picking among the signals that `cctr_trader` takes.
**Two ways to pick**, about 16 trades a day:
- (a) As the trader does it: the more confirmations at the same time, the better. One point each for a weekly or monthly level, two or more levels at the same price, CVD divergence, sweep, retest, absorption, high or dried up volume, open interest (trapped traders or weak move), first hour of a session, $100 of room to the next level, and the order book on the side of the trade (from 2023-02 on). Definitions as in H019, H024 and H028.
- (b) A model that sees all of this and everything from the study's model as numbers, trained on earlier years only, tested on 2022, 2023 and 2024.
**Predicted outcome**: The picked trades are at most 0.02 % better than the average signal. It would have to be 0.086 %.
**Pass criterion**: average result per trade after fees above zero with t ≥ 3.5 since the video AND above zero in each of the years 2022, 2023 and 2024, with at least 5 trades a day.
**State**: **done-negative** (2026-12-19). Written before any result for combined confirmations.
**Priority**: P0
**Result**: (a) More confirmations help, but far too little. Since the video a signal with one point makes −0.088 % after fees, with five or more (15 a day) −0.083 ± 0.002 %, with seven or more (0.8 a day) −0.078 ± 0.007 %. All signals together make −0.086 %. (b) The model's best sixth makes −0.080 ± 0.002 % in 2022 to 2024 and loses in each of the years (−0.068, −0.088 and −0.082 %). To break even, 49 of 100 trades would have to win instead of 25.
**Correction**: "16 of 91" compares two different things. 91 is the number of signals in 24 hours. One trade at a time, the rules make 56 trades in 24 hours (run034). In the two months around the video they make 14 to 18 in 8 hours and 17 to 22 in 10 hours, about as many as the trader. So the trader probably leaves out little.

### H030: How far do the trades run, and is the target just in the wrong place?
**Question**: How far does price run in the direction of the trade before it touches the stop, and is there any target that pays for the fees (raised by Stephan, 2026-12-19)? Is only the placement of the target wrong?
**What is known already**: The trader's two targets, 5, 10, 20, 50 and 100 times the risk and the next levels all lose (H020, H025, H028). A perfect exit at the very best price gains 0.53 % per trade, with random entries 0.51 %. New here: the whole distribution, every distance in between, other stops, and a target chosen for each trade.
**Entries**: the signals of `cctr_trader`. A trade runs for up to 7 days.
**Under test**:
- (a) The distribution of the best price before the stop, compared with random entries (same side, same stop distance, 1 to 30 minutes later) and with what the fees would need.
- (b) One target for all trades, with the trader's stop: 0.25 to 300 times the risk, 0.02 to 10 % of the price, and 0.25 to 50 times the 5-minute range. Half off at one target and half at another is the average of two of these, so it can't be better than the best of them.
- (c) Stop and target both fixed: stops from 0.05 to 5 % of the price, targets from 0.05 to 10 %.
- (d) A model that picks one of the targets of (b) for each trade, trained on earlier years only, tested on 2022, 2023 and 2024.
**Predicted outcome**: The distribution is almost the one of random entries. No target comes closer to zero than −0.07 % after the video, not even the best one picked afterwards. With wide stops the results scatter around minus the fees.
**Pass criterion**: average result per trade after fees above zero with t ≥ 3.5 (errors grouped by 4 weeks) after the video AND above zero before it, for the same placement. For (d): above zero with t ≥ 3.5 and above zero in each year.
**State**: **done-negative** (2026-12-19). Written before any result for these distances.
**Priority**: P0
**Result**: As predicted. (a) Since the video half of the trades run less than 0.089 % in their favour before the stop, one in ten more than 0.93 % and one in a hundred more than 8.9 %. The average is 0.518 %, for random entries 0.498 %. The best tenth of the trades holds 74 % of all run-up. (b) All 86 targets lose after fees in both periods: 0.085 to 0.095 % since the video, 0.054 to 0.100 % before it. The best one since the video, half a 5-minute range, is 0.0006 % better than the trader's two targets. Every target from 0.1 to 5 % of the price would have to be hit 1.8 times as often as it is. The highest gain before fees is 0.023 % (target 3 %), against 0.109 % in fees. (c) None of the 72 combinations of stop and target is above zero in both periods. Since the video all of them lose, the best one 0.054 ± 0.039 % (stop 2 %, target 5 %), which lost 0.239 % before the video. (d) With the model's targets the average trade makes −0.086, −0.089 and −0.088 % in 2022, 2023 and 2024, and −0.083 ± 0.009 % where the model expects a profit. Checked against the older code with two targets and three combinations of stop and target, 136,167 trades each: no difference.

### H031: Does a person's eye pick better CCTR trades than the rules?
**Question**: The rules can't show what a person sees on the chart. Are the signals that Stephan or the trader would take better than the average signal?
**What is known already**: Since the video the average signal makes −0.086 % after fees, and the best sixth of a model −0.080 % (H029). Single trades spread by 0.19 % (standard deviation), so with 50 picks a lead of 0.086 % is 3.2 times the standard error.
**Test**: Past signals of `cctr_trader` from 2021-12-09 to 2024-12-31 in random order. The chart stops at the signal and shows neither the date nor the price, so that nobody recognises the day. The person only says "take" or "skip", until there are at least 50 takes. The trades then run with the trader's stop and two targets. No result is shown before the last answer.
**Predicted outcome**: The picked trades are less than 0.03 % better than the average signal and lose after fees.
**Pass criterion**: the picked trades are better than the average signal with t ≥ 3, and their average result after fees is above zero.
**State**: queued. Stephan decides whether to do it.
**Priority**: P0

### H032: The sweeps of weekly and monthly levels without CCTR, on data they haven't seen
**Question**: In H026 and H027 one trade per sweep made money after fees. Is that real, or was it just the best of five directions?
**What is known already**: On Bybit's BTCUSD +0.65 ± 0.46 % per trade since the video and +0.47 ± 0.88 % before it. By year −1.14 % (2022), +0.62 % (2023) and +1.73 % (2024).
**Rules, unchanged from H027**: A 4-hour candle goes through the high or low of the previous week or month and closes back inside. Market order at that close, against the breakout. The stop is one average daily range away, and the trade is closed after 7 days. One trade per sweep.
**Data**: hourly candles are enough: Bitcoin before October 2019. No other coins: on 2026-12-20 Stephan made the goal Bitcoin only. The data of 2026 stays sealed.
**Predicted outcome**: The average is above zero, but smaller than on BTCUSD and not proven (t below 3).
**Pass criterion**: average result per trade after 0.11 % fees above zero with t ≥ 3 over all new markets together (errors grouped by 4 weeks), and above zero in more than half of them.
**State**: queued. It needs public hourly candles, and Stephan has to agree to the download. The quick check ([sweeps.py](../research/ideas/sweeps.py)) gives the same on BTCUSD, +$64 ± 46 per $10,000 since the video and +$45 ± 88 before it, and says **not proven**: at least 3,700 sweeps are needed, and Bitcoin has about 100 a year.
**Priority**: P1

### H033: Trapped traders from the trades alone
**Question**: Bybit's history has open interest only every 5 minutes. Can the trades alone show trapped traders (asked by Stephan, 2026-12-19), and are the signals with trapped traders worth more?
**What is known already**: Since the video, rule 6 of H028 (open interest up 0.5 % in 30 minutes while price stands still) made the average signal 0.004 % better, and absorption 0.003 %. Not tested: at which price the aggressive orders were filled, and open interest right at the signal.
**Definition** (fixed, nothing is tuned): Trapped is an aggressive order that was filled at a worse price than the price now: buys above it, sells below it. In a window of time the distance must be at least 0.02 % of the price ($10 at the time of the video). In a signal candle only the orders in its tail count, so those beyond its open. Their volume is divided by the usual 5-minute volume (average of the last 4 hours).
**Under test**:
- (a) Do the trades know it? All 5-minute windows between two values of open interest, 2020-08-03 to 2024-12-31. Open interest rises when new positions are opened and falls when old ones are closed. How often does it rise in the tenth of the windows with the most trapped orders, and how often in the others? And how often does a model that sees only the trades get the direction right, trained on earlier years and tested on 2022, 2023 and 2024?
- (b) The fifth of the `cctr_trader` signals with the most trapped orders against the trade, once by volume and once by share of the candle's volume. The limits come from the time before the video.
- (c) What exact open interest would add: only signals at most 30 seconds after a value of open interest. There its change over the last 5 minutes is known almost as exactly as on tick data.
- (d) Without CCTR: at the end of each window of 5 minutes, 30 minutes and 4 hours that belongs to the tenth with the most trapped orders on one side, a trade against that side, closed after the same time. All of them, and split by whether open interest rose or fell.
- (e) The signals of (c) whose candle holds at least half of the volume of those 5 minutes. There the change of open interest comes mostly from the candle itself. Added after the results of (a) to (d), before its own.
**Predicted outcome**: (a) The model is right in about 60 % of the windows, and open interest rises about as often with many trapped orders as without them. (b) and (c) The picked signals are at most 0.02 % better than the others. 0.086 % would be needed. (d) Less than 0.03 % before fees. 0.11 % would be needed.
**Pass criterion**: (a) right in at least 75 % of the windows in each of the three years. (b) to (d) average result per trade after fees above zero with t ≥ 3.5 (errors grouped by day) since the video AND above zero before it, with at least 200 trades in each period.
**State**: **done-negative** (2026-12-19). Written before any result, except (e), as noted there.
**Priority**: P0
**Result**: As predicted. (a) The model is right in 59.7, 60.0 and 57.2 % of the windows in 2022, 2023 and 2024. Always naming the more frequent direction is right in 54.4, 54.4 and 51.7 %. The sizes of the single trades add nothing. In the windows with the most trapped volume open interest rises less often than in the others, in 44.0 against 54.7 % since the video, so many of these orders close a position. By share of the volume it is 51.5 against 53.8 %. (b) Since the video the signals with many trapped orders make −0.082 ± 0.001 % after fees by volume and −0.086 ± 0.001 % by share, all signals −0.086 %. (c) Right after a value of open interest all signals make −0.091 ± 0.002 %, those with many trapped orders −0.085 ± 0.005 % when open interest rose and −0.090 ± 0.005 % when it fell. (d) All groups lose after fees in both periods. The highest gain before fees since the video is 0.027 ± 0.059 %. The reliable ones are 0.004 and 0.006 % (5 minutes, t 5.0 and 4.8), against 0.11 % in fees. (e) −0.090 ± 0.007 % when open interest rose, −0.090 ± 0.008 % when it fell. Checked with a second, slow calculation from the raw trades: 150 windows, 227 signals and 126 changes of open interest, no difference.

### H034: Trapped traders with real open interest on tick data, and liquidations
**Question**: Is the answer of H033 the same with open interest in steps of seconds, measured over exactly the time of the signal candle? And do liquidations help, the last of the trader's rules without a test (H013)?
**Data**: Tardis.dev recorded both for Bybit's BTCUSD, open interest since November 2019 and liquidations since November 2020. The first day of each month is free: 61 days of open interest (December 2019 to December 2024) and 49 of liquidations, 36 of them since the video. Two sample days were opened before this was written, only to check the data. Open interest changes every 2 to 9 seconds there and agrees with our 5-minute values.
**Under test**, on these days only:
- (a) Do the trades know it? In signal candles with many trapped orders in the tail (limit of H033), how often does open interest rise from the start of the candle to its end, and how often in the others? And how often does a model that sees only the trades get the direction right, on all reversal candles, trained before the video and tested after it?
- (b) The `cctr_trader` signals where open interest rose during the candle, where it also has many trapped orders in the tail, and the fifth with the strongest rise compared with the usual volume (limit from before the video).
- (c) The signals with at least one liquidation against the trade in the last 60 seconds (for a long trade: liquidated longs), and the half of them with the larger volume (limit from before the video).
**Predicted outcome**: (a) Open interest rises in 50 to 60 % of the candles with many trapped orders, and the model is right in about 60 %. (b) and (c) The signals are less than 0.03 % better than the others. About 0.09 % would be needed.
**Pass criterion**: (a) right in at least 75 % of the candles. (b) and (c) since the video better than the other signals with t ≥ 3, and average result after fees above zero. The sample is small (about 3,300 signals since the video), but a lead of 0.09 % would show: with 300 trades the error is about 0.011 %.
**State**: **done-negative** (2026-12-19). Written before any result.
**Priority**: P0
**Result**: The trades know even less than predicted, the rest is as predicted. Until 2022 the recorded open interest follows the trades within a second, in 2023 and 2024 it is 5 to 8 seconds late. That delay was taken out (best fit with the volume). December 2019 (one value a minute) and two days without any recorded liquidation were left out. (a) Since the video open interest rises in 57 % of the `cctr_trader` candles with many trapped orders and in 51 % of the others. The model is right in 52.8 % of 17,015 reversal candles, always naming the more frequent direction in 50.2 %. (b) Since the video, after fees: all signals on these days −0.079 ± 0.004 %, open interest rose −0.077 ± 0.005 %, many trapped orders and open interest rose −0.084 ± 0.008 % (263 trades), the fifth with the strongest rise −0.070 ± 0.008 %. Read without taking out the delay, or only for candles of 30 seconds and more, these three make −0.072 to −0.085 %. In 2022 alone, where open interest is exact to 1 or 2 seconds, they make −0.042 to −0.069 % and all signals −0.068 %. (c) With a liquidation against the trade in the last 60 seconds −0.082 ± 0.013 % (223 trades), the larger half −0.078 ± 0.019 % (95), within 5 minutes −0.077 ± 0.009 % (541). Corrected on the same evening: the first version used the time of the recording, which was 4 to 9 hours late from May to September 2021, and counted duplicates. It had −0.085, −0.080 and −0.078 %. Checked with a second, slow calculation from the raw files: 591 values, no difference.

### H035: The touch of a weekly or monthly naked POC as the bigger signal
**Question**: The POC is the price with the most volume of a week or month. It is naked until price trades there again. Does price turn at the first touch, by enough to pay the fees, and do CCTR entries at that moment help (asked by Stephan, 2026-12-19)?
**What is known already**: The POC of the previous week and month as one more level for CCTR doesn't help (H028, rule 8, −0.085 % per trade since the video). Not tested: the touch as a signal of its own, held for days.
**Definition** (fixed, nothing is tuned): Weeks from Monday, calendar months, UTC. Volume in steps of $10. Only the first touch after the week or month has ended counts. The trade goes back to the side price came from: long when price falls onto the level, short when it rises to it.
**Groups**: (a) weekly, (b) monthly, (c) both, only those untouched for at least 7 days after their week or month.
**Entries**: (1) market order at the touch, (2) market order at the close of the 4-hour candle of the touch, only if it closes back on the side price came from, (3) at the touch, but in the other direction (price breaks through).
**Exits**: as in H027, stop one average daily range (14 days) away, closed after 1 day and after 7 days.
**With CCTR**: the H019 signals of the next 24 hours in the direction of (1), with the trader's stop and two targets, with the trader's stop and 7 days, and with the wide stop and 7 days.
**Compared with**: the first touch of made-up levels, the same POCs moved up or down by a random 1 to 8 %, 200 for each. If those do as well, the POC is not the reason.
**Predicted outcome**: Entries (1) to (3) are within 2 standard errors of zero after fees and of the made-up levels. CCTR with its own stop loses about as much as its fees.
**Pass criterion**: average result per trade after fees and funding above zero with t ≥ 3.5 (errors grouped by 4 weeks) since the video AND above zero before it, AND better than the made-up levels in both periods.
**State**: **done-negative** (2026-12-19), the monthly POC stays a lead. Rules written before any result. The share of made-up sets and the results without the best trades were added after it.
**Priority**: P1
**Result**: Nothing passes. 314 of 335 POCs were touched, weekly ones after 0.6 days (median), monthly ones after 3 days. After fees and funding:
- Weekly, entry (1), held for 7 days: −0.03 ± 0.38 % since the video (154 trades), −0.71 ± 0.57 % before it (104). Waiting for the 4-hour close doesn't help (−0.15 ± 0.62 % since the video).
- **Monthly, entry (1), held for 7 days: +1.67 ± 0.76 % since the video (35 trades, t 2.2) and +0.58 % before it (21).** All 56 together +1.26 ± 0.77 % (t 1.6), without the best five +0.06 %. By year since the video +1.74 % (2022), −0.04 % (2023), +3.15 % (2024). Here the prediction of at most 2 standard errors was wrong. Of 200 sets of made-up levels 6 % do as well over all years. It is also the best of 18 combinations, so this can be luck.
- Monthly, closed after 1 day: +0.81 ± 0.43 % since the video, −0.58 % before it.
- Untouched for 7 days or more, held for 7 days: +0.60 ± 0.83 % since the video, −0.85 % before it.
- CCTR with the trader's stop and targets, since the video: −0.090 % after a weekly touch, −0.084 % after a monthly one, all signals −0.085 %. With the wide stop it makes +2.16 ± 0.88 % after a monthly touch (785 signals, but only from those 35 touches) and −0.42 % before the video.
Checked with a second, slow calculation: 314 of 314 trades identical.

### H036: nPOC, reaction, pullback to 66 %, then the CCTR entry
**Question**: Price touches a naked POC, turns, and comes back to 66 % of that reaction. Is a CCTR entry there worth its fees (Stephan's idea, 2026-12-19)?
**What is known already**: The touch alone doesn't pass (H035). Zone-fib (H016) has the same shape with all kinds of levels, near targets and extra conditions. It gained 0.016 % per trade before fees.
**Definition** (fixed, nothing is tuned; for a touch from above, the other side is the mirror image):
1. First touch of a naked POC, as in H035. Daily ones are added, for more trades.
2. Reaction: from the lowest price E since the touch, price rises to H by at least 0.1, 0.25 or 0.5 average daily ranges (three sizes). A new low before the pullback starts the search again from there. The setup is dropped when price is one average daily range beyond the POC, or after 7 days.
3. Pullback: price falls back to H − 0.66 × (H − E).
**Entries**: (1) the first CCTR candle in the direction of the reaction after that, as long as price stays between E and H, market order, (2) without CCTR, a limit order at the 66 %.
**Stops**: behind the tail of the CCTR candle (only entry 1), or behind E.
**Targets**: H, or one more reaction beyond H (H + (H − E)), both with limit orders, or none. Every trade ends after 7 days.
**Compared with**: the same steps at made-up levels (the POCs moved by a random 1 to 8 %).
**Predicted outcome**: None of the 81 combinations passes. With the tail stop the trades lose about 0.08 %. With the stop behind E they lose 0 to 0.1 %, and the nPOC is no better than made-up levels.
**Pass criterion**: average result per trade after fees and funding above zero with t ≥ 3.5 (errors grouped by 4 weeks) since the video AND above zero before it, AND better than the made-up levels in both periods, with at least 30 trades in each.
**State**: **done-negative** (2026-12-19). Written before any result.
**Priority**: P1
**Result**: As predicted, none of the 81 combinations passes. The best t since the video is 0.3. Only 4 are above zero after fees in both periods, 3 of them with 28 monthly trades or fewer since the video. The fourth (daily, smallest reaction, limit order, no target) makes +0.016 ± 0.075 % since the video. With the middle reaction (0.25 average daily ranges), target H, after fees since the video | before it:
- CCTR, stop behind its tail: daily −0.076 | −0.011 %, weekly −0.094 | −0.024 %, monthly −0.097 | −0.024 %.
- CCTR, stop behind E: daily −0.123 | −0.026 %, weekly +0.025 ± 0.143 | −0.072 %, monthly −0.373 ± 0.286 (31 trades) | +0.315 % (17 trades).
- The limit order at 66 % reaches H before E in 32 % (daily), 35 % (weekly) and 33 % (monthly) of the cases. A coin flip would reach it in 34 %, because H is about twice as far away as E.
- Since the video only 32 of 81 combinations are better than the made-up levels.
Checked with a second, slow calculation: 287 values, the largest difference is 0.0014 % (rounding).

---

## P1 — New strategy: liquidity-sweep range fade

### H-RANGE-SFP: SFP + divergence range fade beats naive range fade
**Question**: At a zigzag range boundary, does fading only the sweeps (SFP: wick pierces boundary, closes back inside) that ALSO print a momentum divergence (CVD/OI) — and scaling out at internal-structure pivots toward the opposite boundary — produce positive expectancy where the old naive "boundary-test + volume + absorption/aggression" fade does not?
**Rationale**: Major pivots see a couple of fakeouts before the real move; the sweep that shows divergence is the high-probability reversal. The old `range_trading` faded any boundary touch with no sweep/divergence gate and closed 100% on the first TP (bar-wrapper had no partial-close support).
**Predicted outcome**: Far fewer trades than naive fade, higher per-trade expectancy, smaller MaxDD; laddered partial closes realize internal-structure targets before the opposite boundary.
**Pass criterion**: expectancy > 0 AND trade count ≥ 50 AND Calmar > 1.0 on a 2-week sanity window, then re-evaluate on H2-2024.
**Implementation**: rewrite of [range_trading.rs](../shared/strategy_core/src/strategies/range_trading.rs) (OHLCV / `BarOrderStrategy`). Reuses `DivergenceDetector` + `TentativeDivergenceDetector` (divergence-on-the-sweep) and `find_bar_offset` for series sampling. Overlays published Rust→Redis→finplot (zigzag/range via `pivot:` stream, SFP+divergence via `zone:` stream, entries/exits via `signal:` stream).
**New params** (this experiment authorizes them):
- `div_sources: Vec<String>` (default `["cvd","oi"]`) — sources that may confirm the sweep (any one firing enters).
- `sl_buf: f64` (default 0.001) — stop-loss buffer beyond the sweep wick.
- `break_pct: f64` (default 0.002) — close-beyond-boundary fraction that voids the range (range-break filter).
- `fallback_to_mid: bool` (default true) — if no internal pivots between entry and target, use the range midpoint as the single intermediate TP.
- (retained: `vol_period`, `zigzag_dev`, `zigzag_depth`.)
**Required wrapper change**: `BarOrderStrategy` gains partial-close support (reduce-only market, mirroring `CctrStrategy::submit_partial_close`) — without it TP legs silently close 100% on the first leg (bar-wrapper instance of the known partial-close bug).
**State**: **done-negative** (2026-12-19) for the strategy as it is.
**Evidence**: run022 (2019-10 to 2024-12, with fees) lost $230 on 2,026 trades of $100. Before fees each trade made −0.001 ± 0.025 %. The quick check says **dead**: since July 2022 −$16.45 ± 2.89 per $10,000 after costs. The exit that was best before that loses $13.13 ± 11.19 afterwards, and a filter finds nothing. The [plan for sweeps](design/sfp_research_plan.md) is a separate question.
**Again with all rules** (H040, 2026-12-20): run022 had no open interest, and the exchange refused every order that should have closed a part at a target inside the range (fixed). The quick check has both: −$8.50 ± 1.61 per $10,000 on 3,813 trades, **dead** as well. The rules, an example and the results are in [docs/RANGE_TRADING.md](../docs/RANGE_TRADING.md).
**With the ranges Stephan trades** (H041, 2026-12-20), so smaller ones too, and renewed once price has left them: a close more than 0.2 % beyond an end breaks the range. That is `break_pct`, which the strategy only writes into a label. Swings from 0.5, 1, 2 and 4 % lose $8.82, $8.06, $8.64 and $25.50 per $10,000, **dead** except for the 165 trades with 4 %, which prove nothing. From 2 % on price turns by $29 ± 9 within 4 hours. Closing there without a stop made +$38 ± 13 until June 2022 and −$9 ± 12 since.
**With the value area of a volume profile as the range** (H042, 2026-12-20, Stephan's idea): the last finished day, week or month, candles of 1, 5 and 15 minutes and 1 hour, a trade to the other side. Eleven of twelve versions lose. Two are **dead**, the others have too few trades to tell, but with hindsight their best exit only has a t of 1.2. The reason: price reaches the other side as often as after random entries with the same stop and target (day 28 to 48 % against 27 to 47 %, week 16 to 24 % against 16 to 27 %, month 4 to 8 % against 6 to 10 %). The same goes for returns without a divergence, for 28 days instead of 7, and nearly for the POC as the target.
**Which returns reach the POC or the other side** (H043, 2026-12-20, Stephan's question): mostly those with a near target and a far stop, which is worth nothing. Of about 100 other facts five set them apart, on daily and weekly areas, before and after July 2022: the candle that returns has almost no wick on the outer side (below for a long), price is on the right side of the VWAP since Monday, the other side hasn't been touched since the profile was finished, price had closed outside (not only a wick), and the volume outside was below usual. Divergences, the flash of the trap indicator, the last swing and funding make no difference. With at least four of the five 64 % reach the POC of the day (60 % by chance) and 60 % that of the week (54 % by chance). The day still loses $4.10 ± 3.51 since July 2022. The week, starting on any weekday, makes +$19 ± 8 on 2,142 trades (+$26 ± 13 before July 2022, +$11 ± 10 since). That is **not proven**, because the signs were chosen with all years known. The fair test chose them on daily areas of one period and measured them on weekly areas of the other: +$17 ± 13 with most signs, −$12 ± 5 with the fewest. One account of $10,000, split over the seven areas, would have made 11 to 13 % a year with a deepest fall of 9 to 17 % of the $10,000 at the exits (Calmar 0.7 to 1.2; with open trades valued every minute 0.79 instead of 0.87 for 15-minute candles, Sharpe 0.87). The rule is fixed now and waits for new prices.

---

## Dropped

| | Question |
|---|---|
| H004 | CCTR without any of its confirmations |
| H005 | Larger short trades and smaller long trades |
| H006 | Nearer targets for trades at daily levels |
| H007 | No long or no short trades at certain hours |
| H008 | No trades when the ranges suddenly shrink |
| H009 | Stop trading after fewer losses in a row |
| H010 | Candles of another size |
| H011 | No trades against the funding rate |
| H012 | A wider stop |
| H014 | No long trades near the top of a bull market |

Dropped on 2026-12-19. All ten tune the older CCTR, to get more out of profits that only existed because no fees were charged (see the first note at the top). The quick check of [run011](exports/run011/) covers them: after fees none of 232 exits earns more than random entries, so neither a wider stop nor nearer targets help. A model that knows side, hour, ranges, funding and the way to the last highs and lows doesn't find a better tenth either (−$8.45 ± 0.49 per $10,000). For CCTR as the trader teaches it, H021, H022, H028 and H029 gave the same answer. The full text is in git: `git show 245db04:experiments/hypotheses.md`.

---

## Anti-hypotheses (questions explicitly not worth running)

- **"Tweak this one number and see what happens"** — without a predicted outcome, this is param-snooping. Always specify what you expect FIRST.
- **"Add a new indicator"** — already 11k unique label combinations. Any added param needs to KILL one too, net-neutral count.
- **"Re-run with slightly different dates"** — burns 3h compute for noise. Use walk-forward instead.
