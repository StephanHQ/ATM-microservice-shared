// shared/strategy_core/src/strategies/cctr.rs
//!
//! CC Trend Reversal (CCTR) — automated scalping strategy.
//!
//! ═══════════════════════════════════════════════════════════════════════
//! STRATEGY GATES (v2):
//!
//! 1A. VOL_SPIKE LEVEL GATE
//!     When the only entry reason is vol_spike (no level, no SFP, no
//!     divergence, no absorption, no trap), suppress the signal.
//!     Expected: removes ~157 trades, saves ~$1,874.
//!
//! 1B. PRICE-ZONE SL COOLDOWN
//!     After any SL exit, suppress new entries within ±sl_cooldown_zone_pct
//!     of the SL price for sl_cooldown_candles TR candles.
//!     Expected: prevents cascading SL clusters (8 SLs in 9min → 1).
//!
//! 1D. ALL-TIER LEVEL CONFLUENCE GATE (replaces 1C)
//!     ANY level entry (Micro through Monthly) requires at least one
//!     additional confluence: SFP, divergence, absorption, trap, vol_spike, or session.
//!     Bare "near a level" alone no longer triggers entry.
//!
//! ═══════════════════════════════════════════════════════════════════════
//! EXISTING ENHANCEMENTS (unchanged):
//!
//! - Level-snapped take profits (TP1/TP2 snap to nearby S/R)
//! - HTF runner system (TP3) with structural trailing stop
//! - Multi-TF POC levels (daily/weekly/monthly)
//! - Anchored VWAP support/resistance
//! - Fee-aware TP floors
//! ═══════════════════════════════════════════════════════════════════════

use crate::prelude::*;
use crate::modules::{
    DivergenceDetector, DivergenceSource, DivergenceKind,
    TentativeDivergenceDetector,
};
use crate::strategies::cctr_common::{
    TimeACR, TimeOI, TimeVolume, SwingLevel, SlCooldownEntry,
    TfTier, FeeConfig, CctrPending, Pos, find_bar_offset,
};
use std::collections::VecDeque;
use trading_specs::strategy;

// (Pure data types — TimeACR / TimeOI / TimeVolume / SwingLevel /
//  SlCooldownEntry / TfTier / FeeConfig / CctrPending / Pos / find_bar_offset —
//  live in strategies/cctr_common.rs and are imported above.)

// ═══════════════════════════════════════════════════════════════════════
// Zone→Reaction→Fib state machine types
// ═══════════════════════════════════════════════════════════════════════

/// Orderflow snapshot at a specific anchor point — used to compute
/// bi-anchor divergences between (prior_pivot ↔ zone touch) and
/// (zone touch ↔ fib pullback entry).
#[derive(Debug, Clone)]
struct OrderflowSnapshot {
    ts_ms: i64,
    price: f64,
    cvd:   f64,
    obv:   f64,
    oi:    f64,
}

/// Four discrete Fibonacci retracement zones, ordered shallowest → deepest.
/// `Ord` is derived so `L34_382 < L50 < L618_66 < L786` (deeper = greater).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum FibRetrace {
    L34_382,   // 34–38.2 % retrace: code pct [0.618, 0.660]
    L50,       // ~50 % retrace:      code pct [0.490, 0.510]
    L618_66,   // 61.8–66 % retrace:  code pct [0.340, 0.382]
    L786,      // ~78.6 % retrace:    code pct [0.200, 0.230]
}

impl FibRetrace {
    /// (lo_code_pct, hi_code_pct) used in `anchor + pct * span`.
    fn code_range(self) -> (f64, f64) {
        match self {
            Self::L34_382 => (0.618, 0.660),
            Self::L50     => (0.490, 0.510),
            Self::L618_66 => (0.340, 0.382),
            Self::L786    => (0.200, 0.230),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::L34_382 => "0.382",
            Self::L50     => "0.5",
            Self::L618_66 => "0.618-0.66",
            Self::L786    => "0.786",
        }
    }

    const ALL: [Self; 4] = [Self::L34_382, Self::L50, Self::L618_66, Self::L786];
}

#[derive(Debug, Clone)]
enum ZoneState {
    /// Awaiting a reaction (new zigzag swing in favored direction).
    Armed,
    /// Reaction confirmed; awaiting price pullback into a fib zone.
    /// `deepest_fib` tracks the deepest zone price has entered so far
    /// (shallower zones are permanently invalidated once price passes through them).
    AwaitingPullback { reaction_extreme: f64, bars_since_reaction: u32, deepest_fib: Option<FibRetrace> },
    /// Price inside a fib zone; awaiting a CCTR reversal candle with confluence.
    AwaitingSignal   { fib_lo: f64, fib_hi: f64, fib_level: FibRetrace },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ZoneSide { Long, Short }

#[derive(Debug, Clone)]
struct ArmedZone {
    /// Monotonic per-strategy id used to tie advanced/fib/terminated events
    /// for the same zone together in the Redis stream.
    zone_id: u64,
    side: ZoneSide,
    zone_price: f64,
    /// Human-readable level descriptor (e.g. "nPOC(D)", "Fib0.618(1d)") at arm time.
    level_desc: String,
    /// Tier of the originating level — drives TP sizing if this zone is consumed.
    tier: TfTier,

    /// Captured at the swing pivot immediately preceding the zone touch.
    prior_pivot_snap: OrderflowSnapshot,
    /// Captured on the bar that first crossed the zone (the touch bar).
    zone_touch_snap:  OrderflowSnapshot,
    /// Captured on the bar that first wicks into the fib pullback window.
    fib_entry_snap:   Option<OrderflowSnapshot>,

    /// Zone-intrinsic property flags evaluated at the touch bar.
    zp_sfp:               bool,
    zp_absorption:        bool,
    zp_wall:              bool,
    zp_big_delta_candle:  bool,

    state: ZoneState,
    bars_since_armed: u32,
    re_tests: u32,
}

/// One rung of the structural TP ladder (H018). `price` is a cached S/R level
/// beyond TP1 in the trade direction; `exit_frac` is the fraction of the
/// *currently-open* position to close when price reaches it (pre-normalised at
/// build time so the cumulative effect matches the configured fractions of the
/// original position); `idx` is the human label number (TP2, TP3, …).
#[derive(Debug, Clone, Copy)]
struct TpRung { price: f64, exit_frac: f64, idx: u8 }

// ═══════════════════════════════════════════════════════════════════════
// Strategy struct
// ═══════════════════════════════════════════════════════════════════════

pub struct CctrZoneFib {
    vwap: Token<f64>, cvd: Token<f64>, obv: Token<f64>, oi_series: Token<f64>,

    zz_d30: Token<Vec<PivotEmission>>, zz_d50: Token<Vec<PivotEmission>>,
    zz_d100: Token<Vec<PivotEmission>>, zz_d200: Token<Vec<PivotEmission>>,

    zz_tent_fine: Token<Vec<PivotEmission>>,
    zz_tent_med:  Token<Vec<PivotEmission>>,

    /// P3: single zigzag drives all 6 anchor slots (replaces 12 series tokens)
    avwap_shared: indicators_core::anchored_vwap::SharedAnchoredVwap,
    /// (price, from_high) — refreshed each bar from avwap_shared
    current_avwap_levels: Vec<(f64, bool)>,

    /// P4: 6 fib-level instances managed locally (replaces 6 series tokens)
    local_fibs: Vec<Box<dyn indicators_core::prelude::Indicator + Send + Sync>>,
    local_fib_values: Vec<f64>,

    /// P1: cached flat level list: (price, human-readable desc, tier_str).
    /// desc is shown in finplot zone overlays; tier_str is parsed by TfTier::from_timeframe.
    cached_all_levels: Vec<(f64, String, String)>,
    cached_levels_hash: u64,

    swing_highs: VecDeque<SwingLevel>,
    swing_lows: VecDeque<SwingLevel>,

    acr_5m: TimeACR, acr_10m: TimeACR,
    oi_tracker: TimeOI, vol_tracker: TimeVolume,

    fees: FeeConfig,

    level_tol: f64, tp1_mult: f64, tp2_mult: f64, sl_atr_mult: f64,
    tp_snap_tol: f64,
    min_wick_ratio: f64,
    oi_change_pct_threshold: f64, price_flat_pct_threshold: f64,
    vol_spike_mult: f64, stalk_bars: usize,
    session_bonus: bool, max_swing_levels: usize,

    /// Direction-specific hour-of-day blocks (UTC). Empty = no filter.
    /// Derived from Run10 in-sample analysis: certain UTC hours show
    /// negative expectancy for one or both directions (e.g. 12-14 UTC
    /// = NY open, strong Short bias / Long bleed). Asymmetric per-dir
    /// blocking outperforms blanket-skip ($150k delta in-sample).
    /// See experiments/hypotheses.md H007.
    skip_long_hours:  Vec<u8>,
    skip_short_hours: Vec<u8>,
    /// ATR-crash gate: skip entries when `acr_5m / acr_10m < acr_crash_ratio`.
    /// Detects vol-collapse / mean-reversion regime where TR-bar wicks
    /// stop printing meaningful signals. 0 = disabled. Default 0.0
    /// (off, opt-in). Recommended 0.5 from Run10 analysis.
    acr_crash_ratio: f64,

    pos: Pos,
    state_dirty: bool,
    prev_bullish: Option<bool>,

    recent_sl: VecDeque<SlCooldownEntry>,
    sl_cooldown_zone_pct: f64,
    sl_cooldown_candles: usize,

    // Module-based divergence detectors
    div_cvd_fine: DivergenceDetector,
    div_obv_fine: DivergenceDetector,
    div_oi_fine:  DivergenceDetector,
    div_cvd_med:  DivergenceDetector,
    div_obv_med:  DivergenceDetector,
    div_oi_med:   DivergenceDetector,
    tent_cvd_fine: TentativeDivergenceDetector,
    tent_obv_fine: TentativeDivergenceDetector,
    tent_oi_fine:  TentativeDivergenceDetector,
    tent_cvd_med:  TentativeDivergenceDetector,
    tent_obv_med:  TentativeDivergenceDetector,
    tent_oi_med:   TentativeDivergenceDetector,

    pending_entry: Option<CctrPending>,
    consecutive_same_color: u8,

    last_mark_price:      f64,
    mark_price_source:    String,
    mark_basis:           f64,
    mark_triggered_exits: u64,

    // L2 order book ring buffer — populated by push_book_snapshot() when an
    // OrderBookSnapshotActor is configured (live only; empty in backtest).
    book_buf:      VecDeque<crate::book_snapshot::BookSnapshot>,
    // 1 tick in absolute price units — used to decide "price didn't move" in
    // book-based absorption detection.  Default 0.5 (BTCUSD inverse).
    book_buf_tick: f64,

    // ── Zone→Reaction→Fib state machine ──
    armed_zones: Vec<ArmedZone>,
    /// Tracks the latest confirmed zigzag pivot in the favored direction
    /// (high for shorts, low for longs) so we can detect a *new* one after
    /// arming. Keyed (price, ts_ms).
    last_zigzag_high: Option<OrderflowSnapshot>,
    last_zigzag_low:  Option<OrderflowSnapshot>,

    // ── zone_fib params (cached from CctrZoneFibParams) ──
    reaction_zigzag_depth:        u32,
    zone_arm_timeout_bars:        u32,
    pullback_timeout_bars:        u32,
    fib_anchor_mode:              FibAnchorMode,
    zone_opposite_break_atr_mult: f64,
    re_test_limit:                u32,
    wall_size_median_mult:        f64,
    big_delta_median_mult:        f64,
    divergence_min_pct:           f64,
    div_use_cvd:                  bool,
    div_use_obv:                  bool,
    div_use_oi:                   bool,
    armed_zones_cap:              usize,

    // ── Level-confluence gate + structural TP ladder (H017 / H018) ──
    /// Hard gate: require a cached S/R level strictly between the prior
    /// divergent pivot and the fib-entry pivot, else skip the entry.
    require_level_between: bool,
    /// Number of structural levels to use as runner TP rungs. 0 = legacy
    /// TP1/TP2/TP3 behaviour (ladder disabled).
    tp_ladder_levels: usize,
    /// Fractions of the *original* position closed at TP1, rung-2, rung-3, …
    /// (index 0 = TP1). Remainder after the last rung trails.
    tp_ladder_fracs: Vec<f64>,
    /// Remaining rungs for the active position; popped as each is hit. Empty
    /// while no ladder trade is open or once all rungs are consumed.
    tp_ladder: Vec<TpRung>,
    /// True for the current trade when a non-empty ladder was built at entry.
    /// Drives `check_exits` to take the ladder path instead of the legacy one.
    ladder_active: bool,

    // ── Zone-event side-channel (consumed by the wrapper for finplot overlay) ──
    next_zone_id: u64,
    /// Buffered zone-machine transition events. Each is a JSON object with the
    /// schema documented in plans/. The wrapper drains this after every bar via
    /// `take_zone_events()` and XADDs each as a `RedisMsg::ZoneEvent`.
    zone_events: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FibAnchorMode {
    /// 0% = zone_price, 100% = reaction_extreme. (default)
    ZoneToReaction,
    /// 0% = touch-bar low/high, 100% = reaction_extreme.
    TouchBarToReaction,
    /// 0% = prior swing extreme before the zone touch, 100% = reaction_extreme.
    PriorSwingToReaction,
}

impl FibAnchorMode {
    fn from_str(s: &str) -> Self {
        match s {
            "touch_bar_to_reaction"   => FibAnchorMode::TouchBarToReaction,
            "prior_swing_to_reaction" => FibAnchorMode::PriorSwingToReaction,
            _                         => FibAnchorMode::ZoneToReaction,
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Helpers
// ═══════════════════════════════════════════════════════════════════════

impl CctrZoneFib {
    fn set_pos(&mut self, new_pos: Pos) {
        // Flattening ends any active ladder trade — clear the sidecar state so a
        // subsequent trade starts clean. set_pos is the single chokepoint for
        // position transitions, so this keeps the ladder consistent across the
        // bar-close, intrabar, and mark-price exit paths.
        if matches!(new_pos, Pos::Flat) {
            self.tp_ladder.clear();
            self.ladder_active = false;
        }
        self.pos = new_pos;
        self.state_dirty = true;
    }

    pub fn pos_as_json(&self) -> serde_json::Value {
        serde_json::to_value(&self.pos).unwrap_or(serde_json::Value::Null)
    }

    pub fn restore_pos(&mut self, v: serde_json::Value) -> anyhow::Result<()> {
        self.pos = serde_json::from_value(v)?;
        self.state_dirty = false;
        Ok(())
    }

    pub fn is_pos_dirty(&self) -> bool { self.state_dirty }

    pub fn clear_pos_dirty(&mut self) { self.state_dirty = false; }

    fn collect_pivots(&mut self, ctx: &Context) {
        for &(tok, d) in &[
            (self.zz_d30, 30usize), (self.zz_d50, 50),
            (self.zz_d100, 100), (self.zz_d200, 200),
        ] {
            for p in ctx.get_pivots(tok) {
                if !p.pivot_kind.starts_with("main_")
                    && p.pivot_kind != "high" && p.pivot_kind != "low"
                { continue; }
                let s = SwingLevel { price: p.price, ts_ms: p.ts_ms, is_high: p.is_high, depth: d };
                if p.is_high {
                    self.swing_highs.push_back(s);
                    if self.swing_highs.len() > self.max_swing_levels { self.swing_highs.pop_front(); }
                } else {
                    self.swing_lows.push_back(s);
                    if self.swing_lows.len() > self.max_swing_levels { self.swing_lows.pop_front(); }
                }
            }
        }
    }

    fn near_level_with_tier(&self, price: f64, ctx: &Context) -> (bool, TfTier, Vec<String>) {
        let t = self.level_tol;
        let mut best = TfTier::Micro;
        let mut found = false;
        let mut descs: Vec<String> = Vec::new();

        macro_rules! check {
            ($lv:expr, $tier:expr, $desc:expr) => {
                let lv = $lv;
                if lv > 0.0 && lv.is_finite() && (price - lv).abs() <= t {
                    found = true; best = best.max($tier);
                    descs.push($desc);
                }
            }
        }

        check!(ctx.series(self.vwap).get(0).unwrap_or(0.0), TfTier::Intraday, "VWAP".to_string());

        for l in ctx.htf_levels() {
            let mut field_cap = l.field.clone();
            if let Some(c) = field_cap.get_mut(0..1) { c.make_ascii_uppercase(); }
            check!(l.price, TfTier::from_timeframe(&l.period), format!("pd{}({})", field_cap, l.period));
        }

        for &lv in ctx.npoc_levels() { check!(lv, TfTier::Daily, "nPOC(D)".to_string()); }

        for f in ctx.htf_fibs() {
            check!(f.price, TfTier::from_timeframe(&f.timeframe), format!("Fib{:.3}({})", f.fib_ratio, f.timeframe));
        }

        for l in ctx.untouched_open_levels() {
            check!(l.price, TfTier::from_timeframe(&l.timeframe), format!("UO({})", l.timeframe));
        }

        for l in ctx.poc_levels() {
            check!(l.price, TfTier::from_timeframe(&l.timeframe), format!("POC({})", l.timeframe));
        }

        for l in ctx.anchored_vwap_levels() {
            let tag = if l.from_high { "aVWAP-H" } else { "aVWAP-L" };
            check!(l.price, TfTier::Intraday, tag.to_string());
        }

        // TPO single-prints (naked SPoCs): tier mirrors session kind.
        for sp in ctx.single_print_levels() {
            let tier = match sp.session_kind.as_str() {
                "DAILY" | "D" | "1d" => TfTier::Daily,
                "W"   | "1W"          => TfTier::Weekly,
                "M"   | "1M"          => TfTier::Monthly,
                "4H"  | "RTH" | "GLOBEX" => TfTier::Intraday,
                _                      => TfTier::Micro,
            };
            check!(sp.price, tier, format!("SP({})", sp.session_kind));
        }

        // Session-template structural levels (open/high/low from SessionTemplateActor).
        if let Some(st) = ctx.session_template() {
            check!(st.session_open,  TfTier::Intraday, "sessOpen".to_string());
            check!(st.session_high,  TfTier::Intraday, "sessHigh".to_string());
            check!(st.session_low,   TfTier::Intraday, "sessLow".to_string());
        }

        // P3: read from internally-computed avwap (no longer in ctx)
        for (i, (price, _from_high)) in self.current_avwap_levels.iter().enumerate() {
            check!(*price, TfTier::Intraday, format!("aVWAP#{}", i));
        }

        // P4: read from locally-managed fib instances
        for &val in &self.local_fib_values {
            check!(val, TfTier::Micro, "Fib(local)".to_string());
        }

        for s in self.swing_highs.iter().chain(self.swing_lows.iter()) {
            let tier = match s.depth { 200 => TfTier::Daily, 100 => TfTier::Intraday, _ => TfTier::Micro };
            check!(s.price, tier, format!("Sw{}(d{})", if s.is_high { "H" } else { "L" }, s.depth));
        }

        (found, best, descs)
    }

    fn snap_tp_to_level(&self, entry: f64, raw_tp1: f64, raw_tp2: f64, is_long: bool, _ctx: &Context) -> (f64, f64) {
        let tol = self.tp_snap_tol;
        let tp1_dist = (raw_tp1 - entry).abs();
        let tp2_dist = (raw_tp2 - entry).abs();
        let mut snapped_tp1 = raw_tp1; let mut snapped_tp2 = raw_tp2;
        let mut best_tp1_delta = tol; let mut best_tp2_delta = tol;
        for (lv, _, _) in &self.cached_all_levels {
            let lv = *lv;
            if lv <= 0.0 || !lv.is_finite() { continue; }
            let lv_dist = if is_long { lv - entry } else { entry - lv };
            if lv_dist <= 0.0 { continue; }
            let delta_tp1 = (lv_dist - tp1_dist).abs();
            if delta_tp1 < best_tp1_delta { best_tp1_delta = delta_tp1; snapped_tp1 = lv; }
            if lv_dist > tp1_dist && lv_dist <= tp2_dist {
                let delta_tp2 = (lv_dist - tp2_dist).abs();
                if delta_tp2 < best_tp2_delta { best_tp2_delta = delta_tp2; snapped_tp2 = lv; }
            }
        }
        if is_long { if snapped_tp2 <= snapped_tp1 { snapped_tp2 = raw_tp2; } }
        else { if snapped_tp2 >= snapped_tp1 { snapped_tp2 = raw_tp2; } }
        (snapped_tp1, snapped_tp2)
    }

    fn next_level_beyond(&self, tp2: f64, _entry: f64, is_long: bool, _ctx: &Context) -> Option<f64> {
        let mut best: Option<f64> = None;
        for (lv, _, tier_str) in &self.cached_all_levels {
            let lv = *lv;
            if lv <= 0.0 || !lv.is_finite() { continue; }
            if TfTier::from_timeframe(tier_str) < TfTier::Daily { continue; }
            let beyond = if is_long { lv > tp2 } else { lv < tp2 };
            if !beyond { continue; }
            let dist = (lv - tp2).abs();
            match best {
                None => best = Some(lv),
                Some(b) => { if dist < (b - tp2).abs() { best = Some(lv); } }
            }
        }
        best
    }

    /// H018: build the structural TP ladder for a new trade. Collects the next
    /// `tp_ladder_levels` cached S/R levels beyond `tp1` in the trade direction
    /// (deduped by `level_tol` so two near-equal levels don't both become rungs)
    /// and pairs them with `tp_ladder_fracs[1..]` (index 0 is the TP1 leg). Each
    /// rung's `exit_frac` is normalised to the position remaining *at that rung*
    /// so the cumulative closes match the configured fractions of the original
    /// position. Whatever is left after the last rung trails. Returns empty when
    /// the ladder is disabled or no qualifying levels exist (caller then falls
    /// back to the legacy TP1/TP2/TP3 path).
    fn build_tp_ladder(&self, tp1: f64, is_long: bool) -> Vec<TpRung> {
        if self.tp_ladder_levels == 0 { return Vec::new(); }
        let tol = self.level_tol.max(1.0);
        let mut levels: Vec<f64> = self.cached_all_levels.iter()
            .map(|(lv, _, _)| *lv)
            .filter(|lv| lv.is_finite() && *lv > 0.0
                && if is_long { *lv > tp1 + tol } else { *lv < tp1 - tol })
            .collect();
        if is_long { levels.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)); }
        else       { levels.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal)); }
        // Dedup near-equal levels (keep the nearest of each cluster).
        let mut kept: Vec<f64> = Vec::with_capacity(self.tp_ladder_levels);
        for lv in levels {
            if kept.last().map_or(true, |last| (lv - last).abs() > tol) { kept.push(lv); }
            if kept.len() >= self.tp_ladder_levels { break; }
        }
        // Normalise fractions against the position remaining at each rung.
        let f0 = self.tp_ladder_fracs.first().copied().unwrap_or(0.5).clamp(0.0, 1.0);
        let mut remaining = 1.0 - f0;
        let mut rungs = Vec::with_capacity(kept.len());
        for (i, price) in kept.iter().enumerate() {
            let fi = self.tp_ladder_fracs.get(i + 1).copied().unwrap_or(0.0);
            if fi <= 0.0 || remaining <= 1e-6 { break; }
            let norm = (fi / remaining).clamp(0.0, 1.0);
            remaining -= fi;
            rungs.push(TpRung { price: *price, exit_frac: norm, idx: (i as u8) + 2 });
        }
        rungs
    }

    /// P1: refresh cached flat level list when HTF data changes.
    /// Builds (price, human-readable desc, tier_str) per source so zone overlays
    /// show meaningful names instead of bare tier strings like "intraday" or "D".
    fn refresh_level_cache(&mut self, ctx: &crate::context::Context) {
        // Hash over first few prices + avwap count to detect changes cheaply.
        let raw_for_hash = ctx.all_levels_with_tier();
        let hash = {
            let mut h: u64 = (raw_for_hash.len() as u64)
                .wrapping_add(self.current_avwap_levels.len() as u64 * 7919);
            for (p, _) in raw_for_hash.iter().take(10) {
                h = h.wrapping_mul(31).wrapping_add(p.to_bits());
            }
            for (p, _) in self.current_avwap_levels.iter().take(6) {
                h = h.wrapping_mul(31).wrapping_add(p.to_bits());
            }
            h
        };
        if hash == self.cached_levels_hash { return; }

        let mut levels: Vec<(f64, String, String)> = Vec::new();

        // HTF levels (pdHigh/pdLow/pdOpen/pdEq for D/W/M)
        for l in ctx.htf_levels() {
            if l.price <= 0.0 || !l.price.is_finite() { continue; }
            let mut field_cap = l.field.clone();
            if let Some(c) = field_cap.get_mut(0..1) { c.make_ascii_uppercase(); }
            levels.push((l.price, format!("pd{}({})", field_cap, l.period), l.period.clone()));
        }

        // Naked POCs
        for &p in ctx.npoc_levels() {
            if p <= 0.0 || !p.is_finite() { continue; }
            levels.push((p, "nPOC(D)".to_string(), "D".to_string()));
        }

        // Multi-TF POCs
        for l in ctx.poc_levels() {
            if l.price <= 0.0 || !l.price.is_finite() { continue; }
            let tier = match l.timeframe.as_str() { "1W"|"W" => "W", "1M"|"M" => "M", _ => "D" };
            levels.push((l.price, format!("POC({})", l.timeframe), tier.to_string()));
        }

        // Untouched opens
        for l in ctx.untouched_open_levels() {
            if l.price <= 0.0 || !l.price.is_finite() { continue; }
            levels.push((l.price, format!("UO({})", l.timeframe), l.timeframe.clone()));
        }

        // HTF Fibonacci levels
        for f in ctx.htf_fibs() {
            if f.price <= 0.0 || !f.price.is_finite() { continue; }
            levels.push((f.price, format!("Fib{:.3}({})", f.fib_ratio, f.timeframe), f.timeframe.clone()));
        }

        // Anchored VWAPs from ctx
        for l in ctx.anchored_vwap_levels() {
            if l.price <= 0.0 || !l.price.is_finite() { continue; }
            let desc = if l.from_high { "aVWAP-H" } else { "aVWAP-L" };
            levels.push((l.price, desc.to_string(), "intraday".to_string()));
        }

        // TPO single prints
        for sp in ctx.single_print_levels() {
            if sp.price <= 0.0 || !sp.price.is_finite() { continue; }
            let tier = match sp.session_kind.as_str() {
                "DAILY"|"D"|"1d" => "D",
                "W"|"1W"         => "W",
                "M"|"1M"         => "M",
                _                => "intraday",
            };
            levels.push((sp.price, format!("SP({})", sp.session_kind), tier.to_string()));
        }

        // Session template (open/high/low)
        if let Some(st) = ctx.session_template() {
            for (p, desc) in [
                (st.session_open,  "sessOpen"),
                (st.session_high,  "sessHigh"),
                (st.session_low,   "sessLow"),
            ] {
                if p > 0.0 && p.is_finite() {
                    levels.push((p, desc.to_string(), "intraday".to_string()));
                }
            }
        }

        // Local anchored VWAP (P3) — distinguish high-anchor vs low-anchor
        for (i, (price, from_high)) in self.current_avwap_levels.iter().enumerate() {
            if *price > 0.0 && price.is_finite() {
                let desc = if *from_high {
                    format!("aVWAP-H#{}", i)
                } else {
                    format!("aVWAP-L#{}", i)
                };
                levels.push((*price, desc, "intraday".to_string()));
            }
        }

        self.cached_all_levels = levels;
        self.cached_levels_hash = hash;
    }

    fn update_trailing_sl(&self, entry: f64, current_trail: Option<f64>, is_long: bool) -> f64 {
        let be = entry;
        if is_long {
            let candidate = self.swing_lows.iter().rev().filter(|s| s.price > entry).map(|s| s.price).next();
            match (candidate, current_trail) {
                (Some(p), Some(c)) => p.max(c), (Some(p), None) => p.max(be),
                (None, Some(c)) => c, (None, None) => be,
            }
        } else {
            let candidate = self.swing_highs.iter().rev().filter(|s| s.price < entry).map(|s| s.price).next();
            match (candidate, current_trail) {
                (Some(p), Some(c)) => p.min(c), (Some(p), None) => p.min(be),
                (None, Some(c)) => c, (None, None) => be,
            }
        }
    }

    // ── SFP ─────────────────────────────────────────────────

    fn bullish_sfp(&self, c: &CandleView) -> Option<usize> {
        self.swing_lows.iter().rev().find(|s| c.low < s.price && c.close > s.price).map(|s| s.depth)
    }
    fn bearish_sfp(&self, c: &CandleView) -> Option<usize> {
        self.swing_highs.iter().rev().find(|s| c.high > s.price && c.close < s.price).map(|s| s.depth)
    }

    // ── Divergence ──────────────────────────────────────────

    /// Check all module-based divergence detectors for active conditions.
    fn check_divergences(&self) -> (bool, bool, Vec<String>, Vec<String>) {
        let mut bull_tags = Vec::new();
        let mut bear_tags = Vec::new();

        let confirmed: [(&DivergenceDetector, &str); 6] = [
            (&self.div_cvd_fine, "CVD(fine)"),
            (&self.div_obv_fine, "OBV(fine)"),
            (&self.div_oi_fine,  "OI(fine)"),
            (&self.div_cvd_med,  "CVD(med)"),
            (&self.div_obv_med,  "OBV(med)"),
            (&self.div_oi_med,   "OI(med)"),
        ];
        for (det, tag) in confirmed {
            if det.has_active_bull() { bull_tags.push(format!("div_{}", tag)); }
            if det.has_active_bear() { bear_tags.push(format!("div_{}", tag)); }
        }

        let tentative: [(&TentativeDivergenceDetector, &str); 6] = [
            (&self.tent_cvd_fine, "CVD(fine)"),
            (&self.tent_obv_fine, "OBV(fine)"),
            (&self.tent_oi_fine,  "OI(fine)"),
            (&self.tent_cvd_med,  "CVD(med)"),
            (&self.tent_obv_med,  "OBV(med)"),
            (&self.tent_oi_med,   "OI(med)"),
        ];
        for (det, tag) in tentative {
            if let Some(evt) = det.latest() {
                let label = format!("tent_{}", tag);
                match evt.kind {
                    DivergenceKind::Bullish => {
                        if !bull_tags.iter().any(|t| t.ends_with(tag)) {
                            bull_tags.push(label);
                        }
                    }
                    DivergenceKind::Bearish => {
                        if !bear_tags.iter().any(|t| t.ends_with(tag)) {
                            bear_tags.push(label);
                        }
                    }
                }
            }
        }

        (!bull_tags.is_empty(), !bear_tags.is_empty(), bull_tags, bear_tags)
    }

    /// Feed zigzag pivot emissions to all divergence detectors.
    fn feed_divergence_pivots(&mut self, ctx: &Context) {
        // Always feed pivot events so detector queues stay current.
        Self::feed_zz_to_detectors(
            ctx, self.zz_tent_fine,
            self.cvd, self.obv, self.oi_series,
            &mut self.div_cvd_fine, &mut self.div_obv_fine, &mut self.div_oi_fine,
            &mut self.tent_cvd_fine, &mut self.tent_obv_fine, &mut self.tent_oi_fine,
        );
        Self::feed_zz_to_detectors(
            ctx, self.zz_tent_med,
            self.cvd, self.obv, self.oi_series,
            &mut self.div_cvd_med, &mut self.div_obv_med, &mut self.div_oi_med,
            &mut self.tent_cvd_med, &mut self.tent_obv_med, &mut self.tent_oi_med,
        );

        // P2: only advance tick-state continuations when a new entry is possible.
        // check_divergences() is only called during Flat detection, so ticking
        // while Long/Short/Wait/Stalk is wasted work.
        if matches!(self.pos, Pos::Flat) {
            let cvd_now = ctx.series(self.cvd).get(0).unwrap_or(f64::NAN);
            let obv_now = ctx.series(self.obv).get(0).unwrap_or(f64::NAN);
            let oi_now  = ctx.series(self.oi_series).get(0).unwrap_or(f64::NAN);
            let ts_now  = ctx.candles().get(0).map(|c| c.ts_ms).unwrap_or(0);

            if cvd_now.is_finite() { self.div_cvd_fine.tick(ts_now, cvd_now); self.div_cvd_med.tick(ts_now, cvd_now); }
            if obv_now.is_finite() { self.div_obv_fine.tick(ts_now, obv_now); self.div_obv_med.tick(ts_now, obv_now); }
            if oi_now.is_finite()  { self.div_oi_fine.tick(ts_now, oi_now);   self.div_oi_med.tick(ts_now, oi_now); }
        }
    }

    fn feed_zz_to_detectors(
        ctx: &Context,
        zz_tok: Token<Vec<PivotEmission>>,
        cvd_tok: Token<f64>, obv_tok: Token<f64>, oi_tok: Token<f64>,
        div_cvd: &mut DivergenceDetector, div_obv: &mut DivergenceDetector, div_oi: &mut DivergenceDetector,
        tent_cvd: &mut TentativeDivergenceDetector, tent_obv: &mut TentativeDivergenceDetector, tent_oi: &mut TentativeDivergenceDetector,
    ) {
        for pv in ctx.get_pivots(zz_tok) {
            let is_confirmed = matches!(pv.pivot_kind.as_str(), "high" | "low" | "main_high" | "main_low");
            let is_tentative = matches!(pv.pivot_kind.as_str(), "tentative_high" | "tentative_low");
            if !is_confirmed && !is_tentative { continue; }

            let offset = find_bar_offset(ctx, pv.ts_ms, 200);
            let cvd_val = offset.and_then(|n| ctx.series(cvd_tok).get(n)).unwrap_or(f64::NAN);
            let obv_val = offset.and_then(|n| ctx.series(obv_tok).get(n)).unwrap_or(f64::NAN);
            let oi_val  = offset.and_then(|n| ctx.series(oi_tok).get(n)).unwrap_or(f64::NAN);

            if is_confirmed {
                if cvd_val.is_finite() { div_cvd.on_pivot(pv.ts_ms, pv.price, pv.is_high, cvd_val); }
                if obv_val.is_finite() { div_obv.on_pivot(pv.ts_ms, pv.price, pv.is_high, obv_val); }
                if oi_val.is_finite()  { div_oi.on_pivot(pv.ts_ms, pv.price, pv.is_high, oi_val); }
                if cvd_val.is_finite() { tent_cvd.on_confirmed_pivot(pv.ts_ms, pv.price, pv.is_high, cvd_val); }
                if obv_val.is_finite() { tent_obv.on_confirmed_pivot(pv.ts_ms, pv.price, pv.is_high, obv_val); }
                if oi_val.is_finite()  { tent_oi.on_confirmed_pivot(pv.ts_ms, pv.price, pv.is_high, oi_val); }
            } else {
                if cvd_val.is_finite() { tent_cvd.on_tentative_pivot(pv.ts_ms, pv.price, pv.is_high, cvd_val); }
                if obv_val.is_finite() { tent_obv.on_tentative_pivot(pv.ts_ms, pv.price, pv.is_high, obv_val); }
                if oi_val.is_finite()  { tent_oi.on_tentative_pivot(pv.ts_ms, pv.price, pv.is_high, oi_val); }
            }
        }
    }

    // ── Wick quality ────────────────────────────────────────

    fn bull_wick_ok(&self, c: &CandleView) -> bool {
        let r = c.high - c.low; r > 0.0 && (c.open.min(c.close) - c.low) / r >= self.min_wick_ratio
    }
    fn bear_wick_ok(&self, c: &CandleView) -> bool {
        let r = c.high - c.low; r > 0.0 && (c.high - c.open.max(c.close)) / r >= self.min_wick_ratio
    }

    fn advance_color_counter(&mut self, bull: bool) {
        if let Some(was) = self.prev_bullish {
            if bull == was {
                self.consecutive_same_color = self.consecutive_same_color.saturating_add(1);
            } else {
                self.consecutive_same_color = 1;
            }
        } else {
            self.consecutive_same_color = 1;
        }
    }

    // ── Confluence ──────────────────────────────────────────

    /// Open interest grew over the last 10 minutes. False without a current reading, because
    /// the tracker then still holds an old change.
    fn oi_rising(&self, c: &CandleView, ts: i64) -> bool {
        c.open_interest.is_some()
            && self.oi_tracker.change_pct(ts, 10).is_some_and(|p| p > self.oi_change_pct_threshold)
    }
    fn bull_trap(&self, c: &CandleView, ts: i64) -> bool {
        self.oi_rising(c, ts)
            && c.delta.map(|d| d < 0.0).unwrap_or(false)
            && c.close >= c.open && self.vol_tracker.is_spike(1.5)
    }
    fn bear_trap(&self, c: &CandleView, ts: i64) -> bool {
        self.oi_rising(c, ts)
            && c.delta.map(|d| d > 0.0).unwrap_or(false)
            && c.close <= c.open && self.vol_tracker.is_spike(1.5)
    }
    fn bull_absorption(c: &CandleView) -> bool { c.delta.map(|d| d < 0.0 && c.close > c.open).unwrap_or(false) }
    fn bear_absorption(c: &CandleView) -> bool { c.delta.map(|d| d > 0.0 && c.close < c.open).unwrap_or(false) }

    // Proper L2 absorption: in the 10s before bar_ts_ns, did passive bid volume
    // spike to 2× average and then drop ≥30% while price held within 1 tick?
    fn check_bull_absorption_book(&self, bar_ts_ns: i64) -> bool {
        let window_start = bar_ts_ns - 10_000_000_000; // 10s
        let window: Vec<&crate::book_snapshot::BookSnapshot> = self.book_buf.iter()
            .filter(|s| s.ts_ns >= window_start && s.ts_ns <= bar_ts_ns)
            .collect();
        if window.len() < 5 { return false; }
        let avg_bid: f64 = window.iter().map(|s| s.bid_vol).sum::<f64>() / window.len() as f64;
        let max_bid: f64 = window.iter().map(|s| s.bid_vol).fold(0.0_f64, f64::max);
        let last_bid: f64 = window.last().map(|s| s.bid_vol).unwrap_or(0.0);
        let price_hi: f64 = window.iter().map(|s| s.best_ask).fold(f64::MIN, f64::max);
        let price_lo: f64 = window.iter().map(|s| s.best_bid).fold(f64::MAX, f64::min);
        max_bid > avg_bid * 2.0
            && last_bid < max_bid * 0.70
            && (price_hi - price_lo) <= self.book_buf_tick
    }

    fn check_bear_absorption_book(&self, bar_ts_ns: i64) -> bool {
        let window_start = bar_ts_ns - 10_000_000_000;
        let window: Vec<&crate::book_snapshot::BookSnapshot> = self.book_buf.iter()
            .filter(|s| s.ts_ns >= window_start && s.ts_ns <= bar_ts_ns)
            .collect();
        if window.len() < 5 { return false; }
        let avg_ask: f64 = window.iter().map(|s| s.ask_vol).sum::<f64>() / window.len() as f64;
        let max_ask: f64 = window.iter().map(|s| s.ask_vol).fold(0.0_f64, f64::max);
        let last_ask: f64 = window.last().map(|s| s.ask_vol).unwrap_or(0.0);
        let price_hi: f64 = window.iter().map(|s| s.best_ask).fold(f64::MIN, f64::max);
        let price_lo: f64 = window.iter().map(|s| s.best_bid).fold(f64::MAX, f64::min);
        max_ask > avg_ask * 2.0
            && last_ask < max_ask * 0.70
            && (price_hi - price_lo) <= self.book_buf_tick
    }

    pub fn push_book_snapshot(&mut self, snap: &crate::book_snapshot::BookSnapshot) {
        if self.book_buf.back().map_or(false, |last| last.ts_ns >= snap.ts_ns) {
            return;
        }
        self.book_buf.push_back(snap.clone());
        let cutoff = snap.ts_ns - 60_000_000_000;
        while self.book_buf.front().map_or(false, |s| s.ts_ns < cutoff) {
            self.book_buf.pop_front();
        }
    }

    fn has_bull_confl(&self, c: &CandleView, _ctx: &Context, ts: i64) -> bool {
        let (has_div, _, _, _) = self.check_divergences();
        let absorption = if !self.book_buf.is_empty() {
            self.check_bull_absorption_book(ts * 1_000_000)
        } else {
            Self::bull_absorption(c)
        };
        has_div || absorption || self.bull_trap(c, ts)
            || self.vol_tracker.is_spike(self.vol_spike_mult)
    }

    fn has_bear_confl(&self, c: &CandleView, _ctx: &Context, ts: i64) -> bool {
        let (_, has_div, _, _) = self.check_divergences();
        let absorption = if !self.book_buf.is_empty() {
            self.check_bear_absorption_book(ts * 1_000_000)
        } else {
            Self::bear_absorption(c)
        };
        has_div || absorption || self.bear_trap(c, ts)
            || self.vol_tracker.is_spike(self.vol_spike_mult)
    }

    // ── Session ─────────────────────────────────────────────

    fn is_near_session_open(ts: i64) -> bool {
        let h = ((ts / 3_600_000) % 24) as u8;
        let m = ((ts / 60_000) % 60) as u8;
        matches!((h, m), (0, 0..=15) | (23, 45..=59) | (8, 0..=15) | (7, 45..=59) | (13, 15..=45) | (14, 0..=15))
    }

    // ── Momentum exhaustion ─────────────────────────────────

    fn momentum_exhausted(&self, c: &CandleView, ctx: &Context, is_long: bool) -> bool {
        let mut s = 0u8;
        let cn = ctx.series(self.cvd).get(0).unwrap_or(0.0);
        let cp = ctx.series(self.cvd).get(3).unwrap_or(cn);
        if is_long && cn < cp { s += 1; }
        if !is_long && cn > cp { s += 1; }
        if let Some(d) = c.delta { if is_long && d < 0.0 { s += 1; } if !is_long && d > 0.0 { s += 1; } }
        let (avg, cur) = self.vol_tracker.avg_and_current();
        if avg > 0.0 && cur < avg * 0.6 { s += 1; }
        s >= 2
    }

    // ── Label builder ───────────────────────────────────────

    fn add_retest(label: &str) -> String {
        if let Some(colon_pos) = label.find(": ") {
            let dir = &label[..colon_pos];
            let confluences = &label[colon_pos + 2..];
            if let Some(rest) = confluences.strip_prefix("retest(") {
                if let Some(n_end) = rest.find(')') {
                    if let Ok(n) = rest[..n_end].parse::<u32>() {
                        let after = &rest[n_end + 1..];
                        return format!("{}: retest({}){}", dir, n + 1, after);
                    }
                }
            }
            return format!("{}: retest(1) + {}", dir, confluences);
        }
        format!("retest(1) {}", label)
    }

    fn build_label(
        &self, dir: &str, level_descs: &[String], tier: TfTier,
        sfp: Option<usize>, divs: &[String], has_trap: bool,
        abs_ratio: f64, trap_oi_pct: f64, vol_ratio: f64,
        wick_ratio: f64, sess: bool,
    ) -> String {
        let mut p: Vec<String> = Vec::new();
        p.push(format!("tier({:?})", tier));
        for ld in level_descs.iter().take(3) {
            p.push(format!("level({})", ld));
        }
        if level_descs.len() > 3 {
            p.push(format!("lvl_cnt({})", level_descs.len()));
        }
        if let Some(d) = sfp { p.push(format!("SFP(d{})", d)); }
        for tag in divs { p.push(tag.clone()); }
        let div_confirmed = divs.iter().filter(|t| t.starts_with("div_")).count();
        if div_confirmed >= 2 { p.push(format!("div_stack({})", div_confirmed)); }
        if      abs_ratio >= 0.5 { p.push("absorption(strong)".into()); }
        else if abs_ratio >= 0.2 { p.push("absorption(mid)".into()); }
        else if abs_ratio >  0.0 { p.push("absorption(weak)".into()); }
        if has_trap  { p.push(format!("trap(oi{:.1}%)", trap_oi_pct)); }
        if !has_trap {
            if      vol_ratio >= 4.0 { p.push("vol_spike(4x)".into()); }
            else if vol_ratio >= 3.0 { p.push("vol_spike(3x)".into()); }
            else if vol_ratio >= 2.0 { p.push("vol_spike(2x)".into()); }
        }
        if      wick_ratio >= 0.7 { p.push("wick(strong)".into()); }
        else if wick_ratio >= 0.5 { p.push("wick(mid)".into()); }
        if sess { p.push("session".into()); }
        if p.len() == 1 { p.push("no_filter".into()); }
        format!("{}: {}", dir, p.join(" + "))
    }

    // ═══════════════════════════════════════════════════════════
    // 1A: Vol_spike-only suppression
    // ═══════════════════════════════════════════════════════════

    /// Returns true → signal should be SUPPRESSED.
    /// vol_spike alone (no level, no SFP, no div/abs/trap) is not enough.
    fn should_suppress_vol_spike_only(
        at_level: bool, sfp: Option<usize>,
        has_div: bool, has_abs: bool, has_trap: bool, vol_spike: bool,
    ) -> bool {
        if at_level || sfp.is_some() || has_div || has_abs || has_trap { return false; }
        vol_spike  // only vol_spike (± session) remains → suppress
    }

    // ═══════════════════════════════════════════════════════════
    // 1B: SL cooldown helpers
    // ═══════════════════════════════════════════════════════════

    fn record_sl_event(&mut self, price: f64, ts_ms: i64) {
        self.recent_sl.push_back(SlCooldownEntry {
            price, _ts_ms: ts_ms, candles_remaining: self.sl_cooldown_candles,
        });
        while self.recent_sl.len() > 20 { self.recent_sl.pop_front(); }
    }

    fn tick_sl_cooldowns(&mut self) {
        for e in self.recent_sl.iter_mut() { e.candles_remaining = e.candles_remaining.saturating_sub(1); }
        self.recent_sl.retain(|e| e.candles_remaining > 0);
    }

    fn in_sl_cooldown_zone(&self, price: f64) -> bool {
        self.recent_sl.iter().any(|e| {
            e.candles_remaining > 0 && (price - e.price).abs() <= e.price * self.sl_cooldown_zone_pct
        })
    }

    /// Returns `(sl_check_low, sl_check_high, is_mark_derived)` for the SL comparisons
    /// in `check_exits`. For longs, `sl_check_low` is compared against `effective_sl ≥ low`.
    /// For shorts, `sl_check_high` is compared against `effective_sl ≤ high`.
    ///
    /// When a live mark price subscription is active (`last_mark_price > 0`), uses the
    /// real mark price. Otherwise approximates according to `mark_price_source`:
    /// - "midpoint": `(high + low) / 2 + mark_basis`; mark never reaches last-price wick extremes
    /// - anything else (incl. "ticker" in backtest, "funding_snap" with no data): falls back to
    ///   bar extremes, preserving the pre-mark legacy behaviour.
    fn mark_sl_extremes(&self, c: &CandleView) -> (f64, f64, bool) {
        if self.last_mark_price > 0.0 {
            return (self.last_mark_price, self.last_mark_price, true);
        }
        match self.mark_price_source.as_str() {
            "midpoint" => {
                let mid = (c.high + c.low) / 2.0 + self.mark_basis;
                (mid, mid, true)
            }
            _ => (c.low, c.high, false),
        }
    }

    // ── Fee-aware entry computation ─────────────────────────

    fn try_long_entry(
        &self, c: &CandleView, sl: f64, tier: TfTier,
        acr5: f64, acr10: f64, ctx: &Context, tr: &mut crate::types::TraceLog,
    ) -> Option<(f64, f64, f64, f64, Option<f64>)> {
        let sc = tier.tp_multiplier();
        let a5 = if acr5 > 0.0 { acr5 } else { 100.0 };
        let a10 = if acr10 > 0.0 { acr10 } else { 200.0 };
        let entry = c.open;
        // ATR-floor the SL: for longs, SL must sit *below* entry by at least
        // `sl_atr_mult × acr5`. Use whichever is FURTHER below entry — the
        // signal-bar low or the ATR floor. risk_pct-based sizing then
        // proportionally shrinks the position so $ risk stays constant.
        let sl = if self.sl_atr_mult > 0.0 {
            let atr_floor = entry - self.sl_atr_mult * a5;
            sl.min(atr_floor)
        } else {
            sl
        };
        let raw1 = a5 * self.tp1_mult * sc; let raw2 = a10 * self.tp2_mult * sc;
        let (eff1, ok) = self.fees.effective_tp1(raw1, entry);
        let eff2 = self.fees.effective_tp2(raw2, eff1, entry);
        tr.metric("raw_tp1", raw1); tr.metric("raw_tp2", raw2);
        tr.metric("eff_tp1", eff1); tr.metric("eff_tp2", eff2);
        tr.metric("fee_gate", if ok { 1.0 } else { 0.0 });
        if !ok { tr.note("SKIP — ACR too thin for fees"); return None; }
        let raw_tp1 = entry + eff1; let raw_tp2 = entry + eff2;
        let (tp1, tp2) = self.snap_tp_to_level(entry, raw_tp1, raw_tp2, true, ctx);
        let tp3 = if tier.has_runner() { self.next_level_beyond(tp2, entry, true, ctx) } else { None };
        tr.metric("entry", entry); tr.metric("sl", sl); tr.metric("tp1", tp1); tr.metric("tp2", tp2);
        Some((entry, sl, tp1, tp2, tp3))
    }

    fn try_short_entry(
        &self, c: &CandleView, sl: f64, tier: TfTier,
        acr5: f64, acr10: f64, ctx: &Context, tr: &mut crate::types::TraceLog,
    ) -> Option<(f64, f64, f64, f64, Option<f64>)> {
        let sc = tier.tp_multiplier();
        let a5 = if acr5 > 0.0 { acr5 } else { 100.0 };
        let a10 = if acr10 > 0.0 { acr10 } else { 200.0 };
        let entry = c.open;
        // ATR-floor for shorts: SL must sit *above* entry by at least
        // `sl_atr_mult × acr5`. Use whichever is FURTHER above entry.
        let sl = if self.sl_atr_mult > 0.0 {
            let atr_floor = entry + self.sl_atr_mult * a5;
            sl.max(atr_floor)
        } else {
            sl
        };
        let raw1 = a5 * self.tp1_mult * sc; let raw2 = a10 * self.tp2_mult * sc;
        let (eff1, ok) = self.fees.effective_tp1(raw1, entry);
        let eff2 = self.fees.effective_tp2(raw2, eff1, entry);
        tr.metric("fee_gate", if ok { 1.0 } else { 0.0 });
        if !ok { tr.note("SKIP — ACR too thin for fees"); return None; }
        let raw_tp1 = entry - eff1; let raw_tp2 = entry - eff2;
        let (tp1, tp2) = self.snap_tp_to_level(entry, raw_tp1, raw_tp2, false, ctx);
        let tp3 = if tier.has_runner() { self.next_level_beyond(tp2, entry, false, ctx) } else { None };
        tr.metric("entry", entry); tr.metric("sl", sl); tr.metric("tp1", tp1); tr.metric("tp2", tp2);
        Some((entry, sl, tp1, tp2, tp3))
    }

    // ── Exit management ─────────────────────────────────────

    fn check_exits(&mut self, c: &CandleView, ctx: &Context, tr: &mut crate::types::TraceLog) -> Option<Decision> {
        // Update MAE/MFE before exit checks
        match &mut self.pos {
            Pos::Long { mae, mfe, mae_bars, mfe_bars, bar_count, entry, .. } => {
                let e = *entry;
                let runup = c.high - e;
                let drawdown = e - c.low;
                if runup    > *mfe { *mfe_bars = *bar_count; *mfe = runup; }
                if drawdown > *mae { *mae_bars = *bar_count; *mae = drawdown; }
                *bar_count = bar_count.saturating_add(1);
            }
            Pos::Short { mae, mfe, mae_bars, mfe_bars, bar_count, entry, .. } => {
                let e = *entry;
                let runup = e - c.low;
                let drawdown = c.high - e;
                if runup    > *mfe { *mfe_bars = *bar_count; *mfe = runup; }
                if drawdown > *mae { *mae_bars = *bar_count; *mae = drawdown; }
                *bar_count = bar_count.saturating_add(1);
            }
            _ => {}
        }

        // H018: when a structural ladder is active for this trade, the ladder
        // path fully owns the exit decision (SL/BE/rungs/trailing). The legacy
        // TP1/TP2/TP3 branches below are bypassed.
        if self.ladder_active {
            return self.check_ladder_exit(c, tr);
        }

        let (mark_low, mark_high, is_mark) = self.mark_sl_extremes(c);

        match self.pos.clone() {
            Pos::Long { entry, sl, tp1, tp2, tp1_hit, tp2_hit, tp3_target, trailing_sl, tier, ref label,
                        mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: _ } => {
                let effective_sl = if tp2_hit { trailing_sl.unwrap_or(entry) } else { sl };
                if mark_low <= effective_sl {
                    if is_mark { self.mark_triggered_exits += 1; }
                    self.record_sl_event(effective_sl, c.ts_ms);
                    self.set_pos(Pos::Flat); tr.note("Long SL");
                    let exit_label = if tp2_hit { format!("trail_stop | {}", label) } else { format!("SL | {}", label) };
                    let exit_extra = DecisionExtra::CctrExit(CctrExitFeatures {
                        mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: is_mark });
                    return Some(Decision { side: Side::LongExitSl, entry: effective_sl,
                        stop_loss: None, take_profit: None, exit_size_pct: Some(1.0),
                        label: Some(exit_label), ts_override: None, extra: Some(exit_extra) });
                }
                if !tp1_hit && c.high >= tp1 {
                    let (tp1_pct, _, _) = tier.split();
                    self.set_pos(Pos::Long { entry, sl: entry, tp1, tp2, tp1_hit: true, tp2_hit: false,
                        tp3_target, trailing_sl: None, tier, label: label.clone(),
                        mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                    tr.note("Long TP1 → BE");
                    return Some(Decision { side: Side::LongExitTp, entry: tp1,
                        stop_loss: None, take_profit: None, exit_size_pct: Some(tp1_pct),
                        label: Some(format!("TP1 | {}", label)), ts_override: None, extra: None });
                }
                if tp1_hit && !tp2_hit && c.high >= tp2 {
                    let (tp1_pct, tp2_pct, tp3_pct) = tier.split();
                    if tp3_pct > 0.0 && tp3_target.is_some() {
                        let remaining = 1.0 - tp1_pct;
                        let tp2_exit = if remaining > 0.0 { tp2_pct / remaining } else { 1.0 };
                        let trail = self.update_trailing_sl(entry, None, true);
                        self.set_pos(Pos::Long { entry, sl: entry, tp1, tp2, tp1_hit: true, tp2_hit: true,
                            tp3_target, trailing_sl: Some(trail), tier, label: label.clone(),
                            mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                        return Some(Decision { side: Side::LongExitTp, entry: tp2,
                            stop_loss: None, take_profit: None, exit_size_pct: Some(tp2_exit),
                            label: Some(format!("TP2 | {}", label)), ts_override: None, extra: None });
                    } else {
                        let exit_extra = DecisionExtra::CctrExit(CctrExitFeatures {
                            mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                        self.set_pos(Pos::Flat);
                        return Some(Decision { side: Side::LongExitTp, entry: tp2,
                            stop_loss: None, take_profit: None, exit_size_pct: Some(1.0),
                            label: Some(format!("TP2 | {}", label)), ts_override: None, extra: Some(exit_extra) });
                    }
                }
                if tp2_hit {
                    let new_trail = self.update_trailing_sl(entry, trailing_sl, true);
                    if (new_trail - trailing_sl.unwrap_or(entry)).abs() > 0.01 {
                        self.set_pos(Pos::Long { entry, sl: entry, tp1, tp2, tp1_hit: true, tp2_hit: true,
                            tp3_target, trailing_sl: Some(new_trail), tier, label: label.clone(),
                            mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                    }
                    if let Some(t3) = tp3_target {
                        if c.high >= t3 {
                            let exit_extra = DecisionExtra::CctrExit(CctrExitFeatures {
                                mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                            self.set_pos(Pos::Flat);
                            return Some(Decision { side: Side::LongExitTp, entry: t3,
                                stop_loss: None, take_profit: None, exit_size_pct: Some(1.0),
                                label: Some(format!("TP3 | {}", label)), ts_override: None, extra: Some(exit_extra) });
                        }
                    }
                    return None;
                }
                if tp1_hit && !tp2_hit && self.momentum_exhausted(c, ctx, true) {
                    let exit_extra = DecisionExtra::CctrExit(CctrExitFeatures {
                        mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                    self.set_pos(Pos::Flat);
                    return Some(Decision { side: Side::LongExitTp, entry: c.close,
                        stop_loss: None, take_profit: None, exit_size_pct: Some(1.0),
                        label: Some(format!("exhaustion | {}", label)), ts_override: None, extra: Some(exit_extra) });
                }
            }
            Pos::Short { entry, sl, tp1, tp2, tp1_hit, tp2_hit, tp3_target, trailing_sl, tier, ref label,
                         mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: _ } => {
                let effective_sl = if tp2_hit { trailing_sl.unwrap_or(entry) } else { sl };
                if mark_high >= effective_sl {
                    if is_mark { self.mark_triggered_exits += 1; }
                    self.record_sl_event(effective_sl, c.ts_ms);
                    self.set_pos(Pos::Flat); tr.note("Short SL");
                    let exit_label = if tp2_hit { format!("trail_stop | {}", label) } else { format!("SL | {}", label) };
                    let exit_extra = DecisionExtra::CctrExit(CctrExitFeatures {
                        mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: is_mark });
                    return Some(Decision { side: Side::ShortExitSl, entry: effective_sl,
                        stop_loss: None, take_profit: None, exit_size_pct: Some(1.0),
                        label: Some(exit_label), ts_override: None, extra: Some(exit_extra) });
                }
                if !tp1_hit && c.low <= tp1 {
                    let (tp1_pct, _, _) = tier.split();
                    self.set_pos(Pos::Short { entry, sl: entry, tp1, tp2, tp1_hit: true, tp2_hit: false,
                        tp3_target, trailing_sl: None, tier, label: label.clone(),
                        mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                    return Some(Decision { side: Side::ShortExitTp, entry: tp1,
                        stop_loss: None, take_profit: None, exit_size_pct: Some(tp1_pct),
                        label: Some(format!("TP1 | {}", label)), ts_override: None, extra: None });
                }
                if tp1_hit && !tp2_hit && c.low <= tp2 {
                    let (tp1_pct, tp2_pct, tp3_pct) = tier.split();
                    if tp3_pct > 0.0 && tp3_target.is_some() {
                        let remaining = 1.0 - tp1_pct;
                        let tp2_exit = if remaining > 0.0 { tp2_pct / remaining } else { 1.0 };
                        let trail = self.update_trailing_sl(entry, None, false);
                        self.set_pos(Pos::Short { entry, sl: entry, tp1, tp2, tp1_hit: true, tp2_hit: true,
                            tp3_target, trailing_sl: Some(trail), tier, label: label.clone(),
                            mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                        return Some(Decision { side: Side::ShortExitTp, entry: tp2,
                            stop_loss: None, take_profit: None, exit_size_pct: Some(tp2_exit),
                            label: Some(format!("TP2 | {}", label)), ts_override: None, extra: None });
                    } else {
                        let exit_extra = DecisionExtra::CctrExit(CctrExitFeatures {
                            mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                        self.set_pos(Pos::Flat);
                        return Some(Decision { side: Side::ShortExitTp, entry: tp2,
                            stop_loss: None, take_profit: None, exit_size_pct: Some(1.0),
                            label: Some(format!("TP2 | {}", label)), ts_override: None, extra: Some(exit_extra) });
                    }
                }
                if tp2_hit {
                    let new_trail = self.update_trailing_sl(entry, trailing_sl, false);
                    if (new_trail - trailing_sl.unwrap_or(entry)).abs() > 0.01 {
                        self.set_pos(Pos::Short { entry, sl: entry, tp1, tp2, tp1_hit: true, tp2_hit: true,
                            tp3_target, trailing_sl: Some(new_trail), tier, label: label.clone(),
                            mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                    }
                    if let Some(t3) = tp3_target {
                        if c.low <= t3 {
                            let exit_extra = DecisionExtra::CctrExit(CctrExitFeatures {
                                mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                            self.set_pos(Pos::Flat);
                            return Some(Decision { side: Side::ShortExitTp, entry: t3,
                                stop_loss: None, take_profit: None, exit_size_pct: Some(1.0),
                                label: Some(format!("TP3 | {}", label)), ts_override: None, extra: Some(exit_extra) });
                        }
                    }
                    return None;
                }
                if tp1_hit && !tp2_hit && self.momentum_exhausted(c, ctx, false) {
                    let exit_extra = DecisionExtra::CctrExit(CctrExitFeatures {
                        mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                    self.set_pos(Pos::Flat);
                    return Some(Decision { side: Side::ShortExitTp, entry: c.close,
                        stop_loss: None, take_profit: None, exit_size_pct: Some(1.0),
                        label: Some(format!("exhaustion | {}", label)), ts_override: None, extra: Some(exit_extra) });
                }
            }
            _ => {}
        }
        None
    }

    /// H018: exit decision for a trade running on the structural TP ladder.
    /// Owns SL → BE → rung scale-outs → trailing for the final tranche. Mirrors
    /// `tp2_hit`/`trailing_sl` into the `Pos` struct so the intrabar and
    /// mark-price SL paths (which read those fields directly) stay correct.
    fn check_ladder_exit(&mut self, c: &CandleView, tr: &mut crate::types::TraceLog) -> Option<Decision> {
        let (mark_low, mark_high, is_mark) = self.mark_sl_extremes(c);
        match self.pos.clone() {
            Pos::Long { entry, sl, tp1, tp2, tp1_hit, tp2_hit, tp3_target, trailing_sl, tier, ref label,
                        mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: _ } => {
                // tp2_hit doubles as "rungs exhausted, trailing active".
                let effective_sl = if tp2_hit { trailing_sl.unwrap_or(entry) }
                                   else if tp1_hit { entry } else { sl };
                if mark_low <= effective_sl {
                    if is_mark { self.mark_triggered_exits += 1; }
                    self.record_sl_event(effective_sl, c.ts_ms);
                    self.set_pos(Pos::Flat);
                    let exit_label = if tp2_hit { format!("trail_stop | {}", label) } else { format!("SL | {}", label) };
                    tr.note(if tp2_hit { "Long ladder trail-stop" } else { "Long ladder SL" });
                    let exit_extra = DecisionExtra::CctrExit(CctrExitFeatures {
                        mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: is_mark });
                    return Some(Decision { side: Side::LongExitSl, entry: effective_sl,
                        stop_loss: None, take_profit: None, exit_size_pct: Some(1.0),
                        label: Some(exit_label), ts_override: None, extra: Some(exit_extra) });
                }
                // TP1 — recover cost, move SL to break-even.
                if !tp1_hit && c.high >= tp1 {
                    let f0 = self.tp_ladder_fracs.first().copied().unwrap_or(0.5).clamp(0.0, 1.0);
                    self.set_pos(Pos::Long { entry, sl: entry, tp1, tp2, tp1_hit: true, tp2_hit: false,
                        tp3_target, trailing_sl: None, tier, label: label.clone(),
                        mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                    tr.note("Long ladder TP1 → BE");
                    return Some(Decision { side: Side::LongExitTp, entry: tp1,
                        stop_loss: None, take_profit: None, exit_size_pct: Some(f0),
                        label: Some(format!("TP1 | {}", label)), ts_override: None, extra: None });
                }
                // Runner: scale out at each structural rung, then trail.
                if tp1_hit {
                    if let Some(rung) = self.tp_ladder.first().copied() {
                        if c.high >= rung.price {
                            self.tp_ladder.remove(0);
                            let now_trailing = self.tp_ladder.is_empty();
                            let trail = if now_trailing { Some(self.update_trailing_sl(entry, None, true)) } else { None };
                            self.set_pos(Pos::Long { entry, sl: entry, tp1, tp2, tp1_hit: true,
                                tp2_hit: now_trailing, tp3_target, trailing_sl: trail, tier, label: label.clone(),
                                mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                            tr.note("Long ladder rung");
                            return Some(Decision { side: Side::LongExitTp, entry: rung.price,
                                stop_loss: None, take_profit: None, exit_size_pct: Some(rung.exit_frac),
                                label: Some(format!("TP{} | {}", rung.idx, label)), ts_override: None, extra: None });
                        }
                    } else if tp2_hit {
                        // Final tranche trailing — advance the swing-anchored stop.
                        let new_trail = self.update_trailing_sl(entry, trailing_sl, true);
                        if (new_trail - trailing_sl.unwrap_or(entry)).abs() > 0.01 {
                            self.set_pos(Pos::Long { entry, sl: entry, tp1, tp2, tp1_hit: true, tp2_hit: true,
                                tp3_target, trailing_sl: Some(new_trail), tier, label: label.clone(),
                                mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                        }
                    }
                }
            }
            Pos::Short { entry, sl, tp1, tp2, tp1_hit, tp2_hit, tp3_target, trailing_sl, tier, ref label,
                         mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: _ } => {
                let effective_sl = if tp2_hit { trailing_sl.unwrap_or(entry) }
                                   else if tp1_hit { entry } else { sl };
                if mark_high >= effective_sl {
                    if is_mark { self.mark_triggered_exits += 1; }
                    self.record_sl_event(effective_sl, c.ts_ms);
                    self.set_pos(Pos::Flat);
                    let exit_label = if tp2_hit { format!("trail_stop | {}", label) } else { format!("SL | {}", label) };
                    tr.note(if tp2_hit { "Short ladder trail-stop" } else { "Short ladder SL" });
                    let exit_extra = DecisionExtra::CctrExit(CctrExitFeatures {
                        mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: is_mark });
                    return Some(Decision { side: Side::ShortExitSl, entry: effective_sl,
                        stop_loss: None, take_profit: None, exit_size_pct: Some(1.0),
                        label: Some(exit_label), ts_override: None, extra: Some(exit_extra) });
                }
                if !tp1_hit && c.low <= tp1 {
                    let f0 = self.tp_ladder_fracs.first().copied().unwrap_or(0.5).clamp(0.0, 1.0);
                    self.set_pos(Pos::Short { entry, sl: entry, tp1, tp2, tp1_hit: true, tp2_hit: false,
                        tp3_target, trailing_sl: None, tier, label: label.clone(),
                        mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                    tr.note("Short ladder TP1 → BE");
                    return Some(Decision { side: Side::ShortExitTp, entry: tp1,
                        stop_loss: None, take_profit: None, exit_size_pct: Some(f0),
                        label: Some(format!("TP1 | {}", label)), ts_override: None, extra: None });
                }
                if tp1_hit {
                    if let Some(rung) = self.tp_ladder.first().copied() {
                        if c.low <= rung.price {
                            self.tp_ladder.remove(0);
                            let now_trailing = self.tp_ladder.is_empty();
                            let trail = if now_trailing { Some(self.update_trailing_sl(entry, None, false)) } else { None };
                            self.set_pos(Pos::Short { entry, sl: entry, tp1, tp2, tp1_hit: true,
                                tp2_hit: now_trailing, tp3_target, trailing_sl: trail, tier, label: label.clone(),
                                mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                            tr.note("Short ladder rung");
                            return Some(Decision { side: Side::ShortExitTp, entry: rung.price,
                                stop_loss: None, take_profit: None, exit_size_pct: Some(rung.exit_frac),
                                label: Some(format!("TP{} | {}", rung.idx, label)), ts_override: None, extra: None });
                        }
                    } else if tp2_hit {
                        let new_trail = self.update_trailing_sl(entry, trailing_sl, false);
                        if (new_trail - trailing_sl.unwrap_or(entry)).abs() > 0.01 {
                            self.set_pos(Pos::Short { entry, sl: entry, tp1, tp2, tp1_hit: true, tp2_hit: true,
                                tp3_target, trailing_sl: Some(new_trail), tier, label: label.clone(),
                                mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                        }
                    }
                }
            }
            _ => {}
        }
        None
    }

    /// Real-time mark price SL/TP check. Called by the NT wrapper's `on_mark_price` callback.
    /// Updates `last_mark_price` and returns a Decision if the mark price crosses SL or TP.
    pub fn check_sl_tp_at(&mut self, mark_price: f64, _ctx: &Context, tr: &mut crate::types::TraceLog) -> Option<Decision> {
        self.last_mark_price = mark_price;
        // H018: ladder trades are managed exclusively by the bar-close ladder
        // path (check_ladder_exit). Skip the legacy mark-price TP logic here so
        // it can't double-fire against ladder rungs. (Backtest uses bar-close
        // exits anyway; this only affects the live mark-price subscription.)
        if self.ladder_active { return None; }
        match self.pos.clone() {
            Pos::Long { entry, sl, tp1, tp2, tp1_hit, tp2_hit, tp3_target, trailing_sl, tier,
                        ref label, mae, mfe, mae_bars, mfe_bars, bar_count, .. } => {
                let effective_sl = if tp2_hit { trailing_sl.unwrap_or(entry) } else { sl };
                if mark_price <= effective_sl {
                    self.mark_triggered_exits += 1;
                    self.record_sl_event(effective_sl, 0);
                    self.set_pos(Pos::Flat); tr.note("Long SL (mark)");
                    let exit_label = if tp2_hit { format!("trail_stop | {}", label) } else { format!("SL | {}", label) };
                    let exit_extra = DecisionExtra::CctrExit(CctrExitFeatures {
                        mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: true });
                    return Some(Decision { side: Side::LongExitSl, entry: effective_sl,
                        stop_loss: None, take_profit: None, exit_size_pct: Some(1.0),
                        label: Some(exit_label), ts_override: None, extra: Some(exit_extra) });
                }
                if !tp1_hit && mark_price >= tp1 {
                    let (tp1_pct, _, _) = tier.split();
                    self.set_pos(Pos::Long { entry, sl: entry, tp1, tp2, tp1_hit: true, tp2_hit: false,
                        tp3_target, trailing_sl: None, tier, label: label.clone(),
                        mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                    tr.note("Long TP1 → BE (mark)");
                    return Some(Decision { side: Side::LongExitTp, entry: tp1,
                        stop_loss: None, take_profit: None, exit_size_pct: Some(tp1_pct),
                        label: Some(format!("TP1 | {}", label)), ts_override: None, extra: None });
                }
                if tp1_hit && !tp2_hit && mark_price >= tp2 {
                    let (tp1_pct, tp2_pct, tp3_pct) = tier.split();
                    if tp3_pct > 0.0 && tp3_target.is_some() {
                        let remaining = 1.0 - tp1_pct;
                        let tp2_exit = if remaining > 0.0 { tp2_pct / remaining } else { 1.0 };
                        let trail = self.update_trailing_sl(entry, None, true);
                        self.set_pos(Pos::Long { entry, sl: entry, tp1, tp2, tp1_hit: true, tp2_hit: true,
                            tp3_target, trailing_sl: Some(trail), tier, label: label.clone(),
                            mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                        return Some(Decision { side: Side::LongExitTp, entry: tp2,
                            stop_loss: None, take_profit: None, exit_size_pct: Some(tp2_exit),
                            label: Some(format!("TP2 | {}", label)), ts_override: None, extra: None });
                    } else {
                        let exit_extra = DecisionExtra::CctrExit(CctrExitFeatures {
                            mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                        self.set_pos(Pos::Flat);
                        return Some(Decision { side: Side::LongExitTp, entry: tp2,
                            stop_loss: None, take_profit: None, exit_size_pct: Some(1.0),
                            label: Some(format!("TP2 | {}", label)), ts_override: None, extra: Some(exit_extra) });
                    }
                }
                if tp2_hit {
                    if let Some(t3) = tp3_target {
                        if mark_price >= t3 {
                            let exit_extra = DecisionExtra::CctrExit(CctrExitFeatures {
                                mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                            self.set_pos(Pos::Flat);
                            return Some(Decision { side: Side::LongExitTp, entry: t3,
                                stop_loss: None, take_profit: None, exit_size_pct: Some(1.0),
                                label: Some(format!("TP3 | {}", label)), ts_override: None, extra: Some(exit_extra) });
                        }
                    }
                }
            }
            Pos::Short { entry, sl, tp1, tp2, tp1_hit, tp2_hit, tp3_target, trailing_sl, tier,
                         ref label, mae, mfe, mae_bars, mfe_bars, bar_count, .. } => {
                let effective_sl = if tp2_hit { trailing_sl.unwrap_or(entry) } else { sl };
                if mark_price >= effective_sl {
                    self.mark_triggered_exits += 1;
                    self.record_sl_event(effective_sl, 0);
                    self.set_pos(Pos::Flat); tr.note("Short SL (mark)");
                    let exit_label = if tp2_hit { format!("trail_stop | {}", label) } else { format!("SL | {}", label) };
                    let exit_extra = DecisionExtra::CctrExit(CctrExitFeatures {
                        mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: true });
                    return Some(Decision { side: Side::ShortExitSl, entry: effective_sl,
                        stop_loss: None, take_profit: None, exit_size_pct: Some(1.0),
                        label: Some(exit_label), ts_override: None, extra: Some(exit_extra) });
                }
                if !tp1_hit && mark_price <= tp1 {
                    let (tp1_pct, _, _) = tier.split();
                    self.set_pos(Pos::Short { entry, sl: entry, tp1, tp2, tp1_hit: true, tp2_hit: false,
                        tp3_target, trailing_sl: None, tier, label: label.clone(),
                        mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                    return Some(Decision { side: Side::ShortExitTp, entry: tp1,
                        stop_loss: None, take_profit: None, exit_size_pct: Some(tp1_pct),
                        label: Some(format!("TP1 | {}", label)), ts_override: None, extra: None });
                }
                if tp1_hit && !tp2_hit && mark_price <= tp2 {
                    let (tp1_pct, tp2_pct, tp3_pct) = tier.split();
                    if tp3_pct > 0.0 && tp3_target.is_some() {
                        let remaining = 1.0 - tp1_pct;
                        let tp2_exit = if remaining > 0.0 { tp2_pct / remaining } else { 1.0 };
                        let trail = self.update_trailing_sl(entry, None, false);
                        self.set_pos(Pos::Short { entry, sl: entry, tp1, tp2, tp1_hit: true, tp2_hit: true,
                            tp3_target, trailing_sl: Some(trail), tier, label: label.clone(),
                            mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                        return Some(Decision { side: Side::ShortExitTp, entry: tp2,
                            stop_loss: None, take_profit: None, exit_size_pct: Some(tp2_exit),
                            label: Some(format!("TP2 | {}", label)), ts_override: None, extra: None });
                    } else {
                        let exit_extra = DecisionExtra::CctrExit(CctrExitFeatures {
                            mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                        self.set_pos(Pos::Flat);
                        return Some(Decision { side: Side::ShortExitTp, entry: tp2,
                            stop_loss: None, take_profit: None, exit_size_pct: Some(1.0),
                            label: Some(format!("TP2 | {}", label)), ts_override: None, extra: Some(exit_extra) });
                    }
                }
                if tp2_hit {
                    if let Some(t3) = tp3_target {
                        if mark_price <= t3 {
                            let exit_extra = DecisionExtra::CctrExit(CctrExitFeatures {
                                mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                            self.set_pos(Pos::Flat);
                            return Some(Decision { side: Side::ShortExitTp, entry: t3,
                                stop_loss: None, take_profit: None, exit_size_pct: Some(1.0),
                                label: Some(format!("TP3 | {}", label)), ts_override: None, extra: Some(exit_extra) });
                        }
                    }
                }
            }
            _ => {}
        }
        None
    }

    // ═════════════════════════════════════════════════════════════════════
    // Zone→Reaction→Fib state-machine helpers
    // ═════════════════════════════════════════════════════════════════════

    fn current_snapshot(&self, candle: &CandleView, ctx: &Context) -> OrderflowSnapshot {
        OrderflowSnapshot {
            ts_ms: candle.ts_ms,
            price: candle.close,
            cvd:   candle.cvd.unwrap_or_else(|| ctx.series(self.cvd).get(0).unwrap_or(0.0)),
            obv:   candle.obv.unwrap_or_else(|| ctx.series(self.obv).get(0).unwrap_or(0.0)),
            // NaN, not 0, when there is no reading: `bi_anchor_div` skips it.
            oi:    candle.open_interest.unwrap_or(f64::NAN),
        }
    }

    /// Track the most recent confirmed zigzag pivot at the reaction depth.
    /// Used by `tick_armed_zones` to detect a *new* reaction pivot after a zone is armed.
    fn update_zigzag_tracking(&mut self, ctx: &Context) {
        let tok = match self.reaction_zigzag_depth {
            d if d <= 30  => self.zz_d30,
            d if d <= 50  => self.zz_d50,
            d if d <= 100 => self.zz_d100,
            _             => self.zz_d200,
        };
        for p in ctx.get_pivots(tok) {
            let is_confirmed = matches!(p.pivot_kind.as_str(),
                "high" | "low" | "main_high" | "main_low");
            if !is_confirmed { continue; }
            let snap = OrderflowSnapshot {
                ts_ms: p.ts_ms,
                price: p.price,
                cvd: ctx.series(self.cvd).get(0).unwrap_or(0.0),
                obv: ctx.series(self.obv).get(0).unwrap_or(0.0),
                oi:  ctx.series(self.oi_series).get(0).unwrap_or(f64::NAN),
            };
            if p.is_high { self.last_zigzag_high = Some(snap); }
            else         { self.last_zigzag_low  = Some(snap); }
        }
    }

    /// Zone-intrinsic: did a recent L2 book snapshot show a level of size
    /// ≥ K × median resting-book-volume at `price`?
    fn has_wall_at(&self, price: f64) -> bool {
        if self.book_buf.len() < 5 { return false; }
        let mut sizes: Vec<f64> = self.book_buf.iter().map(|s| (s.bid_vol + s.ask_vol) * 0.5).collect();
        sizes.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let median = sizes[sizes.len() / 2];
        if median <= 0.0 { return false; }
        self.book_buf.iter().rev().take(20).any(|s| {
            let near_bid = (s.best_bid - price).abs() <= self.book_buf_tick;
            let near_ask = (s.best_ask - price).abs() <= self.book_buf_tick;
            (near_bid && s.bid_vol >= self.wall_size_median_mult * median)
                || (near_ask && s.ask_vol >= self.wall_size_median_mult * median)
        })
    }

    /// Zone-intrinsic: did the touch bar print a delta magnitude large enough
    /// to suggest trapped positions that will fuel a liquidation on reversal?
    fn is_big_delta_candle(&self, candle: &CandleView) -> bool {
        let d_abs = match candle.delta { Some(d) => d.abs(), None => return false };
        let (avg_vol, _) = self.vol_tracker.avg_and_current();
        if avg_vol <= 0.0 { return false; }
        // Use the bar's own volume as the baseline (delta is bounded by it),
        // scaled against the rolling-avg volume to detect outliers.
        d_abs >= self.big_delta_median_mult * avg_vol * 0.5
    }

    /// Bi-anchor divergence between two orderflow snapshots.
    /// `side == Long` ⇒ looking for bullish div (price LL, indicator HL).
    /// `side == Short` ⇒ looking for bearish div (price HH, indicator LH).
    fn bi_anchor_div(&self, a: &OrderflowSnapshot, b: &OrderflowSnapshot, side: ZoneSide) -> bool {
        let price_move_pct = if a.price > 0.0 { (b.price - a.price) / a.price } else { 0.0 };
        if price_move_pct.abs() < self.divergence_min_pct { return false; }
        let price_down = price_move_pct < 0.0;
        let want_indicator_up = match side {
            ZoneSide::Long  =>  price_down,
            ZoneSide::Short => !price_down,
        };
        let check = |va: f64, vb: f64| -> bool {
            if !(va.is_finite() && vb.is_finite()) { return false; }
            let diff = vb - va;
            if want_indicator_up { diff > 0.0 } else { diff < 0.0 }
        };
        (self.div_use_cvd && check(a.cvd, b.cvd))
            || (self.div_use_obv && check(a.obv, b.obv))
            || (self.div_use_oi  && check(a.oi,  b.oi))
    }

    /// Arm any new zones whose price the current bar's wick crossed.
    /// Only called when in Pos::Flat.
    fn arm_new_zones(&mut self, candle: &CandleView, ctx: &Context) {
        if !matches!(self.pos, Pos::Flat) { return; }
        let snap_now = self.current_snapshot(candle, ctx);
        let level_tol = self.level_tol;
        let cap = self.armed_zones_cap;
        let levels: Vec<(f64, String, String)> = self.cached_all_levels.clone();
        let zigzag_high = self.last_zigzag_high.clone();
        let zigzag_low  = self.last_zigzag_low.clone();

        for (lv, desc, tier_str) in levels.iter() {
            let lv = *lv;
            if lv <= 0.0 || !lv.is_finite() { continue; }
            if !(candle.low <= lv && candle.high >= lv) { continue; }
            let side = if candle.close < lv { ZoneSide::Short } else { ZoneSide::Long };
            let dup = self.armed_zones.iter().any(|z|
                z.side == side && (z.zone_price - lv).abs() <= level_tol
            );
            if dup { continue; }

            let prior_snap = match side {
                ZoneSide::Long  => zigzag_high.clone().unwrap_or_else(|| OrderflowSnapshot {
                    ts_ms: candle.ts_ms, price: lv,
                    cvd: snap_now.cvd, obv: snap_now.obv, oi: snap_now.oi,
                }),
                ZoneSide::Short => zigzag_low.clone().unwrap_or_else(|| OrderflowSnapshot {
                    ts_ms: candle.ts_ms, price: lv,
                    cvd: snap_now.cvd, obv: snap_now.obv, oi: snap_now.oi,
                }),
            };

            let zp_sfp = match side {
                ZoneSide::Long  => self.bullish_sfp(candle).is_some(),
                ZoneSide::Short => self.bearish_sfp(candle).is_some(),
            };
            let zp_absorption = match side {
                ZoneSide::Long => if !self.book_buf.is_empty() {
                    self.check_bull_absorption_book(candle.ts_ms * 1_000_000)
                } else {
                    CctrZoneFib::bull_absorption(candle)
                },
                ZoneSide::Short => if !self.book_buf.is_empty() {
                    self.check_bear_absorption_book(candle.ts_ms * 1_000_000)
                } else {
                    CctrZoneFib::bear_absorption(candle)
                },
            };
            let zp_wall        = self.has_wall_at(lv);
            let zp_big_delta   = self.is_big_delta_candle(candle);

            let zone_id = self.next_zone_id;
            self.next_zone_id += 1;
            self.armed_zones.push(ArmedZone {
                zone_id,
                side, zone_price: lv,
                level_desc: desc.clone(),
                tier: TfTier::from_timeframe(tier_str),
                prior_pivot_snap: prior_snap,
                zone_touch_snap:  snap_now.clone(),
                fib_entry_snap:   None,
                zp_sfp, zp_absorption, zp_wall, zp_big_delta_candle: zp_big_delta,
                state: ZoneState::Armed,
                bars_since_armed: 0,
                re_tests: 0,
            });
            if self.armed_zones.len() > cap { self.armed_zones.remove(0); }
        }
    }

    /// Advance the state machine of every armed zone by one bar.
    /// Drops expired or opposite-broken zones; transitions
    /// `Armed → AwaitingPullback → AwaitingSignal` as conditions are met.
    /// Emits zone events into `self.zone_events` on each meaningful transition
    /// (advanced / fib / terminated) — only for zones that progressed past Armed.
    fn tick_armed_zones(&mut self, candle: &CandleView, ctx: &Context, acr5: f64) {
        let snap_now = self.current_snapshot(candle, ctx);
        let opposite_break  = self.zone_opposite_break_atr_mult * acr5;
        let zone_arm_timeout = self.zone_arm_timeout_bars;
        let pullback_timeout = self.pullback_timeout_bars;
        let re_test_limit    = self.re_test_limit;
        let fib_anchor_mode  = self.fib_anchor_mode;
        let zigzag_high      = self.last_zigzag_high.clone();
        let zigzag_low       = self.last_zigzag_low.clone();
        let bar_ts = candle.ts_ms;
        // Buffer events here; can't borrow &mut self.zone_events inside retain_mut.
        let mut emit: Vec<serde_json::Value> = Vec::new();

        self.armed_zones.retain_mut(|z| {
            z.bars_since_armed += 1;
            let progressed_past_armed = !matches!(z.state, ZoneState::Armed);
            // Capture fib values for terminated events that survive the drop branch.
            let (current_fib_lo, current_fib_hi) = match &z.state {
                ZoneState::AwaitingSignal { fib_lo, fib_hi, .. } => (*fib_lo, *fib_hi),
                _ => (0.0, 0.0),
            };

            if z.bars_since_armed > zone_arm_timeout {
                if progressed_past_armed {
                    emit.push(zone_event_terminated(z, bar_ts, "timeout",
                                                    current_fib_lo, current_fib_hi));
                }
                return false;
            }
            let opp_break = match z.side {
                ZoneSide::Long  => candle.close < z.zone_price - opposite_break,
                ZoneSide::Short => candle.close > z.zone_price + opposite_break,
            };
            if opposite_break > 0.0 && opp_break {
                if progressed_past_armed {
                    emit.push(zone_event_terminated(z, bar_ts, "opposite_break",
                                                    current_fib_lo, current_fib_hi));
                }
                return false;
            }

            match &mut z.state {
                ZoneState::Armed => {
                    let new_pivot = match z.side {
                        ZoneSide::Long  => zigzag_high.as_ref().filter(|s| s.ts_ms > z.zone_touch_snap.ts_ms).cloned(),
                        ZoneSide::Short => zigzag_low .as_ref().filter(|s| s.ts_ms > z.zone_touch_snap.ts_ms).cloned(),
                    };
                    if let Some(ref piv_snap) = new_pivot {
                        let reaction_extreme = piv_snap.price;
                        let valid = match z.side {
                            ZoneSide::Long  => reaction_extreme > z.zone_price,
                            ZoneSide::Short => reaction_extreme < z.zone_price,
                        };
                        if valid {
                            z.state = ZoneState::AwaitingPullback {
                                reaction_extreme, bars_since_reaction: 0, deepest_fib: None,
                            };
                            // Emit "advanced": zone has graduated from Armed → AwaitingPullback.
                            emit.push(zone_event_advanced(z, bar_ts, reaction_extreme));
                        }
                    }
                }
                ZoneState::AwaitingPullback { reaction_extreme, bars_since_reaction, deepest_fib } => {
                    *bars_since_reaction += 1;
                    if *bars_since_reaction > pullback_timeout {
                        emit.push(zone_event_terminated(z, bar_ts, "timeout", 0.0, 0.0));
                        return false;
                    }

                    // If reaction extreme is still extending, reset the pullback clock.
                    let extended = match z.side {
                        ZoneSide::Long  => candle.high > *reaction_extreme,
                        ZoneSide::Short => candle.low  < *reaction_extreme,
                    };
                    if extended {
                        *reaction_extreme = match z.side {
                            ZoneSide::Long  => candle.high,
                            ZoneSide::Short => candle.low,
                        };
                        *bars_since_reaction = 0;
                        return true;
                    }

                    let anchor_0 = match fib_anchor_mode {
                        FibAnchorMode::ZoneToReaction        => z.zone_price,
                        FibAnchorMode::TouchBarToReaction    => z.zone_touch_snap.price,
                        FibAnchorMode::PriorSwingToReaction  => z.prior_pivot_snap.price,
                    };
                    let span = *reaction_extreme - anchor_0;
                    if span.abs() < 1e-9 { return true; }

                    // 100% retrace: price returned fully to zone origin → invalidate.
                    let full_retrace = match z.side {
                        ZoneSide::Long  => candle.low  <= anchor_0,
                        ZoneSide::Short => candle.high >= anchor_0,
                    };
                    if full_retrace {
                        emit.push(zone_event_terminated(z, bar_ts, "full_retrace", 0.0, 0.0));
                        return false;
                    }

                    // Find the deepest fib level this bar's price action touches.
                    // Iterate deepest→shallowest; skip levels shallower than already committed.
                    let mut bar_candidate: Option<FibRetrace> = None;
                    for &lvl in FibRetrace::ALL.iter().rev() {
                        if let Some(d) = *deepest_fib {
                            if lvl < d { continue; }
                        }
                        let (lo_pct, hi_pct) = lvl.code_range();
                        let p_lo = anchor_0 + lo_pct * span;
                        let p_hi = anchor_0 + hi_pct * span;
                        let (lo, hi) = if p_lo <= p_hi { (p_lo, p_hi) } else { (p_hi, p_lo) };
                        let in_zone = candle.low <= hi && candle.high >= lo;
                        if in_zone { bar_candidate = Some(lvl); break; }
                    }

                    // Cascade: if this bar reached a deeper level, promote.
                    if let Some(lvl) = bar_candidate {
                        if deepest_fib.map_or(true, |d| lvl > d) {
                            *deepest_fib = Some(lvl);
                        }
                    }

                    // Transition to AwaitingSignal at the committed (deepest) level.
                    if let Some(lvl) = *deepest_fib {
                        let (lo_pct, hi_pct) = lvl.code_range();
                        let p_lo = anchor_0 + lo_pct * span;
                        let p_hi = anchor_0 + hi_pct * span;
                        let (lo, hi) = if p_lo <= p_hi { (p_lo, p_hi) } else { (p_hi, p_lo) };
                        if candle.low <= hi && candle.high >= lo {
                            z.fib_entry_snap = Some(snap_now.clone());
                            z.state = ZoneState::AwaitingSignal { fib_lo: lo, fib_hi: hi, fib_level: lvl };
                            emit.push(zone_event_fib(z, bar_ts, lo, hi, lvl.label()));
                        }
                    }
                }
                ZoneState::AwaitingSignal { fib_lo, fib_hi, fib_level } => {
                    let cur_lo = *fib_lo;
                    let cur_hi = *fib_hi;
                    let preserved_level = *fib_level;
                    let left = candle.high < cur_lo || candle.low > cur_hi;
                    if left {
                        z.re_tests += 1;
                        if z.re_tests > re_test_limit {
                            // Build the terminated event inline — can't call the helper
                            // here because &mut z.state is still borrowed via this match
                            // arm, and passing `z` to the helper would conflict.
                            let zp = {
                                let mut parts: Vec<&str> = Vec::new();
                                if z.zp_sfp { parts.push("sfp"); }
                                if z.zp_absorption { parts.push("abs"); }
                                if z.zp_wall { parts.push("wall"); }
                                if z.zp_big_delta_candle { parts.push("bigdelta"); }
                                parts.join("+")
                            };
                            let side_s = match z.side {
                                ZoneSide::Long => "long",
                                ZoneSide::Short => "short",
                            };
                            emit.push(serde_json::json!({
                                "event":            "terminated",
                                "zone_id":          z.zone_id,
                                "ts_ms":            bar_ts,
                                "side":             side_s,
                                "zone_price":       z.zone_price,
                                "level_desc":       z.level_desc,
                                "ts_armed":         z.zone_touch_snap.ts_ms,
                                "reaction_extreme": 0.0,
                                "fib_lo":           cur_lo,
                                "fib_hi":           cur_hi,
                                "zp_flags":         zp,
                                "outcome":          "retest_limit",
                            }));
                            return false;
                        }
                        let reaction_extreme = z.fib_entry_snap.as_ref()
                            .map(|s| s.price).unwrap_or(z.zone_price);
                        z.state = ZoneState::AwaitingPullback {
                            reaction_extreme, bars_since_reaction: 0,
                            deepest_fib: Some(preserved_level),
                        };
                    }
                }
            }
            true
        });
        // Flush buffered events to the strategy-level queue (drained by the wrapper).
        if !emit.is_empty() { self.zone_events.extend(emit); }
    }

    /// If any armed zone is in AwaitingSignal and the current bar is a valid
    /// CCTR reversal candle in the matching direction with confluence satisfied,
    /// consume the zone and transition Pos → WaitLong/WaitShort.
    fn try_zone_signal_entry(
        &mut self, candle: &CandleView, ts: i64,
        acr5: f64, acr10: f64, bull: bool, bear: bool,
        trace: &mut crate::types::TraceLog,
    ) {
        if !matches!(self.pos, Pos::Flat) { return; }

        // Find a candidate zone whose side matches the current CCTR signal.
        let zone_idx = (0..self.armed_zones.len()).find(|&i| {
            let z = &self.armed_zones[i];
            if !matches!(z.state, ZoneState::AwaitingSignal { .. }) { return false; }
            match z.side {
                ZoneSide::Long  => bull && self.bull_wick_ok(candle),
                ZoneSide::Short => bear && self.bear_wick_ok(candle),
            }
        });
        let Some(zone_idx) = zone_idx else { return; };
        let zone = self.armed_zones[zone_idx].clone();

        // ── Zone-intrinsic property gate (≥1 of: sfp, absorption, wall, big_delta) ──
        let zone_ok = zone.zp_sfp || zone.zp_absorption || zone.zp_wall || zone.zp_big_delta_candle;
        if !zone_ok { trace.note("SKIP — zone has no intrinsic property"); return; }

        // ── Bi-anchor divergence gate (≥1 of: prior↔zone, zone↔fib_entry) ──
        let Some(ref fib_entry_snap) = zone.fib_entry_snap else { return; };
        let div_prior_zone = self.bi_anchor_div(&zone.prior_pivot_snap, &zone.zone_touch_snap, zone.side);
        let div_zone_fib   = self.bi_anchor_div(&zone.zone_touch_snap,  fib_entry_snap,        zone.side);
        let div_ok = div_prior_zone || div_zone_fib;
        if !div_ok { trace.note("SKIP — no bi-anchor divergence"); return; }

        // ── Level-between-pivots hard gate (H017) ──
        // The trader's template requires a structural S/R level sitting between
        // the prior divergent pivot and the fib-entry pivot. Reuse the cached
        // level list; exclude the pivots themselves via level tolerance.
        if self.require_level_between {
            let pa = zone.prior_pivot_snap.price;
            let pb = fib_entry_snap.price;
            let (lo, hi) = (pa.min(pb), pa.max(pb));
            let tol = self.level_tol;
            let has_level = self.cached_all_levels.iter().any(|(lv, _, _)| {
                lv.is_finite() && *lv > lo + tol && *lv < hi - tol
            });
            if !has_level { trace.note("SKIP — no level between pivots (zfib)"); return; }
        }

        // ── Standard CCTR-side gates (hour filter, ACR-crash, SL cooldown) ──
        let hour_utc = ((ts / 3_600_000) % 24) as u8;
        let acr_crash = self.acr_crash_ratio > 0.0
            && acr10 > 0.0 && (acr5 / acr10) < self.acr_crash_ratio;
        let hour_blocked = match zone.side {
            ZoneSide::Long  => self.skip_long_hours .contains(&hour_utc),
            ZoneSide::Short => self.skip_short_hours.contains(&hour_utc),
        };
        if hour_blocked { trace.note("SKIP — hour filter (zfib)"); return; }
        if acr_crash    { trace.note("SKIP — ACR-crash regime (zfib)"); return; }
        if self.in_sl_cooldown_zone(candle.close) {
            trace.note("SKIP — SL cooldown zone (zfib)"); return;
        }

        // Build label
        let div_tag = if div_prior_zone && div_zone_fib { "both" }
                      else if div_prior_zone           { "prior↔zone" }
                      else                              { "zone↔fib" };
        let props: String = [
            (zone.zp_sfp, "sfp"),
            (zone.zp_absorption, "abs"),
            (zone.zp_wall, "wall"),
            (zone.zp_big_delta_candle, "bigdelta"),
        ].iter().filter(|(f, _)| *f).map(|(_, n)| *n).collect::<Vec<_>>().join("+");
        let dir = if matches!(zone.side, ZoneSide::Long) { "Long" } else { "Short" };
        let fib_label = match &zone.state {
            ZoneState::AwaitingSignal { fib_level, .. } => fib_level.label(),
            _ => "?",
        };
        let lvlbtw = if self.require_level_between { " lvlbtw" } else { "" };
        let label = format!("{}: zfib({}|{:?}) fib({}) zp({}) div({}){}",
            dir, zone.level_desc, zone.tier, fib_label, props, div_tag, lvlbtw);

        // Consume the zone
        self.armed_zones.remove(zone_idx);
        // Emit terminated/consumed for the finplot overlay.
        let (em_fib_lo, em_fib_hi) = match zone.state {
            ZoneState::AwaitingSignal { fib_lo, fib_hi, .. } => (fib_lo, fib_hi),
            _ => (0.0, 0.0),
        };
        self.zone_events.push(zone_event_terminated(&zone, ts, "consumed", em_fib_lo, em_fib_hi));

        // Transition Pos exactly like the original CCTR entry path —
        // the post-entry exit machinery (try_*_entry on confirmation bar,
        // TP1/TP2/TP3, BE move, trailing SL) is then identical to CCTR.
        match zone.side {
            ZoneSide::Long => {
                self.set_pos(Pos::WaitLong  { sl: candle.low,  tf_tier: zone.tier, label: label.clone() });
                trace.note(&format!("Bullish zfib: {}", label));
            }
            ZoneSide::Short => {
                self.set_pos(Pos::WaitShort { sl: candle.high, tf_tier: zone.tier, label: label.clone() });
                trace.note(&format!("Bearish zfib: {}", label));
            }
        }
    }

    /// Drain the buffered zone-machine events for the wrapper to publish.
    pub fn take_zone_events(&mut self) -> Vec<serde_json::Value> {
        std::mem::take(&mut self.zone_events)
    }
}

// ── Free helpers for building zone events (no &self access — used inside
//    `retain_mut` closure where the borrow on self.armed_zones is active). ──

fn zp_flags_string(z: &ArmedZone) -> String {
    let mut parts: Vec<&str> = Vec::with_capacity(4);
    if z.zp_sfp              { parts.push("sfp"); }
    if z.zp_absorption       { parts.push("abs"); }
    if z.zp_wall             { parts.push("wall"); }
    if z.zp_big_delta_candle { parts.push("bigdelta"); }
    parts.join("+")
}

fn zone_side_str(s: ZoneSide) -> &'static str {
    match s { ZoneSide::Long => "long", ZoneSide::Short => "short" }
}

fn zone_event_advanced(z: &ArmedZone, ts_ms: i64, reaction_extreme: f64) -> serde_json::Value {
    serde_json::json!({
        "event":            "advanced",
        "zone_id":          z.zone_id,
        "ts_ms":            ts_ms,
        "side":             zone_side_str(z.side),
        "zone_price":       z.zone_price,
        "level_desc":       z.level_desc,
        "ts_armed":         z.zone_touch_snap.ts_ms,
        "reaction_extreme": reaction_extreme,
        "fib_lo":           0.0,
        "fib_hi":           0.0,
        "zp_flags":         zp_flags_string(z),
        "outcome":          "",
    })
}

fn zone_event_fib(z: &ArmedZone, ts_ms: i64, fib_lo: f64, fib_hi: f64, fib_label: &str) -> serde_json::Value {
    // reaction_extreme already published in the matching "advanced" event for this zone_id;
    // the chart joins by zone_id and doesn't need it here.
    serde_json::json!({
        "event":            "fib",
        "zone_id":          z.zone_id,
        "ts_ms":            ts_ms,
        "side":             zone_side_str(z.side),
        "zone_price":       z.zone_price,
        "level_desc":       z.level_desc,
        "ts_armed":         z.zone_touch_snap.ts_ms,
        "reaction_extreme": 0.0,
        "fib_lo":           fib_lo,
        "fib_hi":           fib_hi,
        "fib_level":        fib_label,
        "zp_flags":         zp_flags_string(z),
        "outcome":          "",
    })
}

fn zone_event_terminated(z: &ArmedZone, ts_ms: i64, outcome: &str, fib_lo: f64, fib_hi: f64) -> serde_json::Value {
    serde_json::json!({
        "event":            "terminated",
        "zone_id":          z.zone_id,
        "ts_ms":            ts_ms,
        "side":             zone_side_str(z.side),
        "zone_price":       z.zone_price,
        "level_desc":       z.level_desc,
        "ts_armed":         z.zone_touch_snap.ts_ms,
        "reaction_extreme": 0.0,
        "fib_lo":           fib_lo,
        "fib_hi":           fib_hi,
        "zp_flags":         zp_flags_string(z),
        "outcome":          outcome,
    })
}

// ═══════════════════════════════════════════════════════════════════════
// Public constants
// ═══════════════════════════════════════════════════════════════════════

pub const CCTR_HTF_FIB_TIMEFRAMES: &[&str] = &["1h", "4h", "1d", "1W", "1M"];
pub const CCTR_HTF_FIB_DEPTH: usize = 5;
pub const CCTR_HTF_FIB_MIN_RANGE_PCT: f64 = 0.3;

pub const CCTR_HTF_LEVEL_CONFIGS: &[(&str, &str, &str)] = &[
    ("high","D","1d"),("low","D","1d"),("eq","D","1d"),("open","D","1d"),
    ("high","W","1W"),("low","W","1W"),("eq","W","1W"),
    ("high","M","1M"),("low","M","1M"),("eq","M","1M"),
];

pub const CCTR_UNTOUCHED_OPEN_INTERVALS: &[&str] = &["2h", "4h", "8h", "D", "W", "M", "3M"];
pub const CCTR_POC_TIMEFRAMES: &[&str] = &["1d", "1W", "1M"];

/// Session kinds whose TPO single prints CCTR treats as confluence.
/// Matches the labels produced by the historical_aggregator session module.
pub const CCTR_SINGLE_PRINT_SESSIONS: &[&str] = &["DAILY", "4H", "RTH", "GLOBEX"];

// ═══════════════════════════════════════════════════════════════════════
// Strategy macro
// ═══════════════════════════════════════════════════════════════════════

strategy! {
    /// CC Trend Reversal — fee-aware scalp at key levels on TR candle reversal.
    /// v2: vol_spike gate (1A), SL cooldown (1B), micro confluence gate (1C).
    name = "cctr_zone_fib",
    display = "CCTR Zone→Reaction→Fib variant",
    struct CctrZoneFib,
    output crate::types::Decision,

    params CctrZoneFibParams {
        /// Average Candle Range lookback period (bars).
        #[serde(default = "def_acr_period")]   pub acr_period: usize,
        /// TP1 distance multiplier (× ACR).
        #[serde(default = "def_tp1_mult")]     pub tp1_mult: f64,
        /// TP2 distance multiplier (× ACR).
        #[serde(default = "def_tp2_mult")]     pub tp2_mult: f64,
        /// ATR floor for stop-loss distance, in multiples of ACR(5m). When set
        /// > 0, the SL is widened so that the entry-to-SL distance is at
        /// least `sl_atr_mult × acr5`. The risk_pct-based position sizer
        /// then shrinks position size proportionally, so the dollar risk
        /// per trade stays constant while wick-outs that go past the
        /// designed SL are absorbed. Default 0 keeps legacy bar-low SL.
        #[serde(default = "def_sl_atr_mult")]  pub sl_atr_mult: f64,
        /// Price tolerance for detecting key levels (ticks/price units).
        #[serde(default = "def_level_tol")]    pub level_tolerance: f64,
        /// Tolerance for snapping TP to a nearby key level.
        #[serde(default = "def_tp_snap_tol")]  pub tp_snap_tolerance: f64,
        /// Minimum candle wick-to-range ratio for a valid reversal signal (0–1).
        #[serde(default = "def_min_wick")]
        #[schemars(schema_with = "schema_ratio")]
        pub min_wick_ratio: f64,
        /// Minimum open-interest change % to confirm entry.
        #[serde(default = "def_oi_chg")]
        #[schemars(schema_with = "schema_nonneg_number")]
        pub oi_change_pct: f64,
        /// Price flatness threshold % — price must stay within this range.
        #[serde(default = "def_price_flat")]
        #[schemars(schema_with = "schema_nonneg_number")]
        pub price_flat_pct: f64,
        /// Volume spike multiplier — volume must exceed avg × this value.
        #[serde(default = "def_vol_spike")]
        #[schemars(schema_with = "schema_positive_number")]
        pub vol_spike_mult: f64,
        /// Bars to continue tracking after initial detection signal.
        #[serde(default = "def_stalk")]        pub stalk_bars: usize,
        /// Add confluence bonus for entries near a session open.
        #[serde(default = "def_true")]         pub session_bonus: bool,
        /// Taker (market) fee rate (e.g. 0.00055 = 0.055%).
        #[serde(default = "def_taker_fee")]
        #[schemars(schema_with = "schema_nonneg_number")]
        pub taker_fee_pct: f64,
        /// Maker (limit) fee rate (e.g. 0.00020 = 0.020%).
        #[serde(default = "def_maker_fee")]
        #[schemars(schema_with = "schema_nonneg_number")]
        pub maker_fee_pct: f64,
        /// Use limit orders for exits (maker fees) instead of market orders.
        #[serde(default = "def_true")]         pub use_limit_exits: bool,
        /// Fraction of position to close at TP1 (0–1).
        #[serde(default = "def_tp1_close")]
        #[schemars(schema_with = "schema_ratio")]
        pub tp1_close_pct: f64,
        /// Minimum R-multiple required for a trade to pass fee coverage gate.
        #[serde(default = "def_profit_mult")]
        #[schemars(schema_with = "schema_positive_number")]
        pub min_profit_mult: f64,
        /// ACR gate multiplier — entry requires move ≥ ACR × this value.
        #[serde(default = "def_gate_mult")]
        #[schemars(schema_with = "schema_positive_number")]
        pub gate_acr_mult: f64,
        /// SL cooldown zone as price % — suppresses re-entry near a recent stop.
        #[serde(default = "def_sl_cooldown_zone")]
        #[schemars(schema_with = "schema_nonneg_number")]
        pub sl_cooldown_zone_pct: f64,
        /// Bars to suppress new entries after a stop-loss is hit.
        #[serde(default = "def_sl_cooldown_bars")]
        pub sl_cooldown_candles: usize,
        /// SL-check price source: "midpoint" | "ticker" | "funding_snap".
        /// "midpoint" approximates mark as (high+low)/2 + mark_basis (backtest-safe default).
        /// "ticker" uses live mark price subscription; falls back to bar extremes in backtest.
        /// "funding_snap" uses FundingRateEvent.mark_price when non-zero, else midpoint.
        #[serde(default = "def_mark_price_source")]
        pub mark_price_source: String,
        /// Additive basis applied to midpoint mark estimate (price units). Default 0.0.
        #[serde(default)]
        pub mark_basis: f64,
        /// 1 tick in absolute price units for book-based absorption "price didn't move" check.
        /// Default 0.5 suits BTCUSD inverse.  Set to 1.0 for linear perps, etc.
        #[serde(default = "def_book_price_tick")]
        pub book_price_tick: f64,
        /// UTC hours where LONG entries should be blocked (per-direction filter).
        /// Empty = no filter. Data-driven defaults are in the backtest configs.
        /// See [H007](experiments/hypotheses.md).
        #[serde(default)]
        pub skip_long_hours:  Vec<u8>,
        /// UTC hours where SHORT entries should be blocked (per-direction filter).
        #[serde(default)]
        pub skip_short_hours: Vec<u8>,
        /// ATR-crash gate threshold: if `acr_5m / acr_10m` falls below this,
        /// suppress entries. 0 = disabled. Set to 0.5 to enable vol-crash skip.
        #[serde(default)]
        pub acr_crash_ratio: f64,

        // ── Zone→Reaction→Fib state-machine params ──
        /// Minimum zigzag pivot depth that counts as a valid "reaction"
        /// away from the zone in the favored direction. Reuses the existing
        /// zz_d30 / zz_d50 / zz_d100 detectors; this picks which depth is
        /// the gate. Default 30 = zz_d30.
        #[serde(default = "def_reaction_zz_depth")]
        pub reaction_zigzag_depth: u32,
        /// Bars to wait for a reaction before dropping an armed zone.
        #[serde(default = "def_zone_arm_timeout_bars")]
        pub zone_arm_timeout_bars: u32,
        /// Bars to wait for the fib pullback after a reaction before dropping.
        #[serde(default = "def_pullback_timeout_bars")]
        pub pullback_timeout_bars: u32,
        /// Fib anchor mode: "zone_to_reaction" (default), "touch_bar_to_reaction",
        /// or "prior_swing_to_reaction".
        #[serde(default = "def_fib_anchor_mode")]
        pub fib_anchor_mode: String,
        /// Drop the zone if price closes past it in the opposite direction
        /// by ≥ this × acr_5m. 0 = disabled.
        #[serde(default = "def_zone_opposite_break_atr")]
        pub zone_opposite_break_atr_mult: f64,
        /// Max number of times the price can leave + re-enter the fib window
        /// before the zone is dropped.
        #[serde(default = "def_re_test_limit")]
        pub re_test_limit: u32,
        /// Resting-wall threshold: a book level qualifies as a "wall"
        /// if size ≥ this × median book level size in book_buf.
        #[serde(default = "def_wall_size_mult")]
        pub wall_size_median_mult: f64,
        /// Big-delta-candle threshold: touch bar qualifies if |delta|
        /// ≥ this × rolling-median delta.
        #[serde(default = "def_big_delta_mult")]
        pub big_delta_median_mult: f64,
        /// Min relative move between two anchor snapshots for a leg to
        /// count in bi-anchor divergence (avoid flat-line false positives).
        #[serde(default = "def_divergence_min_pct")]
        pub divergence_min_pct: f64,
        /// Which orderflow channels count for bi-anchor divergence.
        /// Default ["cvd","oi"]; "obv" is also accepted.
        #[serde(default = "def_divergence_channels")]
        pub divergence_channels: Vec<String>,
        /// Cap on the number of armed zones held at once (drops oldest on overflow).
        #[serde(default = "def_armed_zones_cap")]
        pub armed_zones_cap: usize,

        // ── Level-confluence gate + structural TP ladder ──
        /// H017: hard gate — require a cached S/R level strictly between the
        /// prior divergent pivot and the fib-entry pivot. Default false keeps
        /// the baseline (no level-between requirement).
        #[serde(default)]
        pub require_level_between: bool,
        /// H018: number of structural levels to use as runner TP rungs beyond
        /// TP1. 0 = legacy TP1/TP2/TP3 behaviour (ladder disabled, default).
        #[serde(default)]
        pub tp_ladder_levels: usize,
        /// H018: fractions of the original position closed at TP1, rung-2,
        /// rung-3, … (index 0 = TP1). Remainder after the last rung trails.
        /// Only used when `tp_ladder_levels > 0`.
        #[serde(default = "def_tp_ladder_fracs")]
        pub tp_ladder_fracs: Vec<f64>,
    },

    init(|p, setup| {
        CctrZoneFib {
            vwap:        setup.require_series("vwap", serde_json::json!({})),
            cvd:         setup.require_series("cvd",  serde_json::json!({})),
            obv:         setup.require_series("obv",  serde_json::json!({})),
            oi_series:   setup.require_series("open_interest", serde_json::json!({})),
            zz_d30:  setup.require_pivots("zigzag", serde_json::json!({"dev":0.5,"depth":30})),
            zz_d50:  setup.require_pivots("zigzag", serde_json::json!({"dev":0.5,"depth":50})),
            zz_d100: setup.require_pivots("zigzag", serde_json::json!({"dev":0.5,"depth":100})),
            zz_d200: setup.require_pivots("zigzag", serde_json::json!({"dev":0.5,"depth":200})),
            zz_tent_fine: setup.require_pivots("zigzag_tentative", serde_json::json!({"dev":1.0,"depth":10})),
            zz_tent_med:  setup.require_pivots("zigzag_tentative", serde_json::json!({"dev":5.0,"depth":15})),
            // P3: single shared AVWAP replaces 12 series tokens
            avwap_shared: indicators_core::anchored_vwap::SharedAnchoredVwap::new(1.0, 10, 6),
            current_avwap_levels: Vec::new(),
            // P4: locally-managed fib instances replace 6 series tokens
            local_fibs: {
                use indicators_core::fib_levels::FibLevels;
                vec![
                    Box::new(FibLevels::from_params(&serde_json::json!({"level":0.618,"depth":50, "min_range_pct":0.3}))) as Box<dyn indicators_core::prelude::Indicator + Send + Sync>,
                    Box::new(FibLevels::from_params(&serde_json::json!({"level":0.786,"depth":50, "min_range_pct":0.3}))),
                    Box::new(FibLevels::from_params(&serde_json::json!({"level":0.618,"depth":100,"min_range_pct":0.3}))),
                    Box::new(FibLevels::from_params(&serde_json::json!({"level":0.786,"depth":100,"min_range_pct":0.3}))),
                    Box::new(FibLevels::from_params(&serde_json::json!({"level":0.618,"depth":200,"min_range_pct":0.3}))),
                    Box::new(FibLevels::from_params(&serde_json::json!({"level":0.786,"depth":200,"min_range_pct":0.3}))),
                ]
            },
            local_fib_values: vec![f64::NAN; 6],
            // P1: level cache (populated on first bar)
            cached_all_levels: Vec::new(),
            cached_levels_hash: 0,
            swing_highs: VecDeque::with_capacity(100),
            swing_lows:  VecDeque::with_capacity(100),
            acr_5m:  TimeACR::new(5, p.acr_period),
            acr_10m: TimeACR::new(10, p.acr_period),
            oi_tracker:  TimeOI::new(5, 15),
            vol_tracker: TimeVolume::new(1, 30),
            fees: FeeConfig {
                taker_fee_pct: p.taker_fee_pct, maker_fee_pct: p.maker_fee_pct,
                use_limit_exits: p.use_limit_exits, tp1_close_pct: p.tp1_close_pct,
                min_profit_mult: p.min_profit_mult, gate_acr_mult: p.gate_acr_mult,
            },
            level_tol: p.level_tolerance, tp_snap_tol: p.tp_snap_tolerance,
            tp1_mult: p.tp1_mult, tp2_mult: p.tp2_mult, sl_atr_mult: p.sl_atr_mult,
            min_wick_ratio: p.min_wick_ratio,
            oi_change_pct_threshold: p.oi_change_pct,
            price_flat_pct_threshold: p.price_flat_pct,
            vol_spike_mult: p.vol_spike_mult, stalk_bars: p.stalk_bars,
            session_bonus: p.session_bonus, max_swing_levels: 80,
            pos: Pos::Flat, state_dirty: false, prev_bullish: None,
            recent_sl: VecDeque::with_capacity(20),
            sl_cooldown_zone_pct: p.sl_cooldown_zone_pct,
            sl_cooldown_candles: p.sl_cooldown_candles,
            div_cvd_fine: DivergenceDetector::new(DivergenceSource::Cvd),
            div_obv_fine: DivergenceDetector::new(DivergenceSource::Obv),
            div_oi_fine:  DivergenceDetector::new(DivergenceSource::OpenInterest),
            div_cvd_med:  DivergenceDetector::new(DivergenceSource::Cvd),
            div_obv_med:  DivergenceDetector::new(DivergenceSource::Obv),
            div_oi_med:   DivergenceDetector::new(DivergenceSource::OpenInterest),
            tent_cvd_fine: TentativeDivergenceDetector::new(DivergenceSource::Cvd),
            tent_obv_fine: TentativeDivergenceDetector::new(DivergenceSource::Obv),
            tent_oi_fine:  TentativeDivergenceDetector::new(DivergenceSource::OpenInterest),
            tent_cvd_med:  TentativeDivergenceDetector::new(DivergenceSource::Cvd),
            tent_obv_med:  TentativeDivergenceDetector::new(DivergenceSource::Obv),
            tent_oi_med:   TentativeDivergenceDetector::new(DivergenceSource::OpenInterest),
            pending_entry: None,
            consecutive_same_color: 0,
            last_mark_price:      0.0,
            mark_price_source:    p.mark_price_source.clone(),
            mark_basis:           p.mark_basis,
            mark_triggered_exits: 0,
            book_buf:      VecDeque::new(),
            book_buf_tick: p.book_price_tick,
            skip_long_hours:  p.skip_long_hours.clone(),
            skip_short_hours: p.skip_short_hours.clone(),
            acr_crash_ratio:  p.acr_crash_ratio,

            // ── zone_fib state and params ──
            armed_zones: Vec::with_capacity(p.armed_zones_cap),
            last_zigzag_high: None,
            last_zigzag_low:  None,
            reaction_zigzag_depth:        p.reaction_zigzag_depth,
            zone_arm_timeout_bars:        p.zone_arm_timeout_bars,
            pullback_timeout_bars:        p.pullback_timeout_bars,
            fib_anchor_mode:              FibAnchorMode::from_str(&p.fib_anchor_mode),
            zone_opposite_break_atr_mult: p.zone_opposite_break_atr_mult,
            re_test_limit:                p.re_test_limit,
            wall_size_median_mult:        p.wall_size_median_mult,
            big_delta_median_mult:        p.big_delta_median_mult,
            divergence_min_pct:           p.divergence_min_pct,
            div_use_cvd: p.divergence_channels.iter().any(|c| c.eq_ignore_ascii_case("cvd")),
            div_use_obv: p.divergence_channels.iter().any(|c| c.eq_ignore_ascii_case("obv")),
            div_use_oi:  p.divergence_channels.iter().any(|c| c.eq_ignore_ascii_case("oi")),
            armed_zones_cap: p.armed_zones_cap,
            require_level_between: p.require_level_between,
            tp_ladder_levels:      p.tp_ladder_levels,
            tp_ladder_fracs:       p.tp_ladder_fracs.clone(),
            tp_ladder:             Vec::new(),
            ladder_active:         false,
            next_zone_id: 0,
            zone_events: Vec::new(),
        }
    }),

    warmup(|_s| 220),

    update(|state, candle, ctx, trace| {
        let ts = candle.ts_ms;
        let bull = candle.close > candle.open;
        let bear = candle.close < candle.open;

        let acr5  = state.acr_5m.update(ts, candle.high, candle.low);
        let acr10 = state.acr_10m.update(ts, candle.high, candle.low);
        if let Some(oi) = candle.open_interest { state.oi_tracker.update(ts, oi); }
        state.vol_tracker.update(ts, candle.volume);
        state.collect_pivots(ctx);

        // P3: advance shared AVWAP and update current slot prices
        state.avwap_shared.update(candle);
        state.current_avwap_levels.clear();
        for slot in 0..6usize {
            if let Some(price) = state.avwap_shared.price(slot) {
                let from_high = state.avwap_shared.is_high(slot).unwrap_or(false);
                state.current_avwap_levels.push((price, from_high));
            }
        }

        // P4: advance locally-managed fib indicators
        for (i, ind) in state.local_fibs.iter_mut().enumerate() {
            if let Some((_, val)) = ind.update(candle) {
                state.local_fib_values[i] = val;
            }
        }

        // P1: refresh level cache (HTF + avwap) once per bar
        state.refresh_level_cache(ctx);

        // 1B: Tick down SL cooldown counters each candle
        state.tick_sl_cooldowns();
        state.feed_divergence_pivots(ctx);

        // Trace
        trace.metric("acr_5m", acr5); trace.metric("acr_10m", acr10);
        trace.metric("vwap", ctx.series(state.vwap).get(0).unwrap_or(0.0));
        trace.metric("sl_cooldown_active", state.recent_sl.len() as f64);

        // 1. Exits
        let exit = state.check_exits(candle, ctx, trace);
        if exit.is_some() { state.advance_color_counter(bull); state.prev_bullish = Some(bull); return exit; }

        // 2. Confirm pending
        match state.pos.clone() {
            Pos::WaitLong { sl, tf_tier, label } => {
                if bull {
                    if let Some((e, s, t1, t2, t3)) = state.try_long_entry(candle, sl, tf_tier, acr5, acr10, ctx, trace) {
                        state.set_pos(Pos::Long {
                            entry: e, sl: s, tp1: t1, tp2: t2,
                            tp1_hit: false, tp2_hit: false,
                            tp3_target: t3, trailing_sl: None,
                            tier: tf_tier, label: label.clone(),
                            mae: 0.0, mfe: 0.0, mae_bars: 0, mfe_bars: 0, bar_count: 0,
                            triggered_by_mark: false,
                        });
                        // H018: build the structural TP ladder for the runner. If
                        // no qualifying levels exist, ladder stays empty and the
                        // legacy TP1/TP2/TP3 path is used.
                        if state.tp_ladder_levels > 0 {
                            let rungs = state.build_tp_ladder(t1, true);
                            if !rungs.is_empty() { state.tp_ladder = rungs; state.ladder_active = true; }
                        }
                        trace.note(&format!("Long confirmed [{}]", label));
                        state.advance_color_counter(true);
                        state.prev_bullish = Some(true);
                        let entry_extra = state.pending_entry.take().map(|pend| {
                            let sl_dist = e - s;
                            let a5 = acr5.max(1.0);
                            let sc = tf_tier.tp_multiplier();
                            let raw1 = a5 * state.tp1_mult * sc;
                            let (eff1, fee_gate) = state.fees.effective_tp1(raw1, e);
                            let vwap_now = ctx.series(state.vwap).get(0).unwrap_or(e);
                            let retest_count: u8 = label.find("retest(")
                                .and_then(|i| label[i+7..].find(')').map(|j| &label[i+7..i+7+j]))
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(0);
                            let off5 = find_bar_offset(ctx, ts - 5 * 60 * 1000, 20);
                            let vwap_5m = off5.and_then(|n| ctx.series(state.vwap).get(n)).unwrap_or(vwap_now);
                            let vwap_slope_5m = (vwap_now - vwap_5m) / 5.0;
                            let price_vs_vwap = if (e - vwap_now).abs() <= state.level_tol { "at" } else if e > vwap_now { "above" } else { "below" };
                            let vwap_distance_acr = (e - vwap_now) / a5;
                            DecisionExtra::CctrEntry(CctrEntryFeatures {
                                direction:               pend.direction,
                                label:                   label.to_string(),
                                tier:                    format!("{:?}", tf_tier),
                                level_count:             pend.level_count,
                                top_level_name:          pend.top_level_name,
                                has_sfp:                 pend.has_sfp,
                                sfp_depth:               pend.sfp_depth,
                                div_cvd_fine:            pend.div_cvd_fine,
                                div_obv_fine:            pend.div_obv_fine,
                                div_oi_fine:             pend.div_oi_fine,
                                div_cvd_med:             pend.div_cvd_med,
                                div_obv_med:             pend.div_obv_med,
                                div_oi_med:              pend.div_oi_med,
                                tent_cvd_fine:           pend.tent_cvd_fine,
                                tent_obv_fine:           pend.tent_obv_fine,
                                tent_oi_fine:            pend.tent_oi_fine,
                                div_confirmed_count:     pend.div_confirmed_count,
                                div_tentative_count:     pend.div_tentative_count,
                                absorption_ratio:        pend.absorption_ratio,
                                trap_oi_change_pct:      pend.trap_oi_change_pct,
                                vol_ratio:               pend.vol_ratio,
                                wick_ratio:              pend.wick_ratio,
                                body_pct:                pend.body_pct,
                                near_prev_sl:            pend.near_prev_sl,
                                session:                 pend.session,
                                hour_utc:                pend.hour_utc,
                                entry_ts_ms:             pend.entry_ts_ms,
                                retest_count,
                                acr_5m:                  acr5,
                                acr_10m:                 acr10,
                                sl_dist_pct:             sl_dist / e,
                                sl_dist_acr:             sl_dist / a5,
                                tp1_dist_acr:            (t1 - e) / a5,
                                tp2_dist_acr:            (t2 - e) / a5,
                                raw_tp1_dist:            raw1,
                                eff_tp1_dist:            eff1,
                                fee_gate,
                                vwap_dist_pct:           (e - vwap_now) / e,
                                vwap_slope_5m,
                                price_vs_vwap:           price_vs_vwap.to_string(),
                                vwap_distance_acr,
                                bars_since_color_change: pend.bars_since_color_change,
                            })
                        });
                        return Some(Decision { side: Side::LongEnter, entry: e,
                            stop_loss: Some(s), take_profit: Some(t2), exit_size_pct: None,
                            label: Some(label), ts_override: None, extra: entry_extra });
                    } else { state.set_pos(Pos::Flat); }
                } else if state.stalk_bars > 0 {
                    state.set_pos(Pos::StalkLong { level_price: candle.close, sl, bars_left: state.stalk_bars, tf_tier, label });
                } else { state.set_pos(Pos::Flat); }
            }
            Pos::WaitShort { sl, tf_tier, label } => {
                if bear {
                    if let Some((e, s, t1, t2, t3)) = state.try_short_entry(candle, sl, tf_tier, acr5, acr10, ctx, trace) {
                        state.set_pos(Pos::Short {
                            entry: e, sl: s, tp1: t1, tp2: t2,
                            tp1_hit: false, tp2_hit: false,
                            tp3_target: t3, trailing_sl: None,
                            tier: tf_tier, label: label.clone(),
                            mae: 0.0, mfe: 0.0, mae_bars: 0, mfe_bars: 0, bar_count: 0,
                            triggered_by_mark: false,
                        });
                        // H018: build the structural TP ladder for the runner.
                        if state.tp_ladder_levels > 0 {
                            let rungs = state.build_tp_ladder(t1, false);
                            if !rungs.is_empty() { state.tp_ladder = rungs; state.ladder_active = true; }
                        }
                        trace.note(&format!("Short confirmed [{}]", label));
                        state.advance_color_counter(false);
                        state.prev_bullish = Some(false);
                        let entry_extra = state.pending_entry.take().map(|pend| {
                            let sl_dist = s - e;
                            let a5 = acr5.max(1.0);
                            let sc = tf_tier.tp_multiplier();
                            let raw1 = a5 * state.tp1_mult * sc;
                            let (eff1, fee_gate) = state.fees.effective_tp1(raw1, e);
                            let vwap_now = ctx.series(state.vwap).get(0).unwrap_or(e);
                            let retest_count: u8 = label.find("retest(")
                                .and_then(|i| label[i+7..].find(')').map(|j| &label[i+7..i+7+j]))
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(0);
                            let off5 = find_bar_offset(ctx, ts - 5 * 60 * 1000, 20);
                            let vwap_5m = off5.and_then(|n| ctx.series(state.vwap).get(n)).unwrap_or(vwap_now);
                            let vwap_slope_5m = (vwap_now - vwap_5m) / 5.0;
                            let price_vs_vwap = if (e - vwap_now).abs() <= state.level_tol { "at" } else if e > vwap_now { "above" } else { "below" };
                            let vwap_distance_acr = (e - vwap_now) / a5;
                            DecisionExtra::CctrEntry(CctrEntryFeatures {
                                direction:               pend.direction,
                                label:                   label.to_string(),
                                tier:                    format!("{:?}", tf_tier),
                                level_count:             pend.level_count,
                                top_level_name:          pend.top_level_name,
                                has_sfp:                 pend.has_sfp,
                                sfp_depth:               pend.sfp_depth,
                                div_cvd_fine:            pend.div_cvd_fine,
                                div_obv_fine:            pend.div_obv_fine,
                                div_oi_fine:             pend.div_oi_fine,
                                div_cvd_med:             pend.div_cvd_med,
                                div_obv_med:             pend.div_obv_med,
                                div_oi_med:              pend.div_oi_med,
                                tent_cvd_fine:           pend.tent_cvd_fine,
                                tent_obv_fine:           pend.tent_obv_fine,
                                tent_oi_fine:            pend.tent_oi_fine,
                                div_confirmed_count:     pend.div_confirmed_count,
                                div_tentative_count:     pend.div_tentative_count,
                                absorption_ratio:        pend.absorption_ratio,
                                trap_oi_change_pct:      pend.trap_oi_change_pct,
                                vol_ratio:               pend.vol_ratio,
                                wick_ratio:              pend.wick_ratio,
                                body_pct:                pend.body_pct,
                                near_prev_sl:            pend.near_prev_sl,
                                session:                 pend.session,
                                hour_utc:                pend.hour_utc,
                                entry_ts_ms:             pend.entry_ts_ms,
                                retest_count,
                                acr_5m:                  acr5,
                                acr_10m:                 acr10,
                                sl_dist_pct:             sl_dist / e,
                                sl_dist_acr:             sl_dist / a5,
                                tp1_dist_acr:            (e - t1) / a5,
                                tp2_dist_acr:            (e - t2) / a5,
                                raw_tp1_dist:            raw1,
                                eff_tp1_dist:            eff1,
                                fee_gate,
                                vwap_dist_pct:           (vwap_now - e) / e,
                                vwap_slope_5m,
                                price_vs_vwap:           price_vs_vwap.to_string(),
                                vwap_distance_acr,
                                bars_since_color_change: pend.bars_since_color_change,
                            })
                        });
                        return Some(Decision { side: Side::ShortEnter, entry: e,
                            stop_loss: Some(s), take_profit: Some(t2), exit_size_pct: None,
                            label: Some(label), ts_override: None, extra: entry_extra });
                    } else { state.set_pos(Pos::Flat); }
                } else if state.stalk_bars > 0 {
                    state.set_pos(Pos::StalkShort { level_price: candle.close, sl, bars_left: state.stalk_bars, tf_tier, label });
                } else { state.set_pos(Pos::Flat); }
            }
            Pos::StalkLong { level_price, sl, bars_left, tf_tier, label } => {
                if bars_left == 0 { state.set_pos(Pos::Flat); }
                else {
                    let mut still_stalk = true;
                    if let Some(wb) = state.prev_bullish {
                        if !wb && bull && state.bull_wick_ok(candle)
                            && (candle.close - level_price).abs() <= state.level_tol {
                            state.set_pos(Pos::WaitLong { sl: candle.low, tf_tier, label: CctrZoneFib::add_retest(&label) });
                            still_stalk = false;
                        }
                    }
                    if still_stalk {
                        state.set_pos(Pos::StalkLong { level_price, sl, bars_left: bars_left - 1, tf_tier, label });
                    }
                }
            }
            Pos::StalkShort { level_price, sl, bars_left, tf_tier, label } => {
                if bars_left == 0 { state.set_pos(Pos::Flat); }
                else {
                    let mut still_stalk = true;
                    if let Some(wb) = state.prev_bullish {
                        if wb && bear && state.bear_wick_ok(candle)
                            && (candle.close - level_price).abs() <= state.level_tol {
                            state.set_pos(Pos::WaitShort { sl: candle.high, tf_tier, label: CctrZoneFib::add_retest(&label) });
                            still_stalk = false;
                        }
                    }
                    if still_stalk {
                        state.set_pos(Pos::StalkShort { level_price, sl, bars_left: bars_left - 1, tf_tier, label });
                    }
                }
            }
            _ => {}
        }

        // 3. Zone→Reaction→Fib state machine (replaces CCTR's touch-entry detection)
        //
        // The original CCTR strategy fires Wait{Long,Short} immediately when a
        // reversal candle prints at a level + confluence. This variant defers:
        // a level becomes an "armed zone", we wait for a reaction-pivot in the
        // favored direction, then a pullback into [fib_lo, fib_hi], then look
        // for the CCTR reversal candle there. Confluence is checked at signal
        // time: ≥1 zone-intrinsic property (SFP/abs/wall/big_delta) AND ≥1
        // bi-anchor divergence (prior↔zone OR zone↔fib_entry).
        //
        // Post-entry behavior (TP1/TP2/TP3, BE-after-TP1, trailing SL) is
        // unchanged from CCTR — sharing the same `Pos` enum and exit code.
        state.update_zigzag_tracking(ctx);
        state.tick_armed_zones(candle, ctx, acr5);
        state.arm_new_zones(candle, ctx);
        state.try_zone_signal_entry(candle, ts, acr5, acr10, bull, bear, trace);

        state.advance_color_counter(bull);
        state.prev_bullish = Some(bull);
        None
    }),

    update_trade(|state, trade, _ctx, trace| {
        let p = trade.price;
        // Intrabar MAE/MFE update using tick price as proxy
        match &mut state.pos {
            Pos::Long { mae, mfe, mae_bars, mfe_bars, bar_count, entry, .. } => {
                let e = *entry;
                let runup = p - e;
                let drawdown = e - p;
                if runup    > 0.0 && runup    > *mfe { *mfe_bars = *bar_count; *mfe = runup; }
                if drawdown > 0.0 && drawdown > *mae { *mae_bars = *bar_count; *mae = drawdown; }
            }
            Pos::Short { mae, mfe, mae_bars, mfe_bars, bar_count, entry, .. } => {
                let e = *entry;
                let runup = e - p;
                let drawdown = p - e;
                if runup    > 0.0 && runup    > *mfe { *mfe_bars = *bar_count; *mfe = runup; }
                if drawdown > 0.0 && drawdown > *mae { *mae_bars = *bar_count; *mae = drawdown; }
            }
            _ => {}
        }
        match state.pos.clone() {
            Pos::Long { sl, tp2_hit, trailing_sl, entry, ref label, mae, mfe, mae_bars, mfe_bars, bar_count, .. } => {
                let effective_sl = if tp2_hit { trailing_sl.unwrap_or(entry) } else { sl };
                if p <= effective_sl {
                    state.record_sl_event(effective_sl, trade.ts_ms); // 1B
                    state.set_pos(Pos::Flat); trace.note("Intrabar Long SL");
                    let exit_label = if tp2_hit { format!("intrabar_trail_stop | {}", label) } else { format!("intrabar_SL | {}", label) };
                    let exit_extra = DecisionExtra::CctrExit(CctrExitFeatures { mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                    return Some(Decision { side: Side::LongExitSl, entry: effective_sl,
                        stop_loss: None, take_profit: None, exit_size_pct: Some(1.0),
                        label: Some(exit_label), ts_override: None, extra: Some(exit_extra) });
                }
                None
            }
            Pos::Short { sl, tp2_hit, trailing_sl, entry, ref label, mae, mfe, mae_bars, mfe_bars, bar_count, .. } => {
                let effective_sl = if tp2_hit { trailing_sl.unwrap_or(entry) } else { sl };
                if p >= effective_sl {
                    state.record_sl_event(effective_sl, trade.ts_ms); // 1B
                    state.set_pos(Pos::Flat); trace.note("Intrabar Short SL");
                    let exit_label = if tp2_hit { format!("intrabar_trail_stop | {}", label) } else { format!("intrabar_SL | {}", label) };
                    let exit_extra = DecisionExtra::CctrExit(CctrExitFeatures { mae, mfe, mae_bars, mfe_bars, bar_count, triggered_by_mark: false });
                    return Some(Decision { side: Side::ShortExitSl, entry: effective_sl,
                        stop_loss: None, take_profit: None, exit_size_pct: Some(1.0),
                        label: Some(exit_label), ts_override: None, extra: Some(exit_extra) });
                }
                None
            }
            _ => None,
        }
    }),

    role = "strategy",
    pane = "overlay",
}

// ═══════════════════════════════════════════════════════════════════════
// Defaults
// ═══════════════════════════════════════════════════════════════════════

fn def_acr_period()  -> usize { 14 }
fn def_tp1_mult()    -> f64   { 1.0 }
fn def_tp2_mult()    -> f64   { 1.0 }
fn def_sl_atr_mult() -> f64   { 0.0 }
fn def_level_tol()   -> f64   { 50.0 }
fn def_tp_snap_tol() -> f64   { 75.0 }
fn def_true()        -> bool  { true }
fn def_min_wick()    -> f64   { 0.3 }
fn def_oi_chg()      -> f64   { 1.0 }
fn def_price_flat()  -> f64   { 0.3 }
fn def_vol_spike()   -> f64   { 2.0 }
fn def_stalk()       -> usize { 5 }
fn def_taker_fee()   -> f64   { 0.00055 }
fn def_maker_fee()   -> f64   { 0.00020 }
fn def_tp1_close()   -> f64   { 0.5 }
fn def_profit_mult() -> f64   { 1.5 }
fn def_gate_mult()   -> f64   { 3.0 }
// 1B defaults
fn def_sl_cooldown_zone() -> f64   { 0.0005 }  // 0.05%
fn def_sl_cooldown_bars() -> usize { 5 }
fn def_mark_price_source() -> String { "midpoint".to_string() }
fn def_book_price_tick() -> f64 { 0.5 }

fn schema_ratio(_: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
    schemars::schema::Schema::Object(schemars::schema::SchemaObject {
        instance_type: Some(schemars::schema::SingleOrVec::Single(Box::new(schemars::schema::InstanceType::Number))),
        number: Some(Box::new(schemars::schema::NumberValidation {
            minimum: Some(0.0),
            maximum: Some(1.0),
            ..Default::default()
        })),
        ..Default::default()
    })
}

fn schema_nonneg_number(_: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
    schemars::schema::Schema::Object(schemars::schema::SchemaObject {
        instance_type: Some(schemars::schema::SingleOrVec::Single(Box::new(schemars::schema::InstanceType::Number))),
        number: Some(Box::new(schemars::schema::NumberValidation {
            minimum: Some(0.0),
            ..Default::default()
        })),
        ..Default::default()
    })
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

// ── zone_fib param defaults ──
fn def_reaction_zz_depth()        -> u32         { 30 }
// Empirically: 30/20 fires 0 trades because a zz_d30 pivot itself needs
// ~30 bars to confirm, consuming the entire arm-timeout budget. 100/50
// gives ~38 trades on the 2024-08 sanity period with all other gates
// at default tight settings (vs CCTR's 676 — 5.6× more selective).
fn def_zone_arm_timeout_bars()    -> u32         { 100 }
fn def_pullback_timeout_bars()    -> u32         { 50 }
fn def_fib_anchor_mode()          -> String      { "zone_to_reaction".to_string() }
fn def_zone_opposite_break_atr()  -> f64         { 0.5 }
fn def_re_test_limit()            -> u32         { 2 }
fn def_wall_size_mult()           -> f64         { 5.0 }
fn def_big_delta_mult()           -> f64         { 3.0 }
fn def_divergence_min_pct()       -> f64         { 0.001 }
fn def_divergence_channels()      -> Vec<String> { vec!["cvd".to_string(), "oi".to_string()] }
fn def_armed_zones_cap()          -> usize      { 64 }
fn def_tp_ladder_fracs()          -> Vec<f64>   { vec![0.5, 0.25, 0.15] }

// Custom factory for CctrZoneFib that exposes pos state via DynStrategy.
inventory::submit! {
    crate::runtime::StrategyFactory {
        id: "cctr_zone_fib",
        ctor: |v: &serde_json::Value, ctx: &crate::runtime::StrategyInitContext|
            -> anyhow::Result<(Box<dyn crate::runtime::DynStrategy>, Vec<crate::runtime::Requirement>)>
        {
            let overrides = if let Some(ov) = v.get("_indicator_overrides").and_then(|x| x.as_object()) {
                ov.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
            } else {
                std::collections::BTreeMap::new()
            };
            let p: CctrZoneFibParams = if v.is_null() {
                serde_json::from_value(serde_json::json!({}))?
            } else {
                serde_json::from_value(v.clone())?
            };
            let mut setup = crate::runtime::Setup::new(ctx.clone(), overrides);
            let strat = <CctrZoneFib as crate::StrategySpec>::init(&p, &mut setup);
            let reqs = setup.requirements().to_vec();

            struct CctrZoneFibWrapper(CctrZoneFib);

            impl crate::runtime::DynStrategy for CctrZoneFibWrapper {
                fn id(&self) -> &'static str { "cctr_zone_fib" }
                fn warmup_bars(&self) -> usize { self.0.warmup_bars() }
                fn update(
                    &mut self,
                    c: &indicators_core::prelude::CandleView,
                    ctx: &crate::context::Context,
                    trace: &mut crate::types::TraceLog,
                ) -> Option<crate::types::Decision> {
                    <CctrZoneFib as crate::StrategySpec>::update(&mut self.0, c, ctx, trace)
                }
                fn update_trade(
                    &mut self,
                    t: &indicators_core::prelude::TradeView,
                    ctx: &crate::context::Context,
                    trace: &mut crate::types::TraceLog,
                ) -> Option<crate::types::Decision> {
                    <CctrZoneFib as crate::StrategySpec>::update_trade(&mut self.0, t, ctx, trace)
                }
                fn pos_as_json(&self) -> Option<serde_json::Value> {
                    Some(self.0.pos_as_json())
                }
                fn restore_pos(&mut self, v: serde_json::Value) -> anyhow::Result<()> {
                    self.0.restore_pos(v)
                }
                fn is_pos_dirty(&self) -> bool { self.0.is_pos_dirty() }
                fn clear_pos_dirty(&mut self) { self.0.clear_pos_dirty() }
                fn update_mark_price(
                    &mut self,
                    mark_price: f64,
                    ctx: &crate::context::Context,
                    trace: &mut crate::types::TraceLog,
                ) -> Option<crate::types::Decision> {
                    self.0.check_sl_tp_at(mark_price, ctx, trace)
                }
                fn mark_triggered_exits(&self) -> u64 { self.0.mark_triggered_exits }
                fn keeps_runner(&self) -> bool {
                    self.0.ladder_active
                        || matches!(self.0.pos, Pos::Long { tp3_target: Some(_), .. } | Pos::Short { tp3_target: Some(_), .. })
                }
                fn push_book_snapshot(&mut self, snap: &crate::book_snapshot::BookSnapshot) {
                    self.0.push_book_snapshot(snap);
                }
                fn drain_zone_events(&mut self) -> Vec<serde_json::Value> {
                    self.0.take_zone_events()
                }
            }

            Ok((Box::new(CctrZoneFibWrapper(strat)), reqs))
        }
    }
}

// (find_bar_offset tests are in strategies::cctr — no duplication here.)