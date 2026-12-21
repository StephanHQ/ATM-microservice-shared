# SFP Edge Research Program — BTC-only, Bybit BTCUSD-INVERSE

> **Status:** APPROVED 2026-07-16. Execution is phase-by-phase, one fresh chat per phase.
>
> **How to pick this up in a new chat.** Each phase below is self-contained: goal → steps (with file
> paths) → kill criterion. Start by reading this file, then `git log --oneline -5` and
> `./scripts/bt/bt.sh status`, then begin at the first phase whose gate is not recorded as passed in
> the **Progress log** at the bottom. Append your phase's outcome to that log before finishing —
> **it is the handoff contract between sessions.**
>
> **Do not skip Phase 1.** Phases 2-5 are invalid on the current tape.

**Verdict up front: don't start the SFP study yet. 131 GB of your 165 GB trades catalog is fabricated,
it sits inside the exact window that produced your only passing walk-forward, and every flow feature
(CVD/OBV/delta/volume) in that window is fiction.** Everything below is ordered around that.

## Context

You asked to study SFP events for an edge, automate it into a backtested strategy, and check disk
space for order-book data. Six things I verified this session reorder the answer.

**1. You don't have kline data — you have raw tick-by-tick trades**, 2019-10-01 → 2026-06-15, 2,450
days. No OHLCV catalog exists; bars are aggregated in-engine.

**2. The tape is broken.** Measured directly:

| Day | Rows/day | Trades/sec | Tuple dup |
|---|---|---|---|
| 2024-06-15 (clean) | 54,432 | **0.6** | 1.1× |
| 2026-03-15 (clean) | 57,397 | **0.7** | 1.0× |
| **2025-08-14** | **69,292,676** | **802** | **59.2×** |
| 2025-10-10 | 53,114,298 | 615 | 29.2× |

2025-05 → 2025-12 runs 248–951 MB/day; every other month in 6.7y runs 2.5–55 MB/day; 2026 snaps back
to 4.4. That window is **131.2 GB**. On 2025-08-14, 5,000 rows share **2 timestamps and one aggressor
side**. Every `trade_id` is unique — they're UUID v5, *derived at ingest*, not from the exchange — so
`df.unique()` returns zero duplicates and the gap check passes. **Coverage ≠ validity.** Dedup does
not rescue it: that day collapses ~31× on `(ts, price, size, side)` and still runs ~26 trades/sec
against a 0.58 baseline. It must be re-ingested.

**3. The corruption is your walk-forward test set.** run011 (train, 2019-10→2024-12, clean) → Calmar
**1.43**. run012 (test, 2025-01→2026-04, 8 of 16 months corrupt) → Calmar **17.19**. That's H001's
`oos_ratio = 12.05`. Clean 2026 bleeds −$14k. **The strategy makes spectacular money exactly where the
tape is duplicated and loses money everywhere it's clean.** run014–018 span the same window, so the
H010 TR-sweep finding is contaminated too.

**4. Bybit never stopped publishing book data.** The downloader's docstring says it stopped after
2025-08-20. It didn't — Bybit **renamed `ob500` → `ob200` on 2025-08-21**. `ob500` = 2023-01-19 →
2025-08-20; `ob200` = 2025-08-21 → **today**. I fetched a 2026-07-10 `ob200` file: the parser reads
only `type`/`ts`/`data.b`/`data.a` and never touches the topic string, so it parses unchanged. Your
local book ends at exactly the last `ob500` file — which is why this looked like an upstream stop.

**5. The book path has never been switched on.** `--book-catalog` defaults to `None` and nothing
passes it. The headline $1.02M / 64% WR / 44% DD contains **zero order-book information**; "absorption"
silently used a candle-delta fallback in every published run.

**6. TR bars are dollar-thresholded, not tick-count.** `price_move >= tt` where `price_move = price -
self.open` ([trend_reversal.rs:71](../../services/nautilus_service/src/actors/fsm/trend_reversal.rs#L71)).
"44×26" means **$44/$26**. CLAUDE.md says ticks. A $44 bar is 44bp at $10k BTC and 4.4bp at $100k —
**a 10× drift in what "one bar" means across your sample**, unrelated to the corruption and unrecorded.

**Your decisions:** BTC-only. Levels = zigzag + session/daily + market-profile (no round numbers).
Fix blocking bugs only. Book download now, in parallel. Repair tape first.

### The honest problem statement

SFP is folklore — no peer-reviewed study exists, and the one blog claim I found publishes no
methodology. Worse, the existing detector is circular: `bullish_sfp` = `low < s.price && close >
s.price` **conditions on the very close it claims to predict**. And the prior from your own run012
archive: `has_sfp` expectancy $26.07 (n=3,708) vs $24.47 (n=14,093) → **t = 0.085**; the sign flips
*negative* in every normalized metric; **MDE ≈ $53 against a $24.81/trade edge — the noise floor is
2.1× the signal.** Every past "SFP helps" intuition was unfalsifiable in both directions.

**The most likely outcome is a well-powered null. That is a real, valuable answer.**

---

## Phase 0 — Disk + book download *(30 min human, then unattended)*

**Your literal question: you don't have a disk problem, you have a garbage problem wearing one.**

| Action | GB |
|---|---|
| Current free | 258.0 |
| Delete `data/custom.old_fsm587d30d7_20260618_131814` | +4.6 |
| Delete stale `exports/` debug logs (4 files, 378–612 MB) | +2.1 |
| Quarantine + drop corrupt `trades/` 2025-04 → 2025-12 | **+131.2** |
| Re-ingest same window clean (~275 d × ~30 MB) | −8.0 |
| Book re-download, rich projection (1,273 d) | −60.0 |
| **Free after Phase 1** | **~328** |

Book sizing is measured from your real ZSTD ratio (4.72×, from `2024-06-15.parquet`: 770,177 rows × 8
cols = 10.4 MB) → **+28 columns ≈ 47 MB/day ≈ 60 GB**. Zips stream and delete per-day
(`--delete-zip-after-parse` exists) so **peak transient is ~1 GB, not 103**.

**Steps** (all in [bybit_orderbook_downloader.rs](../../services/nautilus_service/src/bybit_orderbook_downloader.rs)):
1. `day_url()` (:272-274) and `zip_path_for()` (:280) hardcode `"ob500"` → make it date-keyed
   (`ob500` < 2025-08-21, else `ob200`). **No parser changes.**
2. Rewrite `LiveBook::snapshot()` (:487) — the only real work. Keep the 8 scalars; add per-side
   resting depth in bps buckets (±1/2/5/10/25/50/100) + top-5 raw levels. The full L2 is already
   reconstructed in RAM at `apply_snapshot`/`apply_delta` (:456-484) and thrown away one line later.
3. Write to `data/book_v2/`; leave the existing 10.3 GB intact until validated.
4. Run **one day**, measure, then launch 1,273 days overnight.
5. **Free win while it downloads:** pass `--book-catalog` against the existing 10.3 GB and A/B it.
   Costs 0 GB and tells you whether book data moves absorption at all.

**Kill:** one day > 120 MB → narrow the projection (1,273 × 120 MB = 154 GB is too tight).

---

## Phase 1 — Tape repair *(BLOCKING, ~1 week)*

**This is the whole project until it's done. It may end the project.**

1. **Quarantine, don't delete.** `mv` 2025-04-01 → 2025-12-31 to `trades.corrupt_20260716/`.
   Verify the replacement, *then* drop.
2. **Root-cause before re-ingesting** — if the defect is in the pipeline, re-running reproduces it.
   Note 2025-05 is corrupt with **no** file fan-out (1 file, 288 MB), so "too many files" isn't the
   mechanism. Start at `catalog_builder` + `pipeline/`, and at the UUID v5 `trade_id` minting.

   > **Leading hypothesis (from session memory, 2026-05-16):** a multi-asset push recorded *"All 6
   > pairs re-ingested from 2025-06-01 with RPI flag."* **The corruption window (2025-05→2025-12) is a
   > near-match to that re-ingest range.** A re-ingest that **appended instead of replacing** would
   > produce exactly this: same economic content, fresh UUID v5 ids per copy, no gaps, no
   > `df.unique()` duplicates. **Check the resume/append path first.**
   >
   > Caveat, measured: **no `trade_id` anywhere ends in `'R'`** (0% across 2024-06-15, 2025-03-15,
   > 2025-05-15, 2025-08-14, 2025-10-10, 2026-01-15, 2026-03-15 — all plain 36-char UUIDs), so the RPI
   > encoding itself was reverted or never shipped; the duplicated rows may have outlived it. Also:
   > 2025-08-14 and 2025-10-10 share an **identical first-file row count of 1,864,136** — look for a
   > fixed writer batch/chunk size.
3. **Re-ingest** from `public.bybit.com/trading/BTCUSD/`. Expect ~8 GB out (275 d × ~30 MB).
4. **Tape-integrity assertion (~20 lines, highest-ROI code in the repo).** Add to
   `historical_aggregator` **and** `scripts/bt/bt.sh` pre-flight, per day:
   ```
   rows / n_unique(ts_event, price, size, aggressor_side) < 1.15   # clean: 1.03–1.09
   unique_trades_per_sec                                  < 5.0    # clean: 0.58–0.66
   n_distinct_ts_per_5k_rows                              > 500    # clean: 1700–2500; corrupt: 2
   ```
   Either of the first two catches this in 2025-05 instead of 14 months later. **Key on the tuple —
   `df.unique()` and the gap check both pass clean on this data.**
5. **Fix the 2019-10-01 prefix orphan.** The 50,000-row file is a strict prefix of the 93,598-row
   full-day file with an identical first `ts`; `historical_aggregator/main.rs:441-443` asserts day
   files don't overlap — false. `cum_delta`/`obv` never reset, so this injects a **permanent constant
   CVD/OBV offset across all 6.7y**.
6. **Disarm the fill model.** `ThreeTierFillModel::get_orderbook_for_fill_simulation`
   (`vendor/…/fill.rs:683-737`, since removed)
   builds a synthetic book of 50 @ best + 30 @ ±1 tick + 20 @ ±2 ticks = **100 contracts total**, and
   is the only model there with no `unlimited_liquidity()` backstop. On inverse BTCUSD 1 contract =
   $1 → **$100 of liquidity per fill** against `risk_pct=0.01` sizing. Compounding:
   `backtest_runner.rs:331` calls `new(1.0, 0.0, seed)` — **`prob_slippage` hardcoded to 0.0**, and the
   arm drops `trade_qty`/`size_slippage_factor` that the `probabilistic` arm consumes. **run013 ran
   with *less* slippage than baseline while PnL fell 5,236×.** The proof it's size truncation, not
   slippage: `avg_winner` ÷3210 and `avg_loser` ÷3161 — **both shrank by the same factor**; adverse
   slippage makes losers *bigger*.
   → Mark run013 `state="invalid"`; **reopen H003 as UNTESTED** (its criterion is `pnl>0 AND
   Calmar>1.0`; run013 gives $84.36 and Calmar 2.07 — **one naive `bt.sh finalize` from a
   done-positive on a bug**); hard-bail `three_tier`/`size_aware` in `build_fill_model`; add a
   `volume_sensitive` arm; add to WORKFLOW.md H003: *">5× divergence from baseline is a BUG, not a result."*
7. **The re-run that decides the premise.** Re-run run012's exact window on repaired tape.
   **Pre-registered prediction: Calmar collapses from 17.19 toward 1.43 or below; `oos_ratio=12.05`
   evaporates; H001 never passed.** One 2-3h backtest, worth more than the study that follows.

**Kill:** if re-ingested 2025 still exceeds 5 trades/sec after dedup, the corruption is at Bybit's
source, 9 months are **permanently lost**, and the clean sample is 2019-10→2024-12 + 2026-01→2026-06.
That shrinks the holdout to ~166 days — **learn this in week 1, not week 6.**

---

## Phase 2 — Make the event universe visible *(BLOCKING, 2-3 days)*

**You have never observed a sweep that didn't become a trade.** Zone events are Redis-only
([redis_publisher.rs:272](../../services/nautilus_service/src/redis_publisher.rs)); `write_per_trade_csvs`
drains only the `signal:` stream. That's selection on the dependent variable; no backtest fixes it.

1. **The flat-gate bug — ~5 lines, fix first.**
   [range_trading.rs:363](../../shared/strategy_core/src/strategies/range_trading.rs#L363) reads
   `if signal.is_none() && matches!(state.position, PositionState::None) {` and **both
   `push_sweep_event` calls (:377, :400) are nested inside it.** So any sweep while a position is open
   emits no event — and the censoring is **differential and anti-correlated with the mechanism**: a
   `no_div` sweep opens no position so successors keep emitting, while a `div` sweep opens one and
   suppresses every subsequent sweep of that boundary. That biases exactly the `E[r|div]` vs
   `E[r|no_div]` contrast H-RANGE-SFP asks. The strategy's own docstring says "price typically prints
   a couple of FAKEOUTS before the real move" — those 2nd/3rd sweeps are what the census discards.
   → Hoist above the guard; add `in_position` to `zp_flags` so the censored subpopulation is recoverable.
2. **Redefine the event: POKE, not close.** `sweep(level, T) := first tick trading beyond a level the
   engine already held at T`. This breaks the circularity. Anchor **T = sweep bar** and write it down;
   `reclaim_bars` is an *outcome*, reportable, **never a stratifier** (fast reclaim *is* a positive
   forward return — stratifying on it is tautological).
3. **Three arms, not two.** `close < top` already implies `!broke_up`, so that term is dead code.
   Emit on `high >= top` with independent `reclaimed` / `broke` booleans, exposing **limbo**
   (`top <= close <= top*1.002`) — currently unsampled and arguably the most informative control.
4. ~~**Ban `sfp_depth`.**~~ **RESOLVED 2026-07-17 — CCTR-only, out of Phase 2's scope, and the
   premise ("no structural story produces that") is FALSE.** `sfp_depth` does not exist in
   `range_trading` at all — it is CCTR-only (`cctr_common.rs:296`, `cctr.rs`, `cctr_zone_fib.rs`,
   `types.rs`). The range-SFP census never carried it, so there was nothing to ban; the standing rule
   is only *don't add it, don't stratify on it*.

   **The 29× anomaly now has a traced, deterministic mechanism.** Four zigzags (d30/50/100/200) feed
   ONE shared, un-deduplicated swing deque capped at 80 *globally*. Their pivot sets are approximately
   **nested** — a bar that is the extremum over ±100 is necessarily the extremum over ±15 — so one
   physical price is emitted by several depths. Confirmation fires at bar `k_next + 1 + d`, so the
   deeper copy of the same price is pushed **later**, and `bullish_sfp`/`bearish_sfp` use
   `.iter().rev().find(..)`, which returns the entry nearest the back. **`sfp_depth` therefore means
   "the deepest zigzag that also confirmed this level", not "which depth produced it"** — and the
   monotone d200 > d100 > d50 > d30 ordering is exactly the confirmation-lag ordering. d30 wins only
   for minor swings no deeper zigzag confirmed: the measured 1.7% residual. Semantics recorded at
   `cctr_common.rs:296`.

   The deque fix is **deferred**: deduplicating it also shifts `level_count` and `build_label`'s
   `.take(3)`, renaming every label bucket and breaking comparability with run012-018. It needs its
   own hypothesis ID and run.
5. **Persist to Parquet from the engine, not Redis.** The zone stream is `MAXLEN ~1_000_000` and
   `view.sh` actively clears streams between runs. Racing a cleanup script for your primary research
   artifact is [CLAUDE.md](../../CLAUDE.md) bug #4 again. Reuse the schema in
   `common/redis_streams.py:452`; add export to `bt.sh finalize`.

**Level universe** — all exist as causal indicators, reuse them:
[zigzag.rs](../../shared/indicators_core/src/zigzag.rs) (baseline arm),
[prev_day_levels.rs](../../shared/indicators_core/src/prev_day_levels.rs) (PDH/PDL/PDEq),
[naked_poc.rs](../../shared/indicators_core/src/naked_poc.rs) (21,637 NPOCs precomputed),
[untouched_open.rs](../../shared/indicators_core/src/untouched_open.rs).

**Kill:** count **distinct range episodes**, not sweeps. **Kill if < 150 episodes over the clean
sample.** Raw event count is a useless gate — at `zigzag_dev=1.0/depth=10` on 1m bars sweeps run
10–50/day, so any "<60 events" bar never fires.

> **CORRECTION 2026-07-17 — "identity is already in the payload as `fib_lo`/`fib_hi`" is WRONG, and
> the error runs the wrong way.** `fib_lo`/`fib_hi` are read from `active_range_bottom`/`_top`, which
> **ratchet**: `main_high` only ever widens the top, `main_low` only ever widens the bottom. One
> economic range that widens six times mints **six distinct tuples**. Counting distinct tuples
> therefore **OVERCOUNTS** episodes — so the `<150` kill **fails open**, i.e. it passes on a sample
> that should have stopped the program. The same defect **under-clusters** Phase 3's SEs, which is
> precisely the anticonservative-SE failure this plan names as "the likeliest route to a false positive".
>
> Fixed by emitting the *ingredients* rather than guessing a rule in Rust: `episode_seq` (bumped only
> when a boundary **narrows** or first appears — a ratchet can only widen, so a narrowing is
> unambiguous evidence of a new range), `range_widen_seq`, `top_set_ts`, `bot_set_ts`. **Validate the
> episode rule against the census before applying the kill.** Note "increment on every `range_top`
> emission" would also have failed: `zigzag_range.rs:230-245` re-emits `range_top` on every widen.

---

## Phase 3 — The event study *(3-5 days, ~1/100th of a backtest)*

**Discovery window: 2019-10-02 → 2024-12-31 only.** Holdout sealed *before* this phase runs.

**Build the missing primitive** (~150 lines polars): nothing computes `r(t+k)` from an arbitrary
timestamp. **Do not build a second bar pipeline** — export the engine's own bars. Events are
close-labelled (`bar.ts_event`) and polars `group_by_dynamic` defaults to `label='left'`; get it wrong
and `P(T)` is the close of the bar *after* the sweep — **~17bp of BTC σ at k=5, larger than any
plausible effect, in the favourable direction.** This repo already shipped a fix for this bug class (`1ff8087`).

**Primary statistic: triple-barrier first-passage, not `E[r(t+k)]`** — expectancy is a functional of
the joint MFE/MAE distribution, and it's evaluable with no strategy at all. You cannot have all three
of {tick-exact MFE/MAE, reclaim-window-as-a-column, one pass}: **store 1-min forward OHLC for 240 min
per event** (~2-3 GB), accept bar-approximated MFE/MAE, and every window becomes computable offline.

**Four control arms, one pass:**

| Arm | Definition | Why |
|---|---|---|
| C1 | Level touches that did **not** sweep | |
| C2 | Sweeps that did **not** reclaim + limbo | the mechanism control |
| **C3** | **Near-miss** — price returns within ε of a held level, doesn't exceed it | **the only arm isolating the sweep** |
| **C4** | **Placebo** — random offsets from real levels, same geometry, no structure | if C4 ≈ real, the level ontology is decoration |

**C3 is mandatory.** Every level is by construction a local extreme that already retraced; hour/vol
matching can't capture that, so a plain random-time control is **biased toward showing a difference**
and you'd credit generic post-extreme reversion to SFP.

**Statistics — the part that decides whether this produces knowledge:**
- **Effective n is EPISODES, not sweeps.** Six sweeps of one `range_top` share one boundary, one
  regime, one price. **Cluster SEs on `(fib_lo, fib_hi)`**; report naive and clustered side by side
  and expect 3–7× divergence. Denominate every gate in episodes. This is the likeliest route to a
  false positive.
- **Stationary block bootstrap (Politis-Romano), block ≈ 1 week**, ~40 lines numpy. Individual-label
  shuffling on burst-clustered events is anticonservative ~4.3× — a nominal 1% gate fires on noise ~55%.
- **Max-over-horizons *inside* each permutation draw.** Best-of-10 correlated horizons vs a
  single-horizon null inflates FPR ~9×.
- **Costs OUT of the significance gate.** An event study tests predictive content; a backtest tests
  net profitability. A "≥0.10 ACR after fees" rule silently demands **0.69 ACR raw ≈ 53% of your own
  TP1 target as a mean across all events** — it kills regardless of truth. Costs enter at Phase 4.
- **Thresholds in σ_k, not flat bp** (σ_5m ≈ 17bp, σ_60m ≈ 59bp, σ_240m ≈ 118bp — one number can't
  span the grid). **Min 500 episodes/cell. Plateau: ≥3 neighbours also positive** — a lone spike is
  rejected by construction.

**Pre-register kill criteria in [hypotheses.md](../hypotheses.md), timestamped, BEFORE the
panel is built. The pre-registration is the load-bearing artifact, not the code.**
- **K1:** effect outside the 99th pct of the block-bootstrap max-over-k null, ≥500 episodes, clustered
  SEs → else no unconditional edge. Publish the null and stop.
- **K2 (at Phase 4):** expectancy > 2× round-trip cost. Report per-regime, never pooled — measured
  fee/ATR(5m) ranges 0.61 to **2.49**, and at the high end tp=2R/sl=1R needs `p > 116%`, i.e. a
  nontrivial share of your sample is **unconditionally untradeable**.
- **K3 (redirect, not abandon):** if `edge(real) − edge(C4)` straddles 0, the level ontology is
  decoration → drop it, run H004 stripped wick-fade. Cheap and valuable.

---

## Phase 4 — Naked SFP strategy *(1 week, only if Phase 3 survives)*

Enter on the surviving definition. Fixed SL beyond the sweep wick. TP at the surviving horizon.
**Nothing else** — no confluence, no divergence, no tiers.

Reuse [bar_strategy.rs](../../services/nautilus_service/src/strategies/bar_strategy.rs) + `inventory::submit!`
→ **zero engine changes**; `submit_partial_close` already exists (:594). Start from
`config/backtest_range_sfp_sanity.toml` — **git-add it first** (`bt.sh` pre-flights a clean tree and
run011-018 all ran `git_dirty:true`). Ladder per CLAUDE.md: `cargo check` → sanity (2wk, ~30s) →
H2-2024 → clean full range. **Parameter budget: 3, hard.** A 4th requires killing one.

**The validation nobody does — capture ratio.** Phase 3 yields a *predicted* expectancy, so for the
first time a backtest here has a falsifiable prior. Realized ≈ predicted (±30%) → good. Realized **>>**
predicted → **the backtest is lying**; hunt the look-ahead. Realized **<<** → execution eats the edge,
which is itself the finding. Price funding into the prediction or cap k at 60 min (`model_funding =
true` is already set, so the engine charges what a pure price prediction doesn't). And **don't
double-subtract fees** — `bt.sh`'s `expectancy_usd` is already net.

**Kill:** capture < 40% on two successive attempts → real but not harvestable; **do not tune**. If it
needs *any* confluence gate to be profitable, the edge is in the gate — go study the gate.
**Non-monotone in TR size → artifact, not structure**: H010 gives 22×13 = 13.29, 30×18 = 10.22,
**44×26 = 17.19**, 60×35 = 6.27, 88×52 = 1.29 — a spike at the tuned value with decay both sides.
Apply Phase 3's own plateau rule and **44×26 dies**. Make the TR threshold relative (bp or ATR
multiple), not fixed dollars, and report the divergence as a finding.

---

## Phase 5 — What replaces multi-asset

**Multi-asset never existed** — no ETH/SOL/BNB/DOGE/XRP data is on disk. Correct
[CLAUDE.md:155](../../CLAUDE.md) and [hypotheses.md:40-43](../hypotheses.md); mark H002 DROPPED;
delete `scripts/bt/derive_asset_configs.sh`, the alt configs, and the commented `node.toml` blocks.

**State the ceiling honestly in the final report: nothing below detects an edge real on BTC and absent
elsewhere. That is genuinely lost. The honest ceiling is "not yet falsified on BTC" — never "generalizes."**

| # | Defense | Why it binds |
|---|---|---|
| 1 | **Sealed holdout** — discovery 2019-10-02→2024-12-31; holdout 2026-01-01→2026-06-15 (+2025 iff repaired). **Lock before Phase 3. Open exactly once.** | Free, strongest available |
| 2 | **CPCV, purged + embargoed** (embargo = 240 min) — 6 blocks choose 2 = 15 splits → a *distribution* of oos_ratio. **Abandon on median < 0.5.** | Directly fixes H001: `12.05` came from **one** split whose test window held the best half-year in history |
| 3 | **Placebo (C4) + block permutation** | Pre-register a placebo hit as *"the statistic isn't level-specific,"* **not** as *"pipeline bug"* — reading it as a bug sends you hunting a nonexistent bug and iterating until it goes null. That's p-hacking with extra steps. |
| 4 | **Capture ratio** (Phase 4) | Turns each backtest into a falsifiable prediction — the structural answer to this repo's real failure mode |
| 5 | **Plateau test on *inherited* params** | The most overfit params are the ones frozen in code, outside any trial counter: TR size, `dev=0.5`, depths {30,50,100,200}, `max_swing_levels=80`, 18 prior runs. **This is where the honest DSR denominator lives.** |
| 6 | **Regime slicing — DIAGNOSTIC ONLY** | "≥4 of 6 blocks sign-consistent" **false-passes 34.4%** under the null (22/64) with *independent* blocks — worse with autocorrelated ones. Report; never gate. |

Treat 2026 as **refutation-only** — ~150-300 episodes cannot confirm anything. If negative, informative.
If positive, claim nothing.

---

## The zigzag look-ahead problem, head-on

**Is a pivot knowable at sweep time? Detection: yes. Emission: yes. The timestamp it carries: no.**

`k = i - 1 - d` where `d = (depth/2).max(2)`; `is_high_at` scans forward only to `i-1`. **No future bar
is touched — detection is causally clean.** But emission (:246-262) fires only when a *new opposite
pivot* confirms, and emits `pivots[len-2]` carrying **`ts_ms: prev.ts_ms`** — the pivot's own bar,
backdated by `d` bars plus an unbounded wait (≥101 bars for d200, no upper bound).

**Your CCTR is safe — by accident.** `collect_pivots` appends at emission time and filters out
`tentative_*`, so the engine only holds delivered pivots. **The hazard is one you're about to create:**
an offline panel keyed on `ts_ms` hands *controls* levels unknowable for 100+ bars. The bias is
asymmetric — clean treatment vs contaminated control — hence guaranteed.

**Fix, cheapest first:** have the engine emit, per bar, the level set it actually held. Events and
controls then draw from one causally-clean stream by construction, and it's *less* work than the
alternative. If you must reconstruct offline, record `pivot_ts` **and** `confirm_ts` separately and
admit a pivot iff `confirm_ts <= T`. Don't guard with `bars_since_pivot_confirmed` derived from
`p.ts_ms` — it validates itself by construction.

**Quantify the cost:** the universe excludes every sweep within `d` bars of pivot formation (15 for
d30, 100+ for d200, plus the wait). This is H016's finding resurfacing. It bounds the addressable
universe and is a **real economic constraint, not a nuisance.** Note: any gate demanding ≥95%
agreement with existing `has_sfp` is self-contradictory if you also dedupe pivots — deduping changes
which pivots survive eviction, so `has_sfp` itself flips. Make reconciliation a diagnostic, not a stop.

---

## Reuse vs build

**Reuse:** `scripts/bt/bt.sh` (run/finalize/status/summarize) · `derive_walkfwd_configs.sh` ·
`bar_strategy.rs` + factory registration · `range_trading.rs:191-211` sweep emission ·
`redis_streams.py:452` schema · `common/data.py` price paths · `modules/{divergence,tentative_divergence}.rs` ·
`view.sh` + `strategy_profiles.toml` · `TimeACR` · `historical_aggregator/main.rs:425-470` streaming loop.

**Do NOT reuse:** `stats.py` `mfe_mae_percentiles`/`r_multiple_stats`/`tp_decomposition` — **trade-conditional**,
they'd silently re-import the exact bias this program removes (`per_label_stats`/`time_of_day_stats`
*do* generalize) · the Redis `Bar` stream (MAXLEN 50,000 ≈ 35 days) · a second bar pipeline.

**Build (small — that's the point):** tape assertion ~20 · flat-gate hoist ~5 · three-arm emission ~10 ·
engine-side level-set emission ~40 · event→Parquet ~60 · forward-return/triple-barrier panel ~150 ·
block bootstrap ~40 · deque instrumentation ~20 · `volume_sensitive` fill arm ~3.

---

## Verification

- **Phase 0:** one-day parquet round-trips; `ob200` and `ob500` days parse identically; no gap at the
  2025-08-21 boundary; row counts ≈ 770k/day.
- **Phase 1:** re-ingested days pass all three tape assertions; re-run of run012's window lands near
  the pre-registered prediction.
- **Phase 2:** instrument a counter *outside* the `:363` gate — if emitted ≠ detectable after the
  hoist, the census is still censored, stop. Spot-check ~20 events in finplot against the chart; a
  human must confirm they look like SFPs.
- **Phase 3:** **C4 placebo must show ≈ zero edge. If the placebo shows edge, the harness is broken** —
  that's the built-in null test.
- **Phase 4+:** `cargo check -p strategy_core -p nautilus_service` → sanity → full. Label match rate
  ≥ 95% before trusting any per-bucket analysis.

## What could make this fail

1. **Re-ingest doesn't fix 2025** — if Bybit's source is also fanned out, 9 months are permanently
   lost and the holdout shrinks to ~166 days. Phase 1's kill exists so you learn this in week 1.
2. **SFP is simply null.** The prior says so (t = 0.085, negative in every normalized metric, MDE 2.1×
   the edge). The failure mode isn't technical — it's that you want SFP to work, Phase 3 returns "97th
   percentile, only in one regime," and the criterion moves.
3. **Significance and tradability diverge 50-100×.** At ~100k events the SE of the mean edge is
   ~0.003 ATR; cost is ~0.73 ATR. **A p-value at n=100k measures sample size, not edge.** Hence
   triple-barrier expectancy in fee units as the primary statistic.
4. **Effective n is ~150-250 episodes, not 100k sweeps.** If clustered SEs come back 5× wider,
   nothing here is powered and the honest answer is "BTC-only cannot resolve this."
5. **The substrate may be dead.** CCTR bleeds on clean 2026 (−$4,556 / −$3,023 / −$15,268 in
   Feb/Mar/Apr). Win rate is **flat at 61.3% vs 61.4%** across the split while expectancy collapses
   36× — **WR never tracked edge health; the payoff ratio did.** If SFP is dead in clean 2026 but live
   earlier, the higher-value question is *"what changed?"*, not *"which SFP variant works?"* (The
   popular 2025-09-01 breakpoint is confounded with the corruption ramp — re-derive on clean data.)
6. **Fixing the instruments destroys the headline.** $1.02M / 64% WR will not survive honest
   measurement. Anyone anchored on it will read the repaired system as a regression when it's the
   first honest reading you've ever had. **Decide now that you want that.**

## Timeline

| Phase | Effort | Gate |
|---|---|---|
| 0 — disk + book (unattended) | 30 min human | one day ≤ 120 MB |
| 1 — tape repair | **~1 week** | re-ingest < 5 trades/sec, else 2025 is lost |
| 2 — event universe | 2-3 days | ≥150 episodes; emitted == detectable |
| 3 — event study | 3-5 days | block-bootstrap null; C4 separation |
| 4 — naked strategy | 1 week | capture ≥40%, no tuning |
| 5 — OOS | 1-2 days | CPCV median oos_ratio ≥ 0.5; holdout opened once |

**~3-4 weeks to a defensible verdict. Most likely: a null — delivered cheaply, honestly, and for the
first time falsifiably.**

---

## Do this first, today

1. **Save this file to `experiments/design/sfp_research_plan.md`.**
2. **Mark `experiments/runs/run013.json` `state="invalid"` and reopen H003 as UNTESTED.** It is one
   `bt.sh finalize` away from entering the ledger as done-positive on an $84.36 result produced by a bug.
3. **Add the ~20-line tape-integrity assertion.** It would have caught the fan-out 14 months ago.
4. **Kick off the book download** (Phase 0) — it's unattended and runs while Phase 1 proceeds.

---

## Progress log

*Append-only. One entry per phase, dated, with the gate result. This is the handoff contract between
sessions — a new chat reads this to know where to start.*

| Date | Phase | Gate | Result |
|---|---|---|---|
| 2026-07-16 | — | Plan approved. Tape corruption verified directly (131.2 GB, 2025-05→2025-12). | — |
| 2026-07-16 | — | `run013` marked `state="invalid"` with root cause; H003 reopened as UNTESTED and its pass criterion hardened with a ">5x divergence = bug" clause. | done |
| 2026-07-16 | — | H001 marked `void-bad-data`; blocking banner added to `hypotheses.md`. | done |
| 2026-07-16 | — | Root-cause lead recorded: the 2026-05-16 "re-ingest from 2025-06-01" is the prime suspect (see Phase 1.2). | **REFUTED 2026-07-17** |
| 2026-07-17 | **1** | **Root-cause found. The tape is NOT fabricated — Phase 1's premise is refuted. NO re-ingest, NO quarantine performed (both are no-ops). Steps 1, 3 and most of 4 are void.** See "Phase 1 root-cause finding" below. | **root cause done; repair decision OPEN — needs user** |
| 2026-07-17 | **1.5** | **2019-10-01 prefix orphan FIXED and verified.** Day now reconciles at **1.0000** (was **1.5302**). Guard added + proven to fire. | **done** |
| 2026-07-17 | **2** | **Census de-censored and landed. `emitted == detectable` (was 17/18 + 56/59), strategy behaviour bit-identical across 5 runs, 358-row Parquet census written and independently audited 14/14 against the raw tape.** Steps 1, 2, 3, 5 done; step 4 resolved as CCTR-only. **Both gates PASSED** (gate 2 by machine audit, not a human eyeball — see caveat). | **done; commit OPEN** |
| 2026-12-17 | **3** | Clean discovery census reconciled 82,478 sweeps across 2,103 prior-held range episodes. The forward panel matched 2,842 sweep and near-miss pairs across 1,239 episodes. Eighteen of 54 first-passage cells passed the maximum-statistic and plateau gates at 5–30 minutes. All 18 had positive sweep-minus-placebo intervals. The 2026 holdout is sealed. | **discovery passed** |

### Phase 2 outcome (2026-07-17)

**The event universe was 4.6× larger than what was being recorded, and the plan's own kill gate would
have failed open.** All numbers below are from `config/backtest_range_sfp_sanity.toml`
(2024-08-01→08-14, clean tape) and are reproducible with one run.

**Method — the control came first, deliberately.** The counters were landed on the *unfixed* code and
run before the hoist, to prove the gate could fail. It did: `emit_bear 17/18`, `emit_bull 56/59`,
`Census complete: false`. Had the counters only ever run post-fix, equality would have been
unfalsifiable. `n_detect_*` is incremented above `manage_position`, where neither `signal` nor
`state.position` exists yet; `n_emit_*` is incremented inside `push_sweep_event`, downstream of every
censoring channel. **The predicate is duplicated on purpose — factoring it into a shared helper would
make the gate true by construction.**

| | before | after |
|---|---|---|
| sweeps emitted (bear/bull) | 17/18, 56/59 — **censored** | 18/18, 239/239 — **complete** |
| event universe | 77 | **358** (×4.6) |
| arms | reclaimed only | reclaimed 77 / **limbo 149** / **broke 132** |
| Round-trips / PnL | 7 / −3.3748 | **7 / −3.3748 (identical, 5 runs)** |

- **The old definition sampled 21.5% of pokes.** `reclaimed` = 77 reproduces the old count **exactly**,
  so the new partition is a strict superset with the old semantics intact inside one arm. The 281
  limbo+broke events — the mechanism controls Phase 3 needs — had never been observed.
- **Behaviour is provably untouched.** Round-trips, PnL, expectancy, Calmar bit-identical across S1
  (pre-hoist) → S2 (hoist) → S3 (arms) → S6 (episode fields) → S4 (parquet).

**Four corrections to this plan, each verified in-tree:**

1. **The "~5 line hoist" would have silently destroyed the strategy.** `divergence_on_sweep` is not
   pure — `TentativeDivergenceDetector` dedups on `(tent_ts, ref_count)`. The obvious refactor ("leave
   the entry block alone, add an observation block beside it") calls it **twice on the same bar**; the
   second call returns `None`, so **every entry stops firing** and the backtest just quietly reports
   fewer trades. Mandatory structure: **compute `div` once per (bar, direction), emit unconditionally,
   gate only the entry.** Pinned by `tentative_div_dedups_on_a_repeated_same_bar_call` — the first unit
   tests this file has ever had. (The hoist itself is neutral: `tent_ts` is `candle.ts_ms` and bars
   strictly increase, so the dedup can never suppress across bars.)
2. **The gate censored on TWO axes, not one.** `signal.is_none()` also suppressed the census on any bar
   where an SL/TP fired — exit bars are volatile bars near boundaries, i.e. *correlated with the
   mechanism*. Plus a third channel: `else if bull_sweep` silently dropped the bull sweep of every
   outside bar. All three are fixed; `zp_flags` now carries `in_position` and `exit_bar` so the
   censored subpopulation stays recoverable (measured: 10 and 6).
3. **Dropping the dead `!broke_up`/`!broke_dn` is cosmetic, not the fix.** Limbo and broke were both
   lost at the *same* `close < top` predicate. The `high >= top` trigger is what exposes them.
4. **`outcome` leaked the dependent variable.** It hardcoded `"entered"` whenever divergence was
   present — accidentally true only because the entry was unconditional at that point. Now
   `"entered"|"no_entry"`, with divergence in `zp_flags`, so the analysis derives the arm instead of
   inheriting the strategy's entry decision. Cross-check: `outcome=entered` is 7 = the 7 round-trips.

**Two new hazards found by doing it (both would have produced a plausible, wrong census):**

- **Parquet flush-on-Drop ABORTS the backtest** (exit 133, `thread local panicked on drop`).
  `CatalogSink`'s Drop calls `execute_async`, which needs a Tokio handle that is already destroyed at
  teardown. **The whole 358-event census was silently lost** — a batch under the 4096 backstop never
  flushes during a run, and a 13-day window never crosses a month boundary. Fixed by flushing in
  `DataActor::on_stop`, while the runtime is alive. `CatalogSink` had only ever run in the live binary.
- **Writing the census into `catalog_path` is unsafe.** `catalog.rs:629-632` **skips the write and
  returns `Ok`** if the target file exists, logging only at `info!` — which `RUST_LOG=warn` drops in
  both launchers. A re-run would keep a **stale census and report success**. `census_path` is therefore
  a fresh run-scoped dir (`exports/sfp_census/<run>/`), with a loud pre-flight if it is non-empty.

**Diagnostic the census immediately exposed — the range ratchets itself dead.** Range width grows
2.4% → 3.6% → 12.7% → **25.4%** and sweeps/day collapse **146 → 82 → 21 → 0**: after the 2024-08-05
crash blew the range open, price never reached either boundary again and **the last 6 days of a 13-day
window produced zero sweeps**. `main_high`/`main_low` only ever widen the boundary. Not a Phase-2
blocker, but it directly attacks the plan's "sweeps run 10–50/day" assumption behind the kill gate —
the event universe is front-loaded and dies after a volatility expansion. **Phase 3 must measure the
episode/sweep rate over the clean sample rather than extrapolate.**

**Gate 2 — event validity: PASSED BY MACHINE AUDIT, not by a human eyeball.** The plan asked for ~20
events spot-checked in finplot by a person. The operator declined the manual check, so it was replaced
with a stronger-in-one-dimension, weaker-in-another substitute: [scripts/audit_sfp_census.py](../../scripts/audit_sfp_census.py)
re-aggregates 1m bars **from the raw trades catalog** and checks **all 358 events (not 20)** against
them — the census's own `bar_*` fields are never trusted. **14/14 checks pass**: every event's stored
bar matches the tape exactly; every event is a real poke (`high >= boundary`); every arm follows from
the tape close; and `entered ⇒ reclaimed ∧ div ∧ flat` holds.

> **What this does NOT cover, and a human still should.** The audit proves each event is *geometrically*
> a true sweep of the boundary it names. It cannot judge whether that **boundary is a level a trader
> would recognise** — that is the zigzag's semantics, and it is exactly what an eyeball would add.
> Given the ratchet finding below, that judgement is worth making before Phase 3 commits to this level
> ontology. finplot is ready for it: `range_sfp_1m` now has `zones = true` and `hide_sweep = []` (both
> previously suppressed every marker); **zoom to <500 bars** (`layout.py:1243 _ZP_MARKERS_MAX_VIEWPORT`)
> and read the **DIV scatter + `zp_flags` text, not the line colour**.

**The engine's bar convention, established empirically — Phase 3 needs this.** The plan warns that
mislabelling bars leaks ~17bp of BTC σ at k=5 "in the favourable direction". Measured, by testing both
conventions against the census rather than assuming: the engine's bars are **close-labelled and
right-closed** — `(t-1m, t]`. In polars: **`group_by_dynamic(every="1m", closed="right", label="right")`**.
Both polars defaults are wrong here, and the audit walked into both before catching them:
`label="left"` manufactured **338/358 phantom violations**; `closed="left"` moved **1/358** (a trade
landing exactly on the boundary ns — cf. `1ff8087`). In an audit these fail loudly; in a forward-return
panel they would not error at all, they would just quietly leak future into `P(T)`.

**Still open:**
1. **A focused Phase-2 baseline commit.** Every run so far is `git_dirty` against 36 WIP files — the
   exact provenance defect that voids run011-018. Not committed: needs `git add -p` because the WIP
   lives in the same file.
2. **The kill gate itself is unanswered.** The 13-day sanity window cannot answer "<150 episodes over
   the clean sample" — that needs a second, clean-sample-wide config, and the episode rule validated
   against the census first. Note the ratchet finding attacks the plan's "10-50 sweeps/day" premise.

**Out of scope, found and recorded:** `write_per_trade_csvs` builds its stream key from `[strategy]`
even for `[bar_strategy]` configs, so **every bar-strategy export is 0% label-matched** (verified:
`exports/trade_entries_unused_when_bar_strategy_set_*.csv`, 7 trades, all enrichment columns blank).
**Phase 4's "label match ≥95%" gate reads 0% today.** Also: finplot reads zone events with
`count=20_000` — a second, independent truncation.

### Phase 1.5 outcome (2026-07-17) — the one real data defect, fixed

**The plan's description was substantively right but wrong in two details.** The 50,000-row file is
*not* a "strict prefix" (row order differs), but it *is* fully redundant: **100% of its 50,000
`trade_id`s appear in the same day's 93,598-row file, and the union is exactly 93,598** — it adds no
trades. And `main.rs:441-443` does not *assert* non-overlap; it **assumes it in a comment**, unchecked.

Measured impact (all re-verifiable via `scripts/verify_tape.py`):

| | rows | volume | ratio vs official |
|---|---|---|---|
| complete file alone | 93,598 | 933,178,345 | **1.0000** |
| both files (what was ingested) | 143,598 | 1,427,955,376 | **1.5302** |

- **CVD/OBV offset injected: +34,020,815**, permanent across 6.7y (they never reset).
- **Tick time ran backwards** at the file boundary: sorted by filename the ranges are
  `00:00→13:37` then `00:00→23:59`.
- **`backtest_runner` was equally affected** — it queries by *time slice*, not per file, so it could
  not skip the redundant file; it silently ingested the duplicate span too.

**Actions taken**
1. Orphan **moved** (not deleted) to `nautilus_catalog/quarantine/trades/BTCUSD-INVERSE.BYBIT/`
   with a README explaining the evidence. Reversible with one `mv`.
2. New [services/nautilus_service/src/catalog_integrity.rs](../../services/nautilus_service/src/catalog_integrity.rs):
   `dedup_day_files` (drops range-contained files, **errors** on partial overlap) + `preflight_no_overlaps`.
   Wired into `historical_aggregator` (replaces the false comment) and `backtest_runner` (startup pre-flight).
   **Deliberately file-level only — never tick-level.** Deduplicating on
   `(ts, price, size, aggressor_side)` would delete real volume in the 2025 per-unit-fill window.
3. `2019-10-01` added to `verify_tape.py` as a permanent regression day.

**Verification**
- `cargo check` clean; **8/8 unit tests pass**, including the real 2019-10-01 case.
- **Negative test**: restored the orphan → `backtest_runner` aborted with exit 1 and the correct
  message → removed it again. This matters because `find_overlapping_days` returns empty on an
  unreadable dir, so a passing pre-flight would otherwise be indistinguishable from one that never ran.
- Sanity backtest (2024-08-01→14) runs: 3,823,375 ticks / 13 files / 629 round-trips.
- **Catalog-wide scan: 2019-10-01 is the ONLY day of 2,450 with overlapping files.** (A first scan
  reported "0 overlaps" — false: Python's `%f` takes ≤6 digits and the filenames carry 9, so every
  parse threw and was swallowed. Re-run with a parse counter: 4,125 parsed, 0 failed.)

**Also cleared: 2020-06-15 is not our bug.** It reconciles at 0.9818, but Bybit's *source CSV* has
rows=243,645 / volume=1,242,738,170 — **matching our catalog exactly (1.0000)**. The 1.8% gap is
between Bybit's own archive and their own kline. Not actionable; not ingest error.

### Phase 1 root-cause finding (2026-07-17)

**The pipeline is faithful. The corruption is not ours, and it is not fabrication — Bybit changed
their published trade-archive format. The economic content is exact.**

Measured, all re-verifiable:

1. **Our ingest is byte-faithful.** Bybit's *source* CSV for 2025-08-14, re-downloaded today, contains
   **69,292,677 lines = 69,292,676 rows** — matching our catalog's 69,292,676 rows exactly.
   **Re-ingesting reproduces the identical bytes. Phase 1.3 is a week-long no-op.**
2. **`trade_id` UUID v5 is minted by BYBIT, not at ingest.** [parse.rs:88-92](../../services/nautilus_service/src/pipeline/parse.rs#L88-L92)
   copies `trdMatchID` (col 6) verbatim; clean 2024-06-15 rows carry v5 UUIDs too
   (`ca007be2-d543-**5**4b2-…`). The plan's "derived at ingest" claim is wrong, so "every trade_id is
   unique" was never evidence of anything.
3. **Volume reconciles EXACTLY with Bybit's official daily kline** (`/v5/market/kline`, category=inverse),
   ratio **1.00 to the dollar**, on clean *and* "corrupt" days alike:

   | Day | rows | tape volume | official volume | ratio | size==1 |
   |---|---|---|---|---|---|
   | 2025-04-15 (clean) | 473,789 | $399,474,147 | $399,474,147 | **1.00** | 53.1% |
   | **2025-08-14 ("corrupt")** | **69,292,676** | **$1,486,151,283** | **$1,486,151,283** | **1.00** | **96.5%** |
   | 2026-01-15 (clean) | 88,712 | $389,384,819 | $389,384,819 | **1.00** | 3.1% |

   **Fabricated data cannot sum to the exchange's published volume.** Rows inflate 146–780×; volume
   does not inflate at all.
4. **The mechanism is unit-fill explosion, not duplication.** In the window 96.5% of rows are `size=1`
   and large trades vanish (clean 2025-04-15 has sizes 117/244; 2025-08-14 has essentially only 1 and 2).
   Bybit shredded aggregated trades into per-unit fills. Price, volume, side and timing are intact.
5. **Boundaries: end is certain, onset is NOT.** Verified by [scripts/verify_tape.py](../../scripts/verify_tape.py).
   - **Hard reversion at 2025-12-12 → 2025-12-13**: 12,301,266 rows → **31,816 rows** overnight
     ($39/trade → $3,318/trade). Unambiguous.
   - **Onset is a ramp, not a cliff** — monthly `size==1` share: 2025-01 2.0%, 2025-03 15.5%,
     2025-04 28.5%, 2025-05 63.6%, 2025-06 95.1%, 2025-07 92.2%. It degrades over ~3 months.
     An earlier claim in this log of a "sharp 2025-05-08 start" was an artifact of a bad threshold
     and is **retracted**.
   - **The plan's range is wrong at the END** (12-31 vs 12-12, ~19 clean days swept up). At the start
     it is roughly defensible, since April is already degraded.
   - The reversion date still **refutes the leading hypothesis**: a "re-ingest from 2025-06-01" cannot
     produce a ramp starting in March or a hard stop on 12-12.
6. **The mechanism is NOT uniform across the window — this is open.** Unit-fill explosion explains
   **May–Aug 2025 only**. From 2025-09 onward `size==1` share is **0.0%** while row counts stay at
   **27–53M/day**. So something else inflates rows in Sep–Dec. Note **2025-08-20 is a hard break**
   (`size==1` 96% → 0.1%, row count unchanged at ~14M) — one day before Bybit's documented
   `ob500`→`ob200` rename (2025-08-21). Bybit demonstrably changed infrastructure around then.
   Three discriminators were tried and all conflate or fail: bytes/day and $/trade both mix volume
   with granularity; `size==1` share is high (86–95%) on normal 2023 days. **Do not trust any
   published window boundary until a volume-independent metric (e.g. rows per collapsed
   `(ts, price, side)` group — 1.6 on clean days vs 38.6 on 2025-08-14) is measured per day.**

**Consequences for the plan**
- **Step 1 (quarantine) and step 3 (re-ingest): VOID.** Re-download is bit-identical; there is nothing
  to replace the data with. Not performed.
- **Step 4 (the three assertions): 2 of 3 are HARMFUL.** `unique_trades_per_sec < 5.0` and
  `n_distinct_ts_per_5k_rows > 500` are *granularity* proxies, not validity checks — they reject this
  data, which is economically exact, and would have blocked a legitimate exchange format change.
  Worse, **the plan's dedup-based repair actively destroys data**: `unique()` on
  `(ts, price, size, aggressor_side)` collapses 59 *genuine* size-1 fills into 1 and **deletes real
  volume**. The correct integrity check is the one not in the plan: **volume reconciliation vs the
  official kline** (exact, 1.000, catches true fabrication).
- **Phase 1's Kill criterion fires, but its conclusion does not follow.** "Still >5 trades/sec after
  dedup → source corruption → 9 months permanently lost" was written assuming fabrication. Under
  explosion **the 9 months are not lost** — they are exact, merely finer-grained than the rest of the sample.
- **run012–018 remain untrustworthy, for a different reason.** The Calmar 17.19 anomaly is still
  unexplained and still disqualifying, but the mechanism is **per-trade granularity distortion**
  (tick-driven machinery — `tick_sl_guard`, absorption/trade-size features — firing ~1000× more often
  on a 780× denser tape), not fake prices. H001 stays void.

**Open decision (needs user, not yet actioned):** whether to normalize granularity by collapsing
contiguous `(ts_event, price, aggressor_side)` runs into one tick with **summed** size. It is a
research judgement, not an obvious fix: it must be applied **uniformly across all 6.7y** or it creates
a *new* regime break at 2025-05-08, it invalidates every existing run, and it does not fully restore
old granularity (2025-08-14 → 20.8 trades/sec collapsed, vs 0.7–3.3 on clean days).
