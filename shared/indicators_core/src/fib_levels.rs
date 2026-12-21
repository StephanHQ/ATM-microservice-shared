// shared/indicators_core/src/fib_levels.rs
//! Fibonacci retracement level from the most recent swing high/low pair.
//! Internally runs a mini-zigzag to detect alternating pivots, then
//! outputs one selected fib retracement price as a continuous series.
//!
//! All param parsing lives here — the factory just calls `FibLevels::from_params(&json)`.

use crate::candle_view::CandleView;
use crate::indicator::Indicator;
use serde_json::Value as JsonValue;

pub struct FibLevels {
    level: f64,
    min_range_pct: f64,
    d: usize,

    highs: Vec<f64>,
    lows:  Vec<f64>,

    swing_high: f64,
    swing_low:  f64,

    last_was_high: Option<bool>,
    ready: bool,
}

impl FibLevels {
    /// Construct from raw JSON params. The factory calls only this.
    pub fn from_params(params: &JsonValue) -> Self {
        let level         = params.get("level").and_then(|v| v.as_f64()).unwrap_or(0.618);
        let depth         = params.get("depth").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
        let min_range_pct = params.get("min_range_pct").and_then(|v| v.as_f64()).unwrap_or(0.5);
        let d = (depth / 2).max(2);

        Self {
            level,
            min_range_pct,
            d,
            highs: Vec::new(),
            lows:  Vec::new(),
            swing_high: 0.0,
            swing_low:  0.0,
            last_was_high: None,
            ready: false,
        }
    }

    /// Kept for any existing call-sites that use positional args.
    pub fn new(level: f64, _dev: f64, depth: usize) -> Self {
        Self::from_params(&serde_json::json!({
            "level": level, "depth": depth
        }))
    }

    fn is_pivot_high(&self, k: usize) -> bool {
        if k < self.d || k + self.d >= self.highs.len() { return false; }
        let p = self.highs[k];
        for j in k.saturating_sub(self.d)..k {
            if self.highs[j] > p { return false; }
        }
        for j in (k + 1)..=(k + self.d) {
            if self.highs[j] >= p { return false; }
        }
        true
    }

    fn is_pivot_low(&self, k: usize) -> bool {
        if k < self.d || k + self.d >= self.lows.len() { return false; }
        let p = self.lows[k];
        for j in k.saturating_sub(self.d)..k {
            if self.lows[j] < p { return false; }
        }
        for j in (k + 1)..=(k + self.d) {
            if self.lows[j] <= p { return false; }
        }
        true
    }
}

impl Indicator for FibLevels {
    fn name(&self) -> &'static str { "fib_levels" }
    fn warmup_bars(&self) -> usize { self.d * 4 }

    fn update(&mut self, c: &CandleView) -> Option<(i64, f64)> {
        self.highs.push(c.high);
        self.lows.push(c.low);

        // Keep only the sliding window needed for pivot detection (3d+1 bars).
        // swing_high/swing_low are scalars so pruning the Vecs is always safe.
        let keep = 3 * self.d + 1;
        if self.highs.len() > keep {
            let remove = self.highs.len() - keep;
            self.highs.drain(..remove);
            self.lows.drain(..remove);
        }

        let n = self.highs.len();
        if n <= self.d * 2 { return None; }
        let k = n - 1 - self.d;

        if self.is_pivot_high(k) {
            let p = self.highs[k];
            match self.last_was_high {
                Some(true) => {
                    if p > self.swing_high { self.swing_high = p; }
                }
                _ => {
                    self.swing_high = p;
                    self.last_was_high = Some(true);
                    if self.swing_low > 0.0 { self.ready = true; }
                }
            }
        }

        if self.is_pivot_low(k) {
            let p = self.lows[k];
            match self.last_was_high {
                Some(false) => {
                    if p < self.swing_low { self.swing_low = p; }
                }
                _ => {
                    self.swing_low = p;
                    self.last_was_high = Some(false);
                    if self.swing_high > 0.0 { self.ready = true; }
                }
            }
        }

        if !self.ready || self.swing_high <= self.swing_low {
            return None;
        }

        let range = self.swing_high - self.swing_low;

        // Suppress when swing is too small relative to price.
        // On TR 44/26 for BTC, tiny $100–300 swings produce fib levels
        // inside every candle. Require the swing to be meaningful.
        let midpoint = (self.swing_high + self.swing_low) / 2.0;
        if midpoint > 0.0 {
            let range_pct = (range / midpoint) * 100.0;
            if range_pct < self.min_range_pct {
                return None;
            }
        }

        let fib_price = self.swing_high - self.level * range;
        Some((c.ts_ms, fib_price))
    }
}

// ── Spec + Registry ─────────────────────────────────────────────────────

fn def_level() -> f64   { 0.618 }
fn def_dev()   -> f64   { 1.0 }
fn def_depth() -> usize { 20 }
fn def_min_range_pct() -> f64 { 0.5 }

crate::define_series! {
    /// Fibonacci retracement from the most recent swing
    name = "fib_levels",
    display = "Fib Level",
    struct FibLevels,
    params FibLevelsParams {
        #[serde(default = "def_level")]
        pub level: f64,
        #[serde(default = "def_dev")]
        pub dev: f64,
        #[serde(default = "def_depth")]
        pub depth: usize,
        #[serde(default = "def_min_range_pct")]
        pub min_range_pct: f64,
        #[serde(default)]
        pub interval: Option<String>,
    },
    ctor = |p| Ok(Box::new(crate::fib_levels::FibLevels::from_params(p))),
    role = "ma",
    pane = "overlay",
    plot = { line_width: 1.0, color: "#9E9E9E" }
}
