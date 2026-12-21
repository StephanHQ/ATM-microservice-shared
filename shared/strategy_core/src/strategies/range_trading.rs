// shared/strategy_core/src/strategies/range_trading.rs
//
// Liquidity-sweep (SFP) range fade with momentum divergence.
//
// THESIS
// ------
// At a major range boundary (zigzag range_top / range_bottom) price typically
// prints a couple of FAKEOUTS (liquidity sweeps / SFPs) before the real move.
// The high-probability fade is the sweep that pierces the boundary, CLOSES BACK
// INSIDE the range, AND shows a momentum divergence (price makes a new extreme
// beyond the boundary while CVD / OI does not). We re-enter into the range and
// scale out at the INTERNAL STRUCTURE levels (intermediate zigzag pivots inside
// the range) before targeting the opposite boundary, with a tight stop just
// beyond the sweep wick.
//
// Experiment: H-RANGE-SFP (see experiments/hypotheses.md).
//
// VISUALISATION
// -------------
// All analytics are computed here in Rust and surfaced to finplot via Redis:
//   - zigzag pivots + range boundaries → published from the BarOrderStrategy
//     wrapper as `RedisMsg::Pivot` (the strategy's own zigzag_range emissions).
//   - SFP sweeps + divergence flags → buffered here and exposed via
//     `take_zone_events()` (drained + XADDed as `RedisMsg::ZoneEvent`).
//   - entries / exits → the standard `RedisMsg::Signal` stream.

use crate::prelude::*;
use crate::modules::{DivergenceSource, DivergenceKind, DivergenceDetector, TentativeDivergenceDetector};
use trading_specs::strategy;
use std::io::{BufWriter, Write};
use std::sync::atomic::{AtomicU64, Ordering};

// ─── Sweep census (SFP research program, Phase 2) ────────────────────────────
//
// `detect` counts sweeps that are structurally there; `emit` counts sweeps that
// reach the event stream. The gap between them IS the selection-on-the-dependent-
// variable bug this phase exists to remove, so the two must be counted at points
// with no shared code path — see the probe in `update()`.
//
// These are `static` on purpose. A backtest process hosts exactly one
// RangeTrading instance, and the census has to be readable from
// `backtest_runner`'s end-of-run report, which holds no handle to the strategy.
// Every other sink in this repo is dead: `trace.metric()` is dropped unread by
// bar_strategy, `counter!` hits a NoopRecorder (the backtest binary never calls
// metrics::init), and `info!` is filtered out by RUST_LOG=warn in both
// launchers. A println from the report block is the only thing that survives.
pub static N_DETECT_BEAR: AtomicU64 = AtomicU64::new(0);
pub static N_DETECT_BULL: AtomicU64 = AtomicU64::new(0);
pub static N_EMIT_BEAR:   AtomicU64 = AtomicU64::new(0);
pub static N_EMIT_BULL:   AtomicU64 = AtomicU64::new(0);
// Per-arm emission. The three arms partition the poke set, so these must sum to
// the detect counts — an independent check that no arm silently swallows events.
pub static N_ARM_RECLAIMED: AtomicU64 = AtomicU64::new(0);
pub static N_ARM_LIMBO:     AtomicU64 = AtomicU64::new(0);
pub static N_ARM_BROKE:     AtomicU64 = AtomicU64::new(0);

/// Sweep arms. Exhaustive and mutually exclusive over every poke — a single
/// field rather than independent booleans, so the impossible
/// `reclaimed && broke` state is unrepresentable.
pub const ARM_RECLAIMED: &str = "reclaimed";
pub const ARM_LIMBO:     &str = "limbo";
pub const ARM_BROKE:     &str = "broke";

#[derive(Debug, Clone, Copy, Default)]
pub struct SweepCensus {
    pub detect_bear: u64,
    pub detect_bull: u64,
    pub emit_bear: u64,
    pub emit_bull: u64,
    pub arm_reclaimed: u64,
    pub arm_limbo: u64,
    pub arm_broke: u64,
}

impl SweepCensus {
    /// True once emission is no longer censored by position/exit state.
    pub fn is_complete(&self) -> bool {
        self.emit_bear == self.detect_bear && self.emit_bull == self.detect_bull
    }

    /// True when the three arms exactly partition the detected pokes. Fails if an
    /// arm is dropped or double-counted.
    pub fn arms_partition(&self) -> bool {
        self.arm_reclaimed + self.arm_limbo + self.arm_broke == self.detect_bear + self.detect_bull
    }
}

pub fn census_snapshot() -> SweepCensus {
    SweepCensus {
        detect_bear: N_DETECT_BEAR.load(Ordering::Relaxed),
        detect_bull: N_DETECT_BULL.load(Ordering::Relaxed),
        emit_bear:   N_EMIT_BEAR.load(Ordering::Relaxed),
        emit_bull:   N_EMIT_BULL.load(Ordering::Relaxed),
        arm_reclaimed: N_ARM_RECLAIMED.load(Ordering::Relaxed),
        arm_limbo:     N_ARM_LIMBO.load(Ordering::Relaxed),
        arm_broke:     N_ARM_BROKE.load(Ordering::Relaxed),
    }
}

/// A single take-profit leg: close `frac` of the *current* position when price
/// reaches `price`. The final leg (opposite boundary) uses frac 1.0.
#[derive(Debug, Clone, Copy, PartialEq)]
struct TpLeg { price: f64, frac: f64 }

#[derive(Debug, Clone, PartialEq)]
enum PositionState {
    None,
    Long  { entry: f64, sl: f64, legs: Vec<TpLeg>, leg_idx: usize, be_done: bool },
    Short { entry: f64, sl: f64, legs: Vec<TpLeg>, leg_idx: usize, be_done: bool },
}

/// One divergence channel: the secondary-series token plus its confirmed and
/// tentative detectors. Confirmed builds the reference pivot queue; tentative
/// fires the "divergence on the sweep" signal we gate entries on.
struct DivChannel {
    source: DivergenceSource,
    token: Token<f64>,
    confirmed: DivergenceDetector,
    tentative: TentativeDivergenceDetector,
}

pub struct RangeTrading {
    zigzag_token: Token<Vec<PivotEmission>>,

    zigzag_depth: usize,
    sl_buf: f64,
    break_pct: f64,
    fallback_to_mid: bool,

    div_channels: Vec<DivChannel>,

    active_range_top: Option<f64>,
    active_range_bottom: Option<f64>,

    // ── Episode-identity ingredients (SFP program, Phase 2 / kill gate) ──────
    //
    // The kill gate counts distinct range EPISODES, and Phase 3 clusters standard
    // errors on episode identity. The plan assumed `(fib_lo, fib_hi)` already was
    // that identity. It is not: `active_range_top/bottom` RATCHET (see the pivot
    // loop in `update`), so one economic range that widens six times mints six
    // distinct tuples. Counting distinct tuples OVERCOUNTS episodes — the kill
    // gate would fail open, and Phase 3's SEs would under-cluster, which is the
    // exact anticonservative-SE failure the plan names as the likeliest route to
    // a false positive.
    //
    // We deliberately do NOT hard-code an episode rule here. Emit the ingredients
    // and settle identity offline, where iterating on the rule is free and can be
    // validated against the census itself. `episode_seq` below is candidate rule
    // v1, not a commitment.
    /// Bumped when a boundary NARROWS or first appears. A ratchet can only widen,
    /// so a narrowing is unambiguous evidence of a genuinely new range.
    episode_seq: u64,
    /// Ratchet count within the current episode — how many times the range widened.
    range_widen_seq: u64,
    /// When the current top/bottom was last set. Provenance for offline rules.
    top_set_ts: i64,
    bot_set_ts: i64,

    /// Intermediate zigzag pivots strictly inside the current range, sorted asc.
    internal_pivots: Vec<f64>,

    position: PositionState,

    // ── finplot overlay side-channel (drained by the wrapper → RedisMsg::ZoneEvent) ──
    zone_events: Vec<serde_json::Value>,
    next_zone_id: u64,

    debug_file: Option<BufWriter<std::fs::File>>,
    bars_processed: usize,
}

impl RangeTrading {
    /// Drained by the BarOrderStrategy wrapper each bar and XADDed to the
    /// `zone:` Redis stream for finplot overlays (SFP + divergence markers).
    pub fn take_zone_events(&mut self) -> Vec<serde_json::Value> {
        std::mem::take(&mut self.zone_events)
    }

    /// Set the range top, classifying the move as a re-anchor or a widen.
    ///
    /// Candidate episode rule v1: a ratchet can only widen, so a boundary that
    /// NARROWS (or first appears) is unambiguous evidence of a new range. This is
    /// recorded, not enforced — the offline analysis is free to derive a different
    /// rule from `range_widen_seq` / `top_set_ts` / `bot_set_ts` without a re-run.
    fn set_top(&mut self, price: f64, ts_ms: i64) {
        match self.active_range_top {
            Some(prev) if price > prev => self.range_widen_seq += 1,   // ratchet
            Some(prev) if price < prev => { self.episode_seq += 1; self.range_widen_seq = 0; }
            Some(_) => return,                                          // unchanged
            None => self.episode_seq += 1,                              // first anchor
        }
        self.active_range_top = Some(price);
        self.top_set_ts = ts_ms;
    }

    /// Mirror of `set_top` for the lower boundary.
    fn set_bot(&mut self, price: f64, ts_ms: i64) {
        match self.active_range_bottom {
            Some(prev) if price < prev => self.range_widen_seq += 1,   // ratchet
            Some(prev) if price > prev => { self.episode_seq += 1; self.range_widen_seq = 0; }
            Some(_) => return,
            None => self.episode_seq += 1,
        }
        self.active_range_bottom = Some(price);
        self.bot_set_ts = ts_ms;
    }

    /// Sample the secondary value of `token` at the bar whose ts == `ts_ms`.
    fn sample_at(ctx: &Context, token: Token<f64>, ts_ms: i64) -> f64 {
        crate::strategies::cctr_common::find_bar_offset(ctx, ts_ms, 256)
            .and_then(|n| ctx.series(token).get(n))
            .unwrap_or(f64::NAN)
    }

    /// Feed confirmed zigzag pivots into every channel's detectors. `zigzag_range`
    /// emits "main_high"/"main_low" for confirmed pivots (not "high"/"low").
    fn feed_confirmed_pivots(&mut self, ctx: &Context) {
        for ch_idx in 0..self.div_channels.len() {
            let token = self.div_channels[ch_idx].token;
            for pv in ctx.get_pivots(self.zigzag_token) {
                if !matches!(pv.pivot_kind.as_str(), "main_high" | "main_low" | "high" | "low") {
                    continue;
                }
                let sec = Self::sample_at(ctx, token, pv.ts_ms);
                if !sec.is_finite() { continue; }
                let ch = &mut self.div_channels[ch_idx];
                ch.confirmed.on_pivot(pv.ts_ms, pv.price, pv.is_high, sec);
                ch.tentative.on_confirmed_pivot(pv.ts_ms, pv.price, pv.is_high, sec);
            }
        }
    }

    /// Check every channel for a divergence at the sweep extreme. Returns the
    /// list of source labels that fired (e.g. ["cvd", "oi"]).
    fn divergence_on_sweep(&mut self, ctx: &Context, ts_ms: i64, sweep_extreme: f64, is_high: bool) -> Vec<&'static str> {
        let want = if is_high { DivergenceKind::Bearish } else { DivergenceKind::Bullish };
        let mut fired = Vec::new();
        for ch in &mut self.div_channels {
            let sec_now = ctx.series(ch.token).get(0).unwrap_or(f64::NAN);
            if !sec_now.is_finite() { continue; }
            if let Some(evt) = ch.tentative.on_tentative_pivot(ts_ms, sweep_extreme, is_high, sec_now) {
                if evt.kind == want {
                    fired.push(ch.source.label());
                }
            }
        }
        fired
    }

    /// Update internal-structure pivots that sit strictly inside the range.
    fn refresh_internal_pivots(&mut self, ctx: &Context) {
        for pv in ctx.get_pivots(self.zigzag_token) {
            if matches!(pv.pivot_kind.as_str(), "main_high" | "main_low" | "high" | "low") {
                self.internal_pivots.push(pv.price);
            }
        }
        let (top, bot) = (self.active_range_top, self.active_range_bottom);
        if let (Some(t), Some(b)) = (top, bot) {
            self.internal_pivots.retain(|&p| p > b && p < t);
        }
        self.internal_pivots.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        self.internal_pivots.dedup();
        // Bound memory.
        if self.internal_pivots.len() > 64 {
            let drop = self.internal_pivots.len() - 64;
            self.internal_pivots.drain(0..drop);
        }
    }

    /// Build the ordered TP ladder for a long: internal pivots between entry and
    /// top (ascending), each closing 1/(N+1); final leg = top at frac 1.0.
    fn build_long_legs(&self, entry: f64, top: f64) -> Vec<TpLeg> {
        let inner: Vec<f64> = self.internal_pivots.iter().copied()
            .filter(|&p| p > entry && p < top).collect();
        let mut legs = Vec::new();
        if inner.is_empty() && self.fallback_to_mid {
            if let Some(b) = self.active_range_bottom {
                let mid = (top + b) / 2.0;
                if mid > entry && mid < top { legs.push(TpLeg { price: mid, frac: 0.5 }); }
            }
        } else {
            let n = inner.len();
            for p in inner {
                legs.push(TpLeg { price: p, frac: 1.0 / (n as f64 + 1.0) });
            }
        }
        legs.push(TpLeg { price: top, frac: 1.0 }); // final: close remainder
        legs
    }

    /// Build the ordered TP ladder for a short: internal pivots between entry and
    /// bottom (descending), each closing 1/(N+1); final leg = bottom at frac 1.0.
    fn build_short_legs(&self, entry: f64, bot: f64) -> Vec<TpLeg> {
        let mut inner: Vec<f64> = self.internal_pivots.iter().copied()
            .filter(|&p| p < entry && p > bot).collect();
        inner.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal)); // descending
        let mut legs = Vec::new();
        if inner.is_empty() && self.fallback_to_mid {
            if let Some(t) = self.active_range_top {
                let mid = (t + bot) / 2.0;
                if mid < entry && mid > bot { legs.push(TpLeg { price: mid, frac: 0.5 }); }
            }
        } else {
            let n = inner.len();
            for p in inner {
                legs.push(TpLeg { price: p, frac: 1.0 / (n as f64 + 1.0) });
            }
        }
        legs.push(TpLeg { price: bot, frac: 1.0 });
        legs
    }

    /// Record one sweep. Called for EVERY structurally-present sweep, including
    /// those the strategy could not trade — `in_position` / `exit_bar` mark the
    /// subpopulation the old flat-gate used to discard, so it stays recoverable.
    ///
    /// `entered` is the honest answer to "did this sweep become a trade". The old
    /// code wrote `outcome = "entered"` whenever divergence was present, which was
    /// only accidentally true because the entry was unconditional at that point;
    /// post-hoist that would have been a lie on every in-position bar.
    #[allow(clippy::too_many_arguments)]
    fn push_sweep_event(&mut self, ts_ms: i64, side: &str, swept_boundary: f64, sweep_extreme: f64,
                        div_sources: &[&'static str],
                        in_position: bool, exit_bar: bool, entered: bool, arm: &'static str) {
        let mut flags = vec!["sfp".to_string()];
        for s in div_sources { flags.push(format!("div_{s}")); }
        // Census flags. Keep every flag substring-distinct from the others — the
        // finplot consumer matches them with plain `str.contains(..., regex=False)`.
        if in_position { flags.push("in_position".to_string()); }
        if exit_bar    { flags.push("exit_bar".to_string()); }
        let level_desc = if side == "short" { "sweep_top" } else { "sweep_bot" };
        let ev = serde_json::json!({
            "event": "advanced",
            "zone_id": self.next_zone_id,
            "ts_ms": ts_ms,
            "side": side,
            "zone_price": swept_boundary,
            "level_desc": level_desc,
            "ts_armed": ts_ms,
            "reaction_extreme": sweep_extreme,
            "fib_lo": self.active_range_bottom.unwrap_or(0.0),
            "fib_hi": self.active_range_top.unwrap_or(0.0),
            "fib_level": "",
            "zp_flags": flags.join("+"),
            // Whether the sweep became a trade — NOT whether divergence fired.
            // Divergence is already recorded in zp_flags as div_*; keeping the two
            // separate is what lets the analysis derive the arm instead of
            // inheriting the strategy's own entry decision.
            "outcome": if entered { "entered" } else { "no_entry" },
            "arm": arm,
            // Episode-identity ingredients — see the field docs on RangeTrading.
            // fib_lo/fib_hi above are the ratcheted boundaries; these say how they
            // got there, which is what the offline episode rule needs.
            "episode_seq": self.episode_seq,
            "range_widen_seq": self.range_widen_seq,
            "top_set_ts": self.top_set_ts,
            "bot_set_ts": self.bot_set_ts,
        });
        self.zone_events.push(ev);
        self.next_zone_id += 1;

        // Census: count the sink, downstream of every censoring channel.
        if side == "short" {
            N_EMIT_BEAR.fetch_add(1, Ordering::Relaxed);
        } else {
            N_EMIT_BULL.fetch_add(1, Ordering::Relaxed);
        }
        match arm {
            ARM_RECLAIMED => { N_ARM_RECLAIMED.fetch_add(1, Ordering::Relaxed); }
            ARM_LIMBO     => { N_ARM_LIMBO.fetch_add(1, Ordering::Relaxed); }
            ARM_BROKE     => { N_ARM_BROKE.fetch_add(1, Ordering::Relaxed); }
            _ => debug_assert!(false, "unknown sweep arm: {arm}"),
        }
    }

    fn log_to_csv(&mut self, candle: &CandleView, signal: &str) {
        if self.debug_file.is_none() {
            let dir = match std::env::var("STRATEGY_DEBUG_DIR") {
                Ok(d) if !d.is_empty() => d,
                _ => return, // debug logging disabled unless STRATEGY_DEBUG_DIR is set
            };
            let file_path = format!("{dir}/debug_range_trading.csv");
            match std::fs::OpenOptions::new().create(true).write(true).truncate(true).open(&file_path) {
                Ok(file) => {
                    let mut writer = BufWriter::new(file);
                    let _ = writeln!(writer, "ts,close,high,low,top,bot,signal,open,ts_ms,episode_seq,top_set_ts,bot_set_ts");
                    self.debug_file = Some(writer);
                }
                Err(_) => return,
            }
        }
        if let Some(f) = self.debug_file.as_mut() {
            let ts_str = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(candle.ts_ms)
                .map(|t| t.to_rfc3339()).unwrap_or_default();
            let top = self.active_range_top.map(|value| value.to_string()).unwrap_or_default();
            let bottom = self.active_range_bottom.map(|value| value.to_string()).unwrap_or_default();
            let _ = writeln!(
                f,
                "{},{},{},{},{},{},{},{},{},{},{},{}",
                ts_str, candle.close, candle.high, candle.low, top, bottom, signal,
                candle.open, candle.ts_ms, self.episode_seq, self.top_set_ts, self.bot_set_ts,
            );
        }
    }
}

strategy! {
    // NOTE: the `strategy!` macro auto-registers a generic factory under this
    // `name`. We register our OWN factory under id "range_trading" below (so the
    // wrapper can forward `drain_zone_events`), hence this name is intentionally
    // distinct to avoid a duplicate-id collision in the StrategyFactory inventory.
    name = "_range_trading_spec",
    display = "Range Trading (SFP + Divergence)",
    struct RangeTrading,
    output crate::types::Decision,
    params RangeTradingParams {
        /// Volume lookback period (bars) — reserved for future filters.
        #[serde(default = "default_vol_period")]
        pub vol_period: usize,
        /// ZigZag deviation threshold (percent). Smaller = more sensitive.
        #[serde(default = "default_zigzag_dev")]
        #[schemars(schema_with = "schema_positive_number")]
        pub zigzag_dev: f64,
        /// ZigZag minimum leg length (bars).
        #[serde(default = "default_zigzag_depth")]
        pub zigzag_depth: usize,
        /// Divergence sources that may confirm the sweep (any one firing is enough).
        #[serde(default = "default_div_sources")]
        pub div_sources: Vec<String>,
        /// Stop-loss buffer beyond the sweep wick (fraction, e.g. 0.001 = 0.1%).
        #[serde(default = "default_sl_buf")]
        pub sl_buf: f64,
        /// Close-beyond-boundary fraction that voids the range (range break).
        #[serde(default = "default_break_pct")]
        pub break_pct: f64,
        /// If no internal pivots exist between entry and target, fall back to the
        /// range midpoint as a single intermediate TP before the opposite boundary.
        #[serde(default = "default_fallback_to_mid")]
        pub fallback_to_mid: bool,
    },

    init(|params, setup| {
        let vol_token = setup.require_series("volume", serde_json::json!({}));
        let cvd_token = setup.require_series("cvd", serde_json::json!({}));
        let obv_token = setup.require_series("obv", serde_json::json!({}));
        let oi_token  = setup.require_series("open_interest", serde_json::json!({}));

        let zigzag_token = setup.require_pivots("zigzag_range", serde_json::json!({
            "dev": params.zigzag_dev,
            "depth": params.zigzag_depth
        }));

        // Build a divergence channel per configured source.
        let mut div_channels = Vec::new();
        for s in &params.div_sources {
            if let Some(src) = DivergenceSource::parse(s) {
                let token = match src {
                    DivergenceSource::Cvd          => cvd_token,
                    DivergenceSource::Obv          => obv_token,
                    DivergenceSource::OpenInterest => oi_token,
                    DivergenceSource::Volume       => vol_token,
                    DivergenceSource::Delta        => cvd_token, // delta series not separately required
                };
                div_channels.push(DivChannel {
                    source: src,
                    token,
                    confirmed: DivergenceDetector::new(src),
                    tentative: TentativeDivergenceDetector::new(src),
                });
            }
        }

        RangeTrading {
            zigzag_token,
            zigzag_depth: params.zigzag_depth,
            sl_buf: params.sl_buf,
            break_pct: params.break_pct,
            fallback_to_mid: params.fallback_to_mid,
            div_channels,
            active_range_top: None,
            active_range_bottom: None,
            episode_seq: 0,
            range_widen_seq: 0,
            top_set_ts: 0,
            bot_set_ts: 0,
            internal_pivots: Vec::new(),
            position: PositionState::None,
            zone_events: Vec::new(),
            next_zone_id: 0,
            debug_file: None,
            bars_processed: 0,
        }
    }),

    warmup(|s| s.zigzag_depth * 2),

    update(|state, candle, ctx, trace| {
        state.bars_processed += 1;

        // 1. Feed divergence detectors with confirmed pivots, update range + structure.
        //
        // Boundary bookkeeping is instrumented here (not derived later) because
        // the ratchet destroys the evidence: once `active_range_top` has widened,
        // nothing downstream can tell a widen apart from a genuinely new range.
        // `set_boundary` records which of the two happened, at the moment it does.
        state.feed_confirmed_pivots(ctx);
        for p in ctx.get_pivots(state.zigzag_token) {
            let ts = candle.ts_ms;
            match p.pivot_kind.as_str() {
                // The indicator's authoritative range. Unconditional — this is the
                // only path that can NARROW a boundary, i.e. re-anchor the episode.
                "range_top"    => { state.set_top(p.price, ts); }
                "range_bottom" => { state.set_bot(p.price, ts); }
                // The ratchet: widen-only. Never re-anchors.
                "main_high" | "high" => {
                    if state.active_range_top.map(|t| p.price > t).unwrap_or(true) {
                        state.set_top(p.price, ts);
                    }
                }
                "main_low" | "low" => {
                    if state.active_range_bottom.map(|b| p.price < b).unwrap_or(true) {
                        state.set_bot(p.price, ts);
                    }
                }
                _ => {}
            }
        }
        state.refresh_internal_pivots(ctx);

        let rt = state.active_range_top;
        let rb = state.active_range_bottom;

        // 1b. CENSUS PROBE. Counts sweeps that are structurally present, before
        // anything about position or signal state exists to censor them.
        //
        // The predicate below duplicates the one at the emission site. That
        // duplication IS the test — factoring the two into a shared helper would
        // make `emit == detect` true by construction and prove nothing. Keep them
        // textually independent, and keep this block above `manage_position`.
        if let (Some(top), Some(bot)) = (rt, rb) {
            if top > bot {
                // The POKE: a tick traded beyond the level. The bar high IS the
                // max tick of the bar, so this is exactly "first tick beyond the
                // level" at bar granularity — and unlike a tick-count definition
                // it is invariant to how the exchange shreds fills (see Phase 1:
                // Bybit's per-unit fills inflate row counts 146-780x with zero
                // effect on the bar's high).
                if candle.high >= top { N_DETECT_BEAR.fetch_add(1, Ordering::Relaxed); }
                if candle.low  <= bot { N_DETECT_BULL.fetch_add(1, Ordering::Relaxed); }
            }
        }

        let mut signal = None;
        let mut sig_str = "none";

        // 2. Manage an open position first (exits take priority over new entries).
        if let Some(d) = manage_position(state, candle) {
            sig_str = "EXIT";
            signal = Some(d);
        }

        // 3. Sweep census + entry.
        //
        // EMISSION IS UNCONDITIONAL. Every structurally-present sweep is recorded
        // whether or not the strategy could trade it; only the ENTRY is gated on
        // being flat. The old code nested both push_sweep_event calls inside the
        // flat-gate, so a sweep was only ever observed if it became a trade —
        // selection on the dependent variable, and *differential*: a no_div sweep
        // opens no position and lets successors emit, while a div sweep opens one
        // and suppresses every later sweep of that boundary. That biases exactly
        // the E[r|div] vs E[r|no_div] contrast H-RANGE-SFP measures.
        //
        // Entry eligibility is snapshotted BEFORE any emission or entry, so the
        // flags recorded on the event describe the bar as the old gate saw it.
        let exit_bar = signal.is_some();                                 // manage_position fired
        let in_position = !matches!(state.position, PositionState::None);
        let mut can_enter = !exit_bar && !in_position;                   // == the old :363 gate

        if let (Some(top), Some(bot)) = (rt, rb) {
            if top > bot {
                // The event is the POKE; the arms partition it by where the bar
                // closed. Emitting on `close < top` (as the old code did) threw
                // away limbo and broke at the SAME predicate — so the mechanism
                // control (swept but did not reclaim) was never sampled at all.
                //
                // The entry predicate is provably UNCHANGED by this:
                //   old bear_sweep = high >= top && close < top && !broke_up
                //                  ≡ poke_up && reclaimed          (!broke_up was dead)
                let poke_up = candle.high >= top;
                let poke_dn = candle.low  <= bot;
                let bear_sweep = poke_up && candle.close < top;   // reclaimed
                let bull_sweep = poke_dn && candle.close > bot;   // reclaimed
                // NOTE: the old `&& !broke_up` / `&& !broke_dn` terms are gone —
                // they were dead. break_pct > 0 and prices > 0, so close < top
                // implies close < top*(1+break_pct), i.e. !broke_up was always
                // true. Same for the bull side. Pinned by a unit test below.

                if poke_up {
                    // divergence_on_sweep MUST be called exactly once per (bar,
                    // direction). TentativeDivergenceDetector dedups on
                    // (tent_ts, ref_count), so a second call on the same bar
                    // returns None — an "observation-only" probe alongside the
                    // entry block would silently stop every entry from firing.
                    let div = state.divergence_on_sweep(ctx, candle.ts_ms, candle.high, true);
                    // Entry still requires a reclaim — identical to the old gate.
                    let entered = can_enter && bear_sweep && !div.is_empty();
                    if entered {
                        let entry = candle.close;
                        let sl = candle.high * (1.0 + state.sl_buf);
                        let legs = state.build_short_legs(entry, bot);
                        let label = format!("sfp_top+{}", div.iter().map(|s| format!("tent_bear_div_{s}")).collect::<Vec<_>>().join("+"));
                        signal = Some(crate::types::Decision {
                            side: crate::types::Side::ShortEnter,
                            entry,
                            stop_loss: Some(sl),
                            take_profit: None, // strategy manages laddered TPs itself
                            exit_size_pct: None,
                            label: Some(label),
                            ts_override: None,
                            extra: None,
                        });
                        state.position = PositionState::Short { entry, sl, legs, leg_idx: 0, be_done: false };
                        sig_str = "SHORT_ENTER";
                        can_enter = false;
                    }
                    let arm = if bear_sweep { ARM_RECLAIMED }
                              else if candle.close > top * (1.0 + state.break_pct) { ARM_BROKE }
                              else { ARM_LIMBO };
                    state.push_sweep_event(candle.ts_ms, "short", top, candle.high, &div,
                                           in_position, exit_bar, entered, arm);
                }

                if poke_dn {
                    let div = state.divergence_on_sweep(ctx, candle.ts_ms, candle.low, false);
                    // `&& !bear_sweep` preserves the old `else if`: on an outside
                    // bar that swept both boundaries, bear took precedence and a
                    // bull entry never fired. The EVENT is emitted regardless —
                    // that silent drop was a third censoring channel.
                    let entered = can_enter && bull_sweep && !bear_sweep && !div.is_empty();
                    if entered {
                        let entry = candle.close;
                        let sl = candle.low * (1.0 - state.sl_buf);
                        let legs = state.build_long_legs(entry, top);
                        let label = format!("sfp_bot+{}", div.iter().map(|s| format!("tent_bull_div_{s}")).collect::<Vec<_>>().join("+"));
                        signal = Some(crate::types::Decision {
                            side: crate::types::Side::LongEnter,
                            entry,
                            stop_loss: Some(sl),
                            take_profit: None,
                            exit_size_pct: None,
                            label: Some(label),
                            ts_override: None,
                            extra: None,
                        });
                        state.position = PositionState::Long { entry, sl, legs, leg_idx: 0, be_done: false };
                        sig_str = "LONG_ENTER";
                    }
                    let arm = if bull_sweep { ARM_RECLAIMED }
                              else if candle.close < bot * (1.0 - state.break_pct) { ARM_BROKE }
                              else { ARM_LIMBO };
                    state.push_sweep_event(candle.ts_ms, "long", bot, candle.low, &div,
                                           in_position, exit_bar, entered, arm);
                }
            }
        }

        if let Some(t) = rt { trace.metric("range_top", t); }
        if let Some(b) = rb { trace.metric("range_bottom", b); }
        trace.metric("internal_pivots", state.internal_pivots.len() as f64);

        state.log_to_csv(candle, sig_str);
        signal
    }),

    update_trade(|_state, _trade, _ctx, _trace| None),

    role = "strategy",
    pane = "overlay",
}

/// Exits for an open position, evaluated at bar close.
/// - SL: candle pierces the stop → full close.
/// - TP legs: candle reaches the next leg price → close `frac` of current position;
///   move to break-even after the first leg.
/// - Final leg (frac 1.0) at the opposite boundary closes the remainder.
fn manage_position(state: &mut RangeTrading, candle: &CandleView) -> Option<crate::types::Decision> {
    use crate::types::Side;
    // Decide the action with an immutable borrow, then mutate afterwards to
    // avoid overlapping mutable borrows of `state.position`.
    enum Act { None, Full(Side, f64), Partial(Side, f64, f64) }
    let act = match &state.position {
        PositionState::Long { sl, legs, leg_idx, .. } => {
            if candle.low <= *sl {
                Act::Full(Side::LongExitSl, *sl)
            } else if let Some(leg) = legs.get(*leg_idx).copied() {
                if candle.high >= leg.price {
                    if *leg_idx + 1 >= legs.len() || (leg.frac - 1.0).abs() < f64::EPSILON {
                        Act::Full(Side::LongExitTp, candle.close)
                    } else {
                        Act::Partial(Side::LongExitTp, candle.close, leg.frac)
                    }
                } else { Act::None }
            } else { Act::None }
        }
        PositionState::Short { sl, legs, leg_idx, .. } => {
            if candle.high >= *sl {
                Act::Full(Side::ShortExitSl, *sl)
            } else if let Some(leg) = legs.get(*leg_idx).copied() {
                if candle.low <= leg.price {
                    if *leg_idx + 1 >= legs.len() || (leg.frac - 1.0).abs() < f64::EPSILON {
                        Act::Full(Side::ShortExitTp, candle.close)
                    } else {
                        Act::Partial(Side::ShortExitTp, candle.close, leg.frac)
                    }
                } else { Act::None }
            } else { Act::None }
        }
        PositionState::None => Act::None,
    };

    match act {
        Act::None => None,
        Act::Full(side, price) => {
            state.position = PositionState::None;
            Some(exit(side, price, 1.0))
        }
        Act::Partial(side, price, frac) => {
            // Advance to the next leg and move SL to break-even on the remainder.
            match &mut state.position {
                PositionState::Long  { sl, entry, leg_idx, be_done, .. } |
                PositionState::Short { sl, entry, leg_idx, be_done, .. } => {
                    *leg_idx += 1;
                    if !*be_done { *sl = *entry; *be_done = true; }
                }
                PositionState::None => {}
            }
            Some(exit(side, price, frac))
        }
    }
}

fn exit(side: crate::types::Side, price: f64, frac: f64) -> crate::types::Decision {
    crate::types::Decision {
        side,
        entry: price,
        stop_loss: None,
        take_profit: None,
        exit_size_pct: Some(frac),
        label: None,
        ts_override: None,
        extra: None,
    }
}

fn default_vol_period() -> usize { 20 }
fn default_zigzag_dev() -> f64 { 1.0 }
fn default_zigzag_depth() -> usize { 10 }
fn default_div_sources() -> Vec<String> { vec!["cvd".to_string(), "oi".to_string()] }
fn default_sl_buf() -> f64 { 0.001 }
fn default_break_pct() -> f64 { 0.002 }
fn default_fallback_to_mid() -> bool { true }

#[cfg(test)]
mod tests {
    use crate::modules::{DivergenceSource, TentativeDivergenceDetector};

    /// The hoist in `update()` relies on this: across distinct bars the dedup can
    /// never suppress, because `tent_ts` is `candle.ts_ms` and bars strictly
    /// increase. That is what makes emitting on in-position bars safe — the
    /// detector's answer on the bars the strategy actually consults is unchanged.
    #[test]
    fn tentative_div_fires_on_every_distinct_bar() {
        let mut d = TentativeDivergenceDetector::new(DivergenceSource::Cvd);
        d.on_confirmed_pivot(1_000, 100.0, true, 10.0);
        // Bar 1: sweep while (hypothetically) in a position — emitted, not traded.
        assert!(d.on_tentative_pivot(2_000, 105.0, true, 8.0).is_some());
        // Bar 2: a later sweep must still fire. If this regressed, hoisting the
        // emission would starve the entry path of divergences.
        assert!(d.on_tentative_pivot(3_000, 107.0, true, 7.0).is_some());
        assert!(d.on_tentative_pivot(4_000, 109.0, true, 6.0).is_some());
    }

    /// THE TRAP. `divergence_on_sweep` must be called exactly ONCE per (bar,
    /// direction). The tempting "leave the entry block alone, add an observation
    /// block next to it" refactor calls it twice on the same bar; the second call
    /// dedups to None, so every entry silently stops firing and the backtest just
    /// quietly reports fewer trades. Pinned here so nobody reintroduces it.
    #[test]
    fn tentative_div_dedups_on_a_repeated_same_bar_call() {
        let mut d = TentativeDivergenceDetector::new(DivergenceSource::Cvd);
        d.on_confirmed_pivot(1_000, 100.0, true, 10.0);
        assert!(d.on_tentative_pivot(2_000, 105.0, true, 8.0).is_some());
        assert!(
            d.on_tentative_pivot(2_000, 105.0, true, 8.0).is_none(),
            "second call on the same bar must dedup — call divergence_on_sweep once per (bar, direction)"
        );
    }

    /// Bear and bull dedup state is disjoint, so emitting one direction cannot
    /// starve the other on the same bar. The hoist emits both on an outside bar.
    #[test]
    fn tentative_div_bear_and_bull_are_independent() {
        let mut d = TentativeDivergenceDetector::new(DivergenceSource::Cvd);
        d.on_confirmed_pivot(1_000, 100.0, true, 10.0);  // high ref
        d.on_confirmed_pivot(1_000, 90.0, false, 5.0);   // low ref
        assert!(d.on_tentative_pivot(2_000, 105.0, true, 8.0).is_some(), "bear fires");
        assert!(d.on_tentative_pivot(2_000, 85.0, false, 7.0).is_some(), "bull still fires on the same bar");
    }

    /// The dead-code claim the three-arm rewrite rests on: `close < top` implies
    /// `!broke_up` for any break_pct > 0 and top > 0, so the old range-break term
    /// never rejected anything. Dropping it is behaviour-neutral by construction.
    #[test]
    fn range_break_terms_were_dead() {
        let break_pct = super::default_break_pct();
        for &top in &[100.0_f64, 10_000.0, 123_456.75] {
            for &close in &[top - 1e-9, top * 0.999, top * 0.5, 1.0] {
                assert!(close < top);
                let broke_up = close > top * (1.0 + break_pct);
                assert!(!broke_up, "close < top must imply !broke_up (top={top}, close={close})");
            }
            let bot = top / 2.0;
            for &close in &[bot + 1e-9, bot * 1.001, bot * 1.5, top] {
                assert!(close > bot);
                let broke_dn = close < bot * (1.0 - break_pct);
                assert!(!broke_dn, "close > bot must imply !broke_dn (bot={bot}, close={close})");
            }
        }
    }
}

fn schema_positive_number(_: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
    schemars::schema::Schema::Object(schemars::schema::SchemaObject {
        instance_type: Some(schemars::schema::SingleOrVec::Single(Box::new(schemars::schema::InstanceType::Number))),
        number: Some(Box::new(schemars::schema::NumberValidation {
            minimum: Some(0.001),
            ..Default::default()
        })),
        ..Default::default()
    })
}

// Custom factory (mirrors cctr_zone_fib) so the wrapper can drain zone events
// for finplot overlays via `drain_zone_events()`.
inventory::submit! {
    crate::runtime::StrategyFactory {
        id: "range_trading",
        ctor: |v: &serde_json::Value, ctx: &crate::runtime::StrategyInitContext|
            -> anyhow::Result<(Box<dyn crate::runtime::DynStrategy>, Vec<crate::runtime::Requirement>)>
        {
            let overrides = if let Some(ov) = v.get("_indicator_overrides").and_then(|x| x.as_object()) {
                ov.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
            } else {
                std::collections::BTreeMap::new()
            };
            let p: RangeTradingParams = if v.is_null() {
                serde_json::from_value(serde_json::json!({}))?
            } else {
                serde_json::from_value(v.clone())?
            };
            let mut setup = crate::runtime::Setup::new(ctx.clone(), overrides);
            let strat = <RangeTrading as crate::StrategySpec>::init(&p, &mut setup);
            let reqs = setup.requirements().to_vec();

            struct RangeTradingWrapper(RangeTrading);

            impl crate::runtime::DynStrategy for RangeTradingWrapper {
                fn id(&self) -> &'static str { "range_trading" }
                fn warmup_bars(&self) -> usize { self.0.warmup_bars() }
                fn update(
                    &mut self,
                    c: &indicators_core::prelude::CandleView,
                    ctx: &crate::context::Context,
                    trace: &mut crate::types::TraceLog,
                ) -> Option<crate::types::Decision> {
                    <RangeTrading as crate::StrategySpec>::update(&mut self.0, c, ctx, trace)
                }
                fn update_trade(
                    &mut self,
                    t: &indicators_core::prelude::TradeView,
                    ctx: &crate::context::Context,
                    trace: &mut crate::types::TraceLog,
                ) -> Option<crate::types::Decision> {
                    <RangeTrading as crate::StrategySpec>::update_trade(&mut self.0, t, ctx, trace)
                }
                fn drain_zone_events(&mut self) -> Vec<serde_json::Value> {
                    self.0.take_zone_events()
                }
            }

            Ok((Box::new(RangeTradingWrapper(strat)), reqs))
        }
    }
}
