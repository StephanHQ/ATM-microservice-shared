// shared/indicators_core/src/divergence.rs
//
// Price vs Order-Flow divergence detection.
// Compares ZigZag pivots on price against a secondary series
// (CVD, OBV, Delta, Volume, or OI) to find bullish/bearish divergences.
//
// Auto-discovered by build.rs and registered via inventory::submit!

use crate::candle_view::CandleView;
use crate::indicator::{PivotEmission, PivotIndicator, PivotIndicatorFactory};
use serde_json::Value;
use trading_specs::OutputSpec;
use std::collections::VecDeque;

// ── Source field selection ──────────────────────────────────────────────

#[derive(Clone, Copy, Debug)]
enum SourceField {
    Cvd,
    Obv,
    Delta,
    Volume,
    OpenInterest,
}

impl SourceField {
    fn parse(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "cvd" | "cum_delta" => Some(Self::Cvd),
            "obv" => Some(Self::Obv),
            "delta" => Some(Self::Delta),
            "volume" | "vol" => Some(Self::Volume),
            "oi" | "open_interest" => Some(Self::OpenInterest),
            _ => None,
        }
    }

    fn extract(self, c: &CandleView, cum_fallback: &mut f64) -> f64 {
        match self {
            Self::Cvd => {
                if let Some(v) = c.cvd {
                    return v;
                }
                // Fallback: approximate cumulative delta from candle direction
                let d = if c.close > c.open { c.volume }
                        else if c.close < c.open { -c.volume }
                        else { 0.0 };
                *cum_fallback += d;
                *cum_fallback
            }
            Self::Obv => {
                if let Some(v) = c.obv { return v; }
                // Fallback: use cumulative volume signed by direction
                let d = if c.close > c.open { c.volume }
                        else if c.close < c.open { -c.volume }
                        else { 0.0 };
                *cum_fallback += d;
                *cum_fallback
            }
            Self::Delta => {
                if let Some(v) = c.delta { return v; }
                if c.close > c.open { c.volume }
                else if c.close < c.open { -c.volume }
                else { 0.0 }
            }
            Self::Volume => c.volume,
            Self::OpenInterest => c.open_interest.unwrap_or(0.0),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Cvd => "CVD",
            Self::Obv => "OBV",
            Self::Delta => "Delta",
            Self::Volume => "Vol",
            Self::OpenInterest => "OI",
        }
    }
}

// ── Minimal ZigZag for internal pivot tracking ─────────────────────────

#[derive(Clone, Debug)]
struct MiniPivot {
    idx: usize,
    ts_ms: i64,
    value: f64,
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

    /// Feed candle-style data (separate high/low) for price zigzag.
    fn push_candle(&mut self, ts_ms: i64, high: f64, low: f64) -> Option<MiniPivot> {
        self.highs.push(high);
        self.lows.push(low);
        self.times.push(ts_ms);
        self.try_confirm()
    }

    /// Feed scalar data (same value for high and low) for secondary zigzag.
    fn push_scalar(&mut self, ts_ms: i64, value: f64) -> Option<MiniPivot> {
        self.highs.push(value);
        self.lows.push(value);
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

        // Return the newly confirmed (second-to-last) pivot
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
                let better = if is_high { price > last.value } else { price < last.value };
                if better {
                    last.idx = k; last.ts_ms = ts; last.value = price;
                }
                return (better, false);
            } else {
                let dev = Self::dev_pct(last.value, price);
                let ok = (!last.is_high && dev >= self.dev_threshold)
                    || (last.is_high && dev <= -self.dev_threshold);
                if ok {
                    self.pivots.push(MiniPivot { idx: k, ts_ms: ts, value: price, is_high });
                    return (true, true);
                }
                return (false, false);
            }
        }
        self.pivots.push(MiniPivot { idx: k, ts_ms: ts, value: price, is_high });
        (true, true)
    }
}

// ── Divergence emission ────────────────────────────────────────────────

#[derive(Clone, Debug, serde::Serialize, schemars::JsonSchema)]
pub struct DivergenceEmission {
    pub ts_ms: i64,
    pub price: f64,
    pub is_high: bool,
    pub pivot_kind: String,
    pub label: String,
}

impl OutputSpec for DivergenceEmission {
    const NAME: &'static str = "divergence_emission";
}

// ── Main Divergence indicator ──────────────────────────────────────────

pub struct Divergence {
    source_field: SourceField,
    price_zz: MiniZigZag,
    sec_zz: MiniZigZag,

    // Confirmed highs/lows from each series (sliding window)
    price_highs: VecDeque<(i64, f64)>,
    price_lows: VecDeque<(i64, f64)>,
    sec_highs: VecDeque<(i64, f64)>,
    sec_lows: VecDeque<(i64, f64)>,

    // Running cumulative for CVD/OBV fallback when pre-computed not available
    cum_secondary: f64,

    // Dedup: last emitted pivot count per type
    last_bear_count: usize,
    last_bull_count: usize,

    max_track: usize,
}

impl Divergence {
    pub fn new(params: &Value) -> Self {
        let dev = params.get("dev").and_then(|v| v.as_f64()).unwrap_or(1.0);
        let depth = params.get("depth").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
        let sec_dev = params.get("secondary_dev").and_then(|v| v.as_f64()).unwrap_or(dev);
        let source_str = params.get("source").and_then(|v| v.as_str()).unwrap_or("cvd");
        let source_field = SourceField::parse(source_str).unwrap_or(SourceField::Cvd);

        Self {
            source_field,
            price_zz: MiniZigZag::new(dev, depth),
            sec_zz: MiniZigZag::new(sec_dev, depth),
            price_highs: VecDeque::with_capacity(16),
            price_lows: VecDeque::with_capacity(16),
            sec_highs: VecDeque::with_capacity(16),
            sec_lows: VecDeque::with_capacity(16),
            cum_secondary: 0.0,
            last_bear_count: 0,
            last_bull_count: 0,
            max_track: 10,
        }
    }

    fn push_capped(dq: &mut VecDeque<(i64, f64)>, val: (i64, f64), cap: usize) {
        dq.push_back(val);
        while dq.len() > cap { dq.pop_front(); }
    }
}

impl PivotIndicator for Divergence {
    fn name(&self) -> &'static str { "divergence" }
    fn warmup_bars(&self) -> usize { self.price_zz.d * 4 }

    fn update(&mut self, c: &CandleView) -> Vec<PivotEmission> {
        let mut emissions = Vec::new();

        // 1. Get secondary value (uses pre-computed when available, falls back to approx)
        let sec_val = self.source_field.extract(c, &mut self.cum_secondary);

        // 2. Update both zigzags
        let price_pivot = self.price_zz.push_candle(c.ts_ms, c.high, c.low);
        let sec_pivot = self.sec_zz.push_scalar(c.ts_ms, sec_val);

        // 3. Store confirmed pivots in sliding windows
        if let Some(pp) = &price_pivot {
            if pp.is_high {
                Self::push_capped(&mut self.price_highs, (pp.ts_ms, pp.value), self.max_track);
            } else {
                Self::push_capped(&mut self.price_lows, (pp.ts_ms, pp.value), self.max_track);
            }
        }
        if let Some(sp) = &sec_pivot {
            if sp.is_high {
                Self::push_capped(&mut self.sec_highs, (sp.ts_ms, sp.value), self.max_track);
            } else {
                Self::push_capped(&mut self.sec_lows, (sp.ts_ms, sp.value), self.max_track);
            }
        }

        let src_label = self.source_field.label();

        // 4. Check BEARISH divergence: price higher-high, secondary lower-high
        if self.price_highs.len() >= 2 && self.sec_highs.len() >= 2 {
            let ph_len = self.price_highs.len();
            let sh_len = self.sec_highs.len();
            let (prev_ph_ts, prev_ph) = self.price_highs[ph_len - 2];
            let (curr_ph_ts, curr_ph) = self.price_highs[ph_len - 1];
            let (_, prev_sh) = self.sec_highs[sh_len - 2];
            let (_, curr_sh) = self.sec_highs[sh_len - 1];

            let price_higher_high = curr_ph > prev_ph;
            let sec_lower_high = curr_sh < prev_sh;

            if price_higher_high && sec_lower_high && ph_len > self.last_bear_count {
                self.last_bear_count = ph_len;
                emissions.push(PivotEmission {
                    ts_ms: curr_ph_ts,
                    price: curr_ph,
                    is_high: true,
                    pivot_kind: format!("bear_div_{}", src_label.to_lowercase()),
                    cum_volume: 0.0,
                    label: format!("Bear Div ({})", src_label),
                    range_top_ts_ms: Some(prev_ph_ts),
                    range_top_price: Some(prev_ph),
                    range_bottom_ts_ms: None,
                    range_bottom_price: None,
                });
            }
        }

        // 5. Check BULLISH divergence: price lower-low, secondary higher-low
        if self.price_lows.len() >= 2 && self.sec_lows.len() >= 2 {
            let pl_len = self.price_lows.len();
            let sl_len = self.sec_lows.len();
            let (prev_pl_ts, prev_pl) = self.price_lows[pl_len - 2];
            let (curr_pl_ts, curr_pl) = self.price_lows[pl_len - 1];
            let (_, prev_sl) = self.sec_lows[sl_len - 2];
            let (_, curr_sl) = self.sec_lows[sl_len - 1];

            let price_lower_low = curr_pl < prev_pl;
            let sec_higher_low = curr_sl > prev_sl;

            if price_lower_low && sec_higher_low && pl_len > self.last_bull_count {
                self.last_bull_count = pl_len;
                emissions.push(PivotEmission {
                    ts_ms: curr_pl_ts,
                    price: curr_pl,
                    is_high: false,
                    pivot_kind: format!("bull_div_{}", src_label.to_lowercase()),
                    cum_volume: 0.0,
                    label: format!("Bull Div ({})", src_label),
                    range_top_ts_ms: None,
                    range_top_price: None,
                    range_bottom_ts_ms: Some(prev_pl_ts),
                    range_bottom_price: Some(prev_pl),
                });
            }
        }

        emissions
    }
}

// ── Factory registration ───────────────────────────────────────────────

inventory::submit! {
    PivotIndicatorFactory {
        id: "divergence",
        ctor: |params| Ok(Box::new(Divergence::new(params)))
    }
}

// ── Spec + UI + catalog registration ───────────────────────────────────

fn def_dev() -> f64 { 1.0 }
fn def_depth() -> usize { 10 }
fn def_source() -> String { "cvd".to_string() }

trading_specs::events_indicator! {
    /// Price vs Order-Flow divergence detection.
    /// Compares ZigZag pivots on price against a secondary series
    /// (CVD, OBV, Delta, Volume, or OI) to find bullish/bearish divergences.
    name = "divergence",
    display = "Divergence",
    struct Divergence,
    output DivergenceEmission,
    params DivergenceParams {
        /// Secondary series: "cvd", "obv", "delta", "volume", "oi"
        #[serde(default = "def_source")]
        pub source: String,
        /// ZigZag deviation threshold (%) for price pivots
        #[serde(default = "def_dev")]
        pub dev: f64,
        /// ZigZag depth (min bars between pivots)
        #[serde(default = "def_depth")]
        pub depth: usize,
        /// Optional separate deviation for secondary series (defaults to same as dev)
        #[serde(default)]
        pub secondary_dev: Option<f64>,
        /// Candle interval (None = inherit from strategy)
        #[serde(default)]
        pub interval: Option<String>,
    },
    role = "events",
    pane = "overlay",
    fields [
        ("ts_ms", "i64"),
        ("price", "f64"),
        ("is_high", "bool"),
        ("pivot_kind", "string"),
        ("label", "string")
    ],
    lines = [
        {
            name: "bearish",
            line_type: "scatter",
            line_style: "solid",
            line_width: 3.0,
            default_visible: true,
            color: "#FF5252",
            pivot_kinds: ["bear_div_cvd", "bear_div_obv", "bear_div_delta", "bear_div_vol", "bear_div_oi"],
        },
        {
            name: "bullish",
            line_type: "scatter",
            line_style: "solid",
            line_width: 3.0,
            default_visible: true,
            color: "#69F0AE",
            pivot_kinds: ["bull_div_cvd", "bull_div_obv", "bull_div_delta", "bull_div_vol", "bull_div_oi"],
        }
    ]
}