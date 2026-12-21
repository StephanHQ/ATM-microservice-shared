// shared/indicators_core/src/anchored_vwap.rs
//! Anchored VWAP — now a multi-line series indicator producing one value
//! per active anchor per bar. Each anchor resets at a confirmed zigzag pivot.
//!
//! ARCHITECTURE CHANGE: was a PivotIndicator (events) — now a Series indicator
//! with multi-value emission via the save_values mechanism.
//!
//! Output model:
//!   - `avwap_0` through `avwap_N-1`: current VWAP of each active anchor
//!   - `avwap_is_high_0` through `avwap_is_high_N-1`: 1.0 if anchor was swing high, 0.0 if low
//!
//! The strategy processor reads these via multiple Series tokens (one per anchor slot).
//! When an anchor is retired (rolls off the max_anchors window), its slot's values
//! become NaN until a new anchor fills it.

use crate::candle_view::CandleView;
use crate::indicator::Indicator;
use serde_json::Value;

// ── Internal mini-zigzag for pivot detection (unchanged) ───────────────

#[derive(Clone, Debug)]
struct MiniPivot {
    ts_ms: i64,
    price: f64,
    is_high: bool,
}

struct MiniZigZag {
    dev_threshold: f64,
    d: usize,
    highs: Vec<f64>,
    lows: Vec<f64>,
    times: Vec<i64>,
    pivots: Vec<MiniPivot>,
}

impl MiniZigZag {
    fn new(dev: f64, depth: usize) -> Self {
        Self {
            dev_threshold: dev,
            d: (depth / 2).max(2),
            highs: Vec::new(),
            lows: Vec::new(),
            times: Vec::new(),
            pivots: Vec::new(),
        }
    }

    fn push(&mut self, ts_ms: i64, high: f64, low: f64) -> Option<MiniPivot> {
        self.highs.push(high);
        self.lows.push(low);
        self.times.push(ts_ms);
        self.try_confirm()
    }

    fn try_confirm(&mut self) -> Option<MiniPivot> {
        let i = self.highs.len();
        let d = self.d;
        if i <= d * 2 { return None; }
        let k = i - 1 - d;

        let hi = self.is_high_at(k, d);
        let lo = self.is_low_at(k, d);
        let mut appended = false;

        if hi {
            let (_, a) = self.push_or_update(k, true);
            appended |= a;
        }
        if lo && !appended {
            let (_, a) = self.push_or_update(k, false);
            appended |= a;
        }

        if appended && self.pivots.len() >= 2 {
            return Some(self.pivots[self.pivots.len() - 2].clone());
        }
        None
    }

    fn is_high_at(&self, k: usize, d: usize) -> bool {
        if k < d || k + d >= self.highs.len() { return false; }
        let p = self.highs[k];
        for j in k.saturating_sub(d)..k { if self.highs[j] > p { return false; } }
        for j in (k + 1)..=k + d { if self.highs[j] >= p { return false; } }
        true
    }

    fn is_low_at(&self, k: usize, d: usize) -> bool {
        if k < d || k + d >= self.lows.len() { return false; }
        let p = self.lows[k];
        for j in k.saturating_sub(d)..k { if self.lows[j] < p { return false; } }
        for j in (k + 1)..=k + d { if self.lows[j] <= p { return false; } }
        true
    }

    fn dev_pct(from: f64, to: f64) -> f64 {
        if from == 0.0 { 0.0 } else { 100.0 * (to - from) / from.abs() }
    }

    fn push_or_update(&mut self, k: usize, is_high: bool) -> (bool, bool) {
        let ts = self.times[k];
        let price = if is_high { self.highs[k] } else { self.lows[k] };

        if let Some(last) = self.pivots.last_mut() {
            if last.is_high == is_high {
                let better = if is_high { price > last.price } else { price < last.price };
                if better {
                    last.ts_ms = ts; last.price = price;
                }
                return (better, false);
            } else {
                let dev = Self::dev_pct(last.price, price);
                let ok = (!last.is_high && dev >= self.dev_threshold)
                    || (last.is_high && dev <= -self.dev_threshold);
                if ok {
                    self.pivots.push(MiniPivot { ts_ms: ts, price, is_high });
                    return (true, true);
                }
                return (false, false);
            }
        }
        self.pivots.push(MiniPivot { ts_ms: ts, price, is_high });
        (true, true)
    }
}

// ── Single anchored VWAP accumulator ───────────────────────────────────

#[derive(Clone, Debug)]
struct AnchorAccum {
    is_high: bool,
    cum_pv: f64,
    cum_vol: f64,
    current_vwap: f64,
}

impl AnchorAccum {
    fn new(is_high: bool) -> Self {
        Self { is_high, cum_pv: 0.0, cum_vol: 0.0, current_vwap: 0.0 }
    }

    fn update(&mut self, c: &CandleView) {
        let typical = (c.high + c.low + c.close) / 3.0;
        self.cum_pv += typical * c.volume;
        self.cum_vol += c.volume;
        self.current_vwap = if self.cum_vol > 0.0 {
            self.cum_pv / self.cum_vol
        } else {
            c.close
        };
    }
}

// ── Main indicator (series, not pivot) ─────────────────────────────────

pub struct AnchoredVwap {
    zigzag: MiniZigZag,
    max_anchors: usize,
    anchors: Vec<AnchorAccum>,
    /// Which anchor slot this instance emits (0..max_anchors)
    slot: usize,
    /// What field to emit: "price" or "is_high"
    field: String,
}

impl AnchoredVwap {
    pub fn from_params(params: &Value) -> Self {
        let dev = params.get("zigzag_dev").and_then(|v| v.as_f64()).unwrap_or(1.0);
        let depth = params.get("zigzag_depth").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
        let max_anchors = params.get("max_anchors").and_then(|v| v.as_u64()).unwrap_or(6) as usize;
        let slot = params.get("slot").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let field = params.get("field")
            .and_then(|v| v.as_str())
            .unwrap_or("price")
            .to_string();

        Self {
            zigzag: MiniZigZag::new(dev, depth),
            max_anchors: max_anchors.max(1),
            anchors: Vec::with_capacity(max_anchors + 1),
            slot: slot.min(max_anchors.saturating_sub(1)),
            field,
        }
    }
}

impl Indicator for AnchoredVwap {
    fn name(&self) -> &'static str { "anchored_vwap" }
    fn warmup_bars(&self) -> usize { self.zigzag.d * 4 }

    fn update(&mut self, c: &CandleView) -> Option<(i64, f64)> {
        // 1. New pivot? spawn a new anchor
        if let Some(pivot) = self.zigzag.push(c.ts_ms, c.high, c.low) {
            self.anchors.push(AnchorAccum::new(pivot.is_high));
            while self.anchors.len() > self.max_anchors {
                self.anchors.remove(0);
            }
        }

        // 2. Update all active anchors
        for anchor in &mut self.anchors {
            anchor.update(c);
        }

        // 3. Emit the requested slot's value
        //    Slot indexing: 0 = newest anchor (index anchors.len()-1), N = oldest
        //    This keeps "slot 0 = current/newest" semantic stable even as anchors roll.
        if self.slot >= self.anchors.len() {
            return None; // slot not yet populated
        }
        let reverse_idx = self.anchors.len() - 1 - self.slot;
        let anchor = &self.anchors[reverse_idx];

        let value = match self.field.as_str() {
            "is_high" => if anchor.is_high { 1.0 } else { 0.0 },
            _ => anchor.current_vwap, // "price" or anything else
        };

        if value.is_finite() {
            Some((c.ts_ms, value))
        } else {
            None
        }
    }
}

// ── Shared multi-slot anchored VWAP (single zigzag, all slots) ────────

/// Multi-slot anchored VWAP — runs ONE zigzag and updates all anchor slots.
/// Replaces 12 separate AnchoredVwap indicator instances in strategies that
/// need all 6 slots simultaneously (e.g. CCTR).
pub struct SharedAnchoredVwap {
    zigzag: MiniZigZag,
    max_anchors: usize,
    anchors: Vec<AnchorAccum>,
}

impl SharedAnchoredVwap {
    pub fn new(dev: f64, depth: usize, max_anchors: usize) -> Self {
        Self {
            zigzag: MiniZigZag::new(dev, depth),
            max_anchors: max_anchors.max(1),
            anchors: Vec::with_capacity(max_anchors + 1),
        }
    }

    /// Feed one candle: advance zigzag, update all anchor accumulators.
    pub fn update(&mut self, c: &CandleView) {
        if let Some(pivot) = self.zigzag.push(c.ts_ms, c.high, c.low) {
            self.anchors.push(AnchorAccum::new(pivot.is_high));
            while self.anchors.len() > self.max_anchors {
                self.anchors.remove(0);
            }
        }
        for anchor in &mut self.anchors {
            anchor.update(c);
        }
    }

    /// Current VWAP price for slot N (0 = newest anchor). None if not populated yet.
    pub fn price(&self, slot: usize) -> Option<f64> {
        if slot >= self.anchors.len() { return None; }
        let idx = self.anchors.len() - 1 - slot;
        let v = self.anchors[idx].current_vwap;
        if v.is_finite() && v > 0.0 { Some(v) } else { None }
    }

    /// Whether slot N's anchor was a swing high.
    pub fn is_high(&self, slot: usize) -> Option<bool> {
        if slot >= self.anchors.len() { return None; }
        let idx = self.anchors.len() - 1 - slot;
        Some(self.anchors[idx].is_high)
    }
}

// ── Spec + Registry ────────────────────────────────────────────────────

fn def_zigzag_dev() -> f64 { 1.0 }
fn def_zigzag_depth() -> usize { 10 }
fn def_max_anchors() -> usize { 6 }
fn def_slot() -> usize { 0 }
fn def_field() -> String { "price".to_string() }

crate::define_series! {
    /// Anchored VWAP — VWAP anchored at confirmed zigzag pivots.
    /// Emits the current price (or is_high flag) of one anchor slot per instance.
    /// Run multiple instances with different `slot` values to get all active anchors.
    name = "anchored_vwap",
    display = "Anchored VWAP",
    struct AnchoredVwap,
    params AnchoredVwapParams {
        #[serde(default = "def_zigzag_dev")]
        pub zigzag_dev: f64,
        #[serde(default = "def_zigzag_depth")]
        pub zigzag_depth: usize,
        #[serde(default = "def_max_anchors")]
        pub max_anchors: usize,
        /// Which anchor to emit: 0 = newest, max_anchors-1 = oldest
        #[serde(default = "def_slot")]
        pub slot: usize,
        /// Field to emit: "price" (current VWAP) or "is_high" (1.0/0.0)
        #[serde(default = "def_field")]
        pub field: String,
        #[serde(default)]
        pub interval: Option<String>,
    },
    ctor = |p| Ok(Box::new(crate::anchored_vwap::AnchoredVwap::from_params(p))),
    role = "ma",
    pane = "overlay",
    plot = { line_width: 1.5, color: "#FF5252" }
}