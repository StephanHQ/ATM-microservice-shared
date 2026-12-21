/// Native Nautilus `Indicator` wrappers for pivot (multi-event-per-bar) indicators.
///
/// Pivot indicators emit `Vec<PivotEmission>` per bar. Each wrapper buffers the latest
/// emissions and exposes them via `take_pivots()` — call this after each `on_bar()`.
/// `FibLevels` is also included here as it uses an internal mini-zigzag.
use nautilus_indicators::indicator::Indicator as NautilusIndicator;
use nautilus_model::data::bar::Bar;
use nautilus_model::data::{QuoteTick, TradeTick};

use indicators_core::fib_levels::FibLevels;
use indicators_core::indicator::{Indicator as CoreIndicator, PivotEmission, PivotIndicator as CorePivotIndicator};
use indicators_core::zigzag::ZigZag;
use indicators_core::zigzag_range::ZigZagRange;

use crate::actors::indicator::bar_to_candle_view;

// ── ZigZag ────────────────────────────────────────────────────────────────────
pub struct NautilusZigZag {
    inner: ZigZag,
    dev: f64,
    depth: usize,
    allow_on_one_bar: bool,
    pending: Vec<PivotEmission>,
    bars_seen: usize,
}

impl NautilusZigZag {
    pub fn new(dev: f64, depth: usize, allow_on_one_bar: bool) -> Self {
        Self {
            inner: ZigZag::new(dev, depth, allow_on_one_bar),
            dev,
            depth,
            allow_on_one_bar,
            pending: Vec::new(),
            bars_seen: 0,
        }
    }

    /// Drain the pivot emissions accumulated since the last call.
    pub fn take_pivots(&mut self) -> Vec<PivotEmission> {
        std::mem::take(&mut self.pending)
    }
}

impl NautilusIndicator for NautilusZigZag {
    fn name(&self) -> String { "NautilusZigZag".to_string() }
    fn has_inputs(&self) -> bool { self.bars_seen > 0 }
    fn initialized(&self) -> bool { self.bars_seen > self.inner.warmup_bars() }
    fn reset(&mut self) {
        self.inner = ZigZag::new(self.dev, self.depth, self.allow_on_one_bar);
        self.pending.clear();
        self.bars_seen = 0;
    }
    fn handle_bar(&mut self, bar: &Bar) {
        let cv = bar_to_candle_view(bar);
        let mut new_pivots = self.inner.update(&cv);
        self.pending.append(&mut new_pivots);
        self.bars_seen += 1;
    }
    fn handle_quote(&mut self, _: &QuoteTick) {}
    fn handle_trade(&mut self, _: &TradeTick) {}
}

// ── ZigZagRange ───────────────────────────────────────────────────────────────
pub struct NautilusZigZagRange {
    inner: ZigZagRange,
    dev: f64,
    depth: usize,
    allow_on_one_bar: bool,
    pending: Vec<PivotEmission>,
    bars_seen: usize,
}

impl NautilusZigZagRange {
    pub fn new(dev: f64, depth: usize, allow_on_one_bar: bool) -> Self {
        Self {
            inner: ZigZagRange::new(dev, depth, allow_on_one_bar),
            dev,
            depth,
            allow_on_one_bar,
            pending: Vec::new(),
            bars_seen: 0,
        }
    }

    pub fn take_pivots(&mut self) -> Vec<PivotEmission> {
        std::mem::take(&mut self.pending)
    }
}

impl NautilusIndicator for NautilusZigZagRange {
    fn name(&self) -> String { "NautilusZigZagRange".to_string() }
    fn has_inputs(&self) -> bool { self.bars_seen > 0 }
    fn initialized(&self) -> bool { self.bars_seen > self.inner.warmup_bars() }
    fn reset(&mut self) {
        self.inner = ZigZagRange::new(self.dev, self.depth, self.allow_on_one_bar);
        self.pending.clear();
        self.bars_seen = 0;
    }
    fn handle_bar(&mut self, bar: &Bar) {
        let cv = bar_to_candle_view(bar);
        let mut new_pivots = self.inner.update(&cv);
        self.pending.append(&mut new_pivots);
        self.bars_seen += 1;
    }
    fn handle_quote(&mut self, _: &QuoteTick) {}
    fn handle_trade(&mut self, _: &TradeTick) {}
}

// ── FibLevels ─────────────────────────────────────────────────────────────────
/// FibLevels uses an internal mini-zigzag but emits a single f64 series value
/// (retracement price). Wrapped here alongside pivot indicators for thematic grouping.
pub struct NautilusFibLevels {
    inner: FibLevels,
    level: f64,
    depth: usize,
    last_value: Option<f64>,
    bars_seen: usize,
}

impl NautilusFibLevels {
    pub fn new(level: f64, depth: usize) -> Self {
        Self {
            inner: FibLevels::new(level, 1.0, depth),
            level,
            depth,
            last_value: None,
            bars_seen: 0,
        }
    }

    pub fn value(&self) -> Option<f64> { self.last_value }
}

impl NautilusIndicator for NautilusFibLevels {
    fn name(&self) -> String { format!("NautilusFibLevels({:.3})", self.level) }
    fn has_inputs(&self) -> bool { self.bars_seen > 0 }
    fn initialized(&self) -> bool { self.bars_seen > self.inner.warmup_bars() }
    fn reset(&mut self) {
        self.inner = FibLevels::new(self.level, 1.0, self.depth);
        self.last_value = None;
        self.bars_seen = 0;
    }
    fn handle_bar(&mut self, bar: &Bar) {
        let cv = bar_to_candle_view(bar);
        if let Some((_, v)) = self.inner.update(&cv) { self.last_value = Some(v); }
        self.bars_seen += 1;
    }
    fn handle_quote(&mut self, _: &QuoteTick) {}
    fn handle_trade(&mut self, _: &TradeTick) {}
}
