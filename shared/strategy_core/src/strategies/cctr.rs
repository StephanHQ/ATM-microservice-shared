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
//  now live in strategies/cctr_common.rs and are imported above.)

// ═══════════════════════════════════════════════════════════════════════
// Strategy struct
// ═══════════════════════════════════════════════════════════════════════

pub struct Cctr {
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

    /// P1: cached flat level list from ctx.all_levels_with_tier() + local avwap
    cached_all_levels: Vec<(f64, String)>,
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
}

// ═══════════════════════════════════════════════════════════════════════
// Helpers
// ═══════════════════════════════════════════════════════════════════════

impl Cctr {
    fn set_pos(&mut self, new_pos: Pos) {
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
        for (lv, _tier) in &self.cached_all_levels {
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
        for (lv, tier_str) in &self.cached_all_levels {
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

    /// P1: refresh cached flat level list when HTF data changes.
    /// Also incorporates current_avwap_levels (P3) since those are no longer in ctx.
    fn refresh_level_cache(&mut self, ctx: &crate::context::Context) {
        let raw = ctx.all_levels_with_tier();
        let hash = {
            let mut h: u64 = (raw.len() as u64).wrapping_add(self.current_avwap_levels.len() as u64 * 7919);
            for (p, _) in raw.iter().take(10) {
                h = h.wrapping_mul(31).wrapping_add(p.to_bits());
            }
            for (p, _) in self.current_avwap_levels.iter().take(6) {
                h = h.wrapping_mul(31).wrapping_add(p.to_bits());
            }
            h
        };
        if hash != self.cached_levels_hash {
            self.cached_all_levels = raw.into_iter().map(|(p, t)| (p, t.to_string())).collect();
            for (price, _from_high) in &self.current_avwap_levels {
                if *price > 0.0 && price.is_finite() {
                    self.cached_all_levels.push((*price, "intraday".to_string()));
                }
            }
            self.cached_levels_hash = hash;
        }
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

    /// Real-time mark price SL/TP check. Called by the NT wrapper's `on_mark_price` callback.
    /// Updates `last_mark_price` and returns a Decision if the mark price crosses SL or TP.
    pub fn check_sl_tp_at(&mut self, mark_price: f64, _ctx: &Context, tr: &mut crate::types::TraceLog) -> Option<Decision> {
        self.last_mark_price = mark_price;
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
    name = "cctr",
    display = "CCTR (Trend Reversal Scalp)",
    struct Cctr,
    output crate::types::Decision,

    params CctrParams {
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
    },

    init(|p, setup| {
        Cctr {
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
                            state.set_pos(Pos::WaitLong { sl: candle.low, tf_tier, label: Cctr::add_retest(&label) });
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
                            state.set_pos(Pos::WaitShort { sl: candle.high, tf_tier, label: Cctr::add_retest(&label) });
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

        // 3. Detect CCTR reversal (Flat only) — with 1A/1B/1C gates
        if matches!(state.pos, Pos::Flat) {
            if let Some(was_bull) = state.prev_bullish {
                let sess = state.session_bonus && Cctr::is_near_session_open(ts);

                // ── Bullish reversal ────────────────────────────
                if !was_bull && bull && state.bull_wick_ok(candle) {
                    let (at_lv, tier, level_descs) = state.near_level_with_tier(candle.close, ctx);
                    let (has_div, _, divs, _) = state.check_divergences();
                    let sfp = state.bullish_sfp(candle);
                    let has_abs = Cctr::bull_absorption(candle);
                    let has_trap = state.bull_trap(candle, ts);
                    let vol_spike = state.vol_tracker.is_spike(state.vol_spike_mult);

                    let hour_utc = ((ts / 3_600_000) % 24) as u8;
                    let acr_crash = state.acr_crash_ratio > 0.0
                        && acr10 > 0.0
                        && (acr5 / acr10) < state.acr_crash_ratio;
                    let hour_blocked = state.skip_long_hours.contains(&hour_utc);

                    {
                        if hour_blocked {
                            trace.note("SKIP — hour filter (long)");
                        }
                        else if acr_crash {
                            trace.note("SKIP — ACR-crash regime");
                        }
                        else if Cctr::should_suppress_vol_spike_only(at_lv, sfp, has_div, has_abs, has_trap, vol_spike) {
                            trace.note("SKIP — vol_spike only (no level/SFP)");
                        }
                        else if state.in_sl_cooldown_zone(candle.close) {
                            trace.note("SKIP — SL cooldown zone active");
                        }
                        else {
                            let (avg_vol, cur_vol) = state.vol_tracker.avg_and_current();
                            let vol_ratio = if avg_vol > 0.0 { cur_vol / avg_vol } else { 0.0 };
                            let trap_oi_pct = state.oi_tracker.change_pct(ts, 10).unwrap_or(0.0);
                            let abs_ratio = candle.delta
                                .filter(|&d| d < 0.0)
                                .map(|d| if candle.volume > 0.0 { d.abs() / candle.volume } else { 0.0 })
                                .unwrap_or(0.0);
                            let wick_ratio = {
                                let r = candle.high - candle.low;
                                if r > 0.0 { (candle.open.min(candle.close) - candle.low) / r } else { 0.0 }
                            };
                            let label = state.build_label("Long", &level_descs, tier, sfp,
                                &divs, has_trap, abs_ratio, trap_oi_pct, vol_ratio, wick_ratio, sess);
                            state.set_pos(Pos::WaitLong { sl: candle.low, tf_tier: tier, label: label.clone() });
                            trace.note(&format!("Bullish CCTR: {}", label));
                            let candle_range = candle.high - candle.low;
                            let body_pct = if candle_range > 0.0 { (candle.close - candle.open).abs() / candle_range } else { 0.0 };
                            let hour_utc = ((ts / 3_600_000) % 24) as u8;
                            let (_, _, all_divs, _) = state.check_divergences();
                            let conf_count = [state.div_cvd_fine.has_active_bull(), state.div_obv_fine.has_active_bull(), state.div_oi_fine.has_active_bull(),
                                             state.div_cvd_med.has_active_bull(),  state.div_obv_med.has_active_bull(),  state.div_oi_med.has_active_bull()]
                                .iter().filter(|&&b| b).count() as u8;
                            let tent_count = [state.tent_cvd_fine.latest().map_or(false, |e| matches!(e.kind, DivergenceKind::Bullish)),
                                              state.tent_obv_fine.latest().map_or(false, |e| matches!(e.kind, DivergenceKind::Bullish)),
                                              state.tent_oi_fine.latest().map_or(false,  |e| matches!(e.kind, DivergenceKind::Bullish))]
                                .iter().filter(|&&b| b).count() as u8;
                            let _ = all_divs; // used only for count above
                            state.pending_entry = Some(CctrPending {
                                level_count: level_descs.len() as u16,
                                top_level_name: level_descs.first().cloned().unwrap_or_default(),
                                has_sfp: sfp.is_some(),
                                sfp_depth: sfp.unwrap_or(0) as u16,
                                div_cvd_fine: state.div_cvd_fine.has_active_bull(),
                                div_obv_fine: state.div_obv_fine.has_active_bull(),
                                div_oi_fine:  state.div_oi_fine.has_active_bull(),
                                div_cvd_med:  state.div_cvd_med.has_active_bull(),
                                div_obv_med:  state.div_obv_med.has_active_bull(),
                                div_oi_med:   state.div_oi_med.has_active_bull(),
                                tent_cvd_fine: state.tent_cvd_fine.latest().map_or(false, |e| matches!(e.kind, DivergenceKind::Bullish)),
                                tent_obv_fine: state.tent_obv_fine.latest().map_or(false, |e| matches!(e.kind, DivergenceKind::Bullish)),
                                tent_oi_fine:  state.tent_oi_fine.latest().map_or(false,  |e| matches!(e.kind, DivergenceKind::Bullish)),
                                div_confirmed_count: conf_count,
                                div_tentative_count: tent_count,
                                absorption_ratio: abs_ratio,
                                trap_oi_change_pct: trap_oi_pct,
                                vol_ratio,
                                wick_ratio,
                                body_pct,
                                near_prev_sl: false, // gate already excluded this case
                                session: sess,
                                hour_utc,
                                entry_ts_ms: ts,
                                direction: "Long".to_string(),
                                bars_since_color_change: state.consecutive_same_color,
                            });
                        }
                    }
                }

                // ── Bearish reversal ────────────────────────────
                if was_bull && bear && state.bear_wick_ok(candle) {
                    let (at_lv, tier, level_descs) = state.near_level_with_tier(candle.close, ctx);
                    let (_, has_div, _, bear_divs) = state.check_divergences();
                    let sfp = state.bearish_sfp(candle);
                    let has_abs = Cctr::bear_absorption(candle);
                    let has_trap = state.bear_trap(candle, ts);
                    let vol_spike = state.vol_tracker.is_spike(state.vol_spike_mult);

                    let hour_utc = ((ts / 3_600_000) % 24) as u8;
                    let acr_crash = state.acr_crash_ratio > 0.0
                        && acr10 > 0.0
                        && (acr5 / acr10) < state.acr_crash_ratio;
                    let hour_blocked = state.skip_short_hours.contains(&hour_utc);

                    {
                        if hour_blocked {
                            trace.note("SKIP — hour filter (short)");
                        }
                        else if acr_crash {
                            trace.note("SKIP — ACR-crash regime");
                        }
                        else if Cctr::should_suppress_vol_spike_only(at_lv, sfp, has_div, has_abs, has_trap, vol_spike) {
                            trace.note("SKIP — vol_spike only (no level/SFP)");
                        }
                        else if state.in_sl_cooldown_zone(candle.close) {
                            trace.note("SKIP — SL cooldown zone active");
                        }
                        else {
                            let (avg_vol, cur_vol) = state.vol_tracker.avg_and_current();
                            let vol_ratio = if avg_vol > 0.0 { cur_vol / avg_vol } else { 0.0 };
                            let trap_oi_pct = state.oi_tracker.change_pct(ts, 10).unwrap_or(0.0);
                            let abs_ratio = candle.delta
                                .filter(|&d| d > 0.0)
                                .map(|d| if candle.volume > 0.0 { d.abs() / candle.volume } else { 0.0 })
                                .unwrap_or(0.0);
                            let wick_ratio = {
                                let r = candle.high - candle.low;
                                if r > 0.0 { (candle.high - candle.open.max(candle.close)) / r } else { 0.0 }
                            };
                            let label = state.build_label("Short", &level_descs, tier, sfp,
                                &bear_divs, has_trap, abs_ratio, trap_oi_pct, vol_ratio, wick_ratio, sess);
                            state.set_pos(Pos::WaitShort { sl: candle.high, tf_tier: tier, label: label.clone() });
                            trace.note(&format!("Bearish CCTR: {}", label));
                            let candle_range = candle.high - candle.low;
                            let body_pct = if candle_range > 0.0 { (candle.close - candle.open).abs() / candle_range } else { 0.0 };
                            let hour_utc = ((ts / 3_600_000) % 24) as u8;
                            let conf_count = [state.div_cvd_fine.has_active_bear(), state.div_obv_fine.has_active_bear(), state.div_oi_fine.has_active_bear(),
                                             state.div_cvd_med.has_active_bear(),  state.div_obv_med.has_active_bear(),  state.div_oi_med.has_active_bear()]
                                .iter().filter(|&&b| b).count() as u8;
                            let tent_count = [state.tent_cvd_fine.latest().map_or(false, |e| matches!(e.kind, DivergenceKind::Bearish)),
                                              state.tent_obv_fine.latest().map_or(false, |e| matches!(e.kind, DivergenceKind::Bearish)),
                                              state.tent_oi_fine.latest().map_or(false,  |e| matches!(e.kind, DivergenceKind::Bearish))]
                                .iter().filter(|&&b| b).count() as u8;
                            state.pending_entry = Some(CctrPending {
                                level_count: level_descs.len() as u16,
                                top_level_name: level_descs.first().cloned().unwrap_or_default(),
                                has_sfp: sfp.is_some(),
                                sfp_depth: sfp.unwrap_or(0) as u16,
                                div_cvd_fine: state.div_cvd_fine.has_active_bear(),
                                div_obv_fine: state.div_obv_fine.has_active_bear(),
                                div_oi_fine:  state.div_oi_fine.has_active_bear(),
                                div_cvd_med:  state.div_cvd_med.has_active_bear(),
                                div_obv_med:  state.div_obv_med.has_active_bear(),
                                div_oi_med:   state.div_oi_med.has_active_bear(),
                                tent_cvd_fine: state.tent_cvd_fine.latest().map_or(false, |e| matches!(e.kind, DivergenceKind::Bearish)),
                                tent_obv_fine: state.tent_obv_fine.latest().map_or(false, |e| matches!(e.kind, DivergenceKind::Bearish)),
                                tent_oi_fine:  state.tent_oi_fine.latest().map_or(false,  |e| matches!(e.kind, DivergenceKind::Bearish)),
                                div_confirmed_count: conf_count,
                                div_tentative_count: tent_count,
                                absorption_ratio: abs_ratio,
                                trap_oi_change_pct: trap_oi_pct,
                                vol_ratio,
                                wick_ratio,
                                body_pct,
                                near_prev_sl: false,
                                session: sess,
                                hour_utc,
                                entry_ts_ms: ts,
                                direction: "Short".to_string(),
                                bars_since_color_change: state.consecutive_same_color,
                            });
                        }
                    }
                }
            }
        }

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

// Custom factory for Cctr that exposes pos state via DynStrategy.
inventory::submit! {
    crate::runtime::StrategyFactory {
        id: "cctr",
        ctor: |v: &serde_json::Value, ctx: &crate::runtime::StrategyInitContext|
            -> anyhow::Result<(Box<dyn crate::runtime::DynStrategy>, Vec<crate::runtime::Requirement>)>
        {
            let overrides = if let Some(ov) = v.get("_indicator_overrides").and_then(|x| x.as_object()) {
                ov.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
            } else {
                std::collections::BTreeMap::new()
            };
            let p: CctrParams = if v.is_null() {
                serde_json::from_value(serde_json::json!({}))?
            } else {
                serde_json::from_value(v.clone())?
            };
            let mut setup = crate::runtime::Setup::new(ctx.clone(), overrides);
            let strat = <Cctr as crate::StrategySpec>::init(&p, &mut setup);
            let reqs = setup.requirements().to_vec();

            struct CctrWrapper(Cctr);

            impl crate::runtime::DynStrategy for CctrWrapper {
                fn id(&self) -> &'static str { "cctr" }
                fn warmup_bars(&self) -> usize { self.0.warmup_bars() }
                fn update(
                    &mut self,
                    c: &indicators_core::prelude::CandleView,
                    ctx: &crate::context::Context,
                    trace: &mut crate::types::TraceLog,
                ) -> Option<crate::types::Decision> {
                    <Cctr as crate::StrategySpec>::update(&mut self.0, c, ctx, trace)
                }
                fn update_trade(
                    &mut self,
                    t: &indicators_core::prelude::TradeView,
                    ctx: &crate::context::Context,
                    trace: &mut crate::types::TraceLog,
                ) -> Option<crate::types::Decision> {
                    <Cctr as crate::StrategySpec>::update_trade(&mut self.0, t, ctx, trace)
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
                    matches!(self.0.pos, Pos::Long { tp3_target: Some(_), .. } | Pos::Short { tp3_target: Some(_), .. })
                }
                fn push_book_snapshot(&mut self, snap: &crate::book_snapshot::BookSnapshot) {
                    self.0.push_book_snapshot(snap);
                }
            }

            Ok((Box::new(CctrWrapper(strat)), reqs))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::find_bar_offset;
    use crate::context::Context;
    use indicators_core::prelude::CandleView;

    fn candle(ts_ms: i64) -> CandleView {
        CandleView {
            ts_ms,
            open: 0.0, high: 0.0, low: 0.0, close: 0.0, volume: 0.0,
            open_interest: None, cvd: None, obv: None, delta: None,
            buy_volume: None, sell_volume: None,
        }
    }

    // Reference: the original O(n) implementation for comparison.
    fn linear_find(ctx: &Context, target_ts_ms: i64, max_lookback: usize) -> Option<usize> {
        for n in 0..max_lookback {
            match ctx.candles().get(n) {
                Some(c) if c.ts_ms == target_ts_ms => return Some(n),
                Some(c) if c.ts_ms < target_ts_ms => {
                    return if n > 0 { Some(n - 1) } else { Some(n) };
                }
                Some(_) => continue,
                None => return None,
            }
        }
        None
    }

    fn make_ctx(timestamps: &[i64]) -> (Vec<CandleView>, usize) {
        // candle_buffer is oldest-first; current_idx = last index = newest bar at offset 0
        let buf: Vec<CandleView> = timestamps.iter().map(|&t| candle(t)).collect();
        let idx = buf.len().saturating_sub(1);
        (buf, idx)
    }

    #[test]
    fn binary_matches_linear_full_buffer() {
        // 10 candles, ts 100..1000 ascending (oldest→newest in slice).
        // offset 0 = ts=1000, offset 9 = ts=100.
        let ts: Vec<i64> = (1..=10).map(|i| i * 100).collect();
        let (buf, idx) = make_ctx(&ts);
        let ctx = Context::new(&[], &buf, idx, &[], &[]);
        let max_lookback = 10;

        let targets = [50i64, 100, 150, 200, 250, 500, 750, 999, 1000, 1001, 1500];
        for &t in &targets {
            assert_eq!(
                find_bar_offset(&ctx, t, max_lookback),
                linear_find(&ctx, t, max_lookback),
                "mismatch for target_ts_ms={t}",
            );
        }
    }

    #[test]
    fn binary_matches_linear_partial_buffer() {
        // 3 candles available, max_lookback=10 (tests early-warmup path).
        let ts = [100i64, 200, 300];
        let (buf, idx) = make_ctx(&ts);
        let ctx = Context::new(&[], &buf, idx, &[], &[]);

        let targets = [50i64, 100, 150, 200, 250, 300, 350];
        for &t in &targets {
            assert_eq!(
                find_bar_offset(&ctx, t, 10),
                linear_find(&ctx, t, 10),
                "mismatch for target_ts_ms={t} (partial buffer)",
            );
        }
    }

    #[test]
    fn binary_exact_match_any_position() {
        let ts: Vec<i64> = (0..50).map(|i| i * 60_000).collect(); // 50 "1-minute" bars
        let (buf, idx) = make_ctx(&ts);
        let ctx = Context::new(&[], &buf, idx, &[], &[]);
        let max_lookback = 50;

        for (i, &t) in ts.iter().enumerate() {
            let expected_offset = ts.len() - 1 - i;
            let got = find_bar_offset(&ctx, t, max_lookback);
            assert_eq!(got, Some(expected_offset), "exact match failed for ts={t}");
        }
    }
}