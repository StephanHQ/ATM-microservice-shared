/// Native Nautilus `Indicator` wrappers for series (single-value-per-bar) indicators.
///
/// Each wrapper:
/// - Calls `inner.update()` in `handle_bar()` and caches the emitted value
/// - `value()` returns the latest cached output
/// - `has_inputs()` / `initialized()` track bar count vs warmup threshold
/// - `reset()` rebuilds the inner indicator with the original construction params
use nautilus_indicators::indicator::Indicator as NautilusIndicator;
use nautilus_model::data::bar::Bar;
use nautilus_model::data::{QuoteTick, TradeTick};
use serde_json::Value as JsonValue;

use indicators_core::acr::Acr;
use indicators_core::anchored_vwap::AnchoredVwap;
use indicators_core::cvd::Cvd;
use indicators_core::ema::Ema;
use indicators_core::indicator::Indicator as CoreIndicator;
use indicators_core::obv::Obv;
use indicators_core::open_interest::OpenInterest;
use indicators_core::prev_day_levels::PrevDayLevels;
use indicators_core::rsi::Rsi;
use indicators_core::sma::Sma;
use indicators_core::volume::Volume;
use indicators_core::vwap::Vwap;

use crate::actors::indicator::bar_to_candle_view;

// ── EMA ───────────────────────────────────────────────────────────────────────
pub struct NautilusEma {
    inner: Ema,
    period: usize,
    last_value: Option<f64>,
    bars_seen: usize,
}

impl NautilusEma {
    pub fn new(period: usize) -> Self {
        Self { inner: Ema::new(period), period, last_value: None, bars_seen: 0 }
    }
    pub fn value(&self) -> Option<f64> { self.last_value }
}

impl NautilusIndicator for NautilusEma {
    fn name(&self) -> String { "NautilusEma".to_string() }
    fn has_inputs(&self) -> bool { self.bars_seen > 0 }
    fn initialized(&self) -> bool { self.bars_seen > self.inner.warmup_bars() }
    fn reset(&mut self) {
        self.inner = Ema::new(self.period);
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

// ── SMA ───────────────────────────────────────────────────────────────────────
pub struct NautilusSma {
    inner: Sma,
    period: usize,
    last_value: Option<f64>,
    bars_seen: usize,
}

impl NautilusSma {
    pub fn new(period: usize) -> Self {
        Self { inner: Sma::new(period), period, last_value: None, bars_seen: 0 }
    }
    pub fn value(&self) -> Option<f64> { self.last_value }
}

impl NautilusIndicator for NautilusSma {
    fn name(&self) -> String { "NautilusSma".to_string() }
    fn has_inputs(&self) -> bool { self.bars_seen > 0 }
    fn initialized(&self) -> bool { self.bars_seen > self.inner.warmup_bars() }
    fn reset(&mut self) {
        self.inner = Sma::new(self.period);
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

// ── RSI ───────────────────────────────────────────────────────────────────────
pub struct NautilusRsi {
    inner: Rsi,
    period: usize,
    last_value: Option<f64>,
    bars_seen: usize,
}

impl NautilusRsi {
    pub fn new(period: usize) -> Self {
        Self { inner: Rsi::new(period), period, last_value: None, bars_seen: 0 }
    }
    pub fn value(&self) -> Option<f64> { self.last_value }
}

impl NautilusIndicator for NautilusRsi {
    fn name(&self) -> String { "NautilusRsi".to_string() }
    fn has_inputs(&self) -> bool { self.bars_seen > 0 }
    fn initialized(&self) -> bool { self.bars_seen > self.inner.warmup_bars() }
    fn reset(&mut self) {
        self.inner = Rsi::new(self.period);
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

// ── ACR ───────────────────────────────────────────────────────────────────────
pub struct NautilusAcr {
    inner: Acr,
    period: usize,
    last_value: Option<f64>,
    bars_seen: usize,
}

impl NautilusAcr {
    pub fn new(period: usize) -> Self {
        Self { inner: Acr::new(period), period, last_value: None, bars_seen: 0 }
    }
    pub fn value(&self) -> Option<f64> { self.last_value }
}

impl NautilusIndicator for NautilusAcr {
    fn name(&self) -> String { "NautilusAcr".to_string() }
    fn has_inputs(&self) -> bool { self.bars_seen > 0 }
    fn initialized(&self) -> bool { self.bars_seen > self.inner.warmup_bars() }
    fn reset(&mut self) {
        self.inner = Acr::new(self.period);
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

// ── VWAP ──────────────────────────────────────────────────────────────────────
pub struct NautilusVwap {
    inner: Vwap,
    last_value: Option<f64>,
    bars_seen: usize,
}

impl NautilusVwap {
    pub fn new() -> Self {
        Self { inner: Vwap::new(), last_value: None, bars_seen: 0 }
    }
    pub fn value(&self) -> Option<f64> { self.last_value }
}

impl NautilusIndicator for NautilusVwap {
    fn name(&self) -> String { "NautilusVwap".to_string() }
    fn has_inputs(&self) -> bool { self.bars_seen > 0 }
    fn initialized(&self) -> bool { self.bars_seen > self.inner.warmup_bars() }
    fn reset(&mut self) {
        self.inner = Vwap::new();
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

// ── OBV ───────────────────────────────────────────────────────────────────────
pub struct NautilusObv {
    inner: Obv,
    last_value: Option<f64>,
    bars_seen: usize,
}

impl NautilusObv {
    pub fn new() -> Self {
        Self { inner: Obv::new(), last_value: None, bars_seen: 0 }
    }
    pub fn value(&self) -> Option<f64> { self.last_value }
}

impl NautilusIndicator for NautilusObv {
    fn name(&self) -> String { "NautilusObv".to_string() }
    fn has_inputs(&self) -> bool { self.bars_seen > 0 }
    fn initialized(&self) -> bool { self.bars_seen > self.inner.warmup_bars() }
    fn reset(&mut self) {
        self.inner = Obv::new();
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

// ── CVD ───────────────────────────────────────────────────────────────────────
pub struct NautilusCvd {
    inner: Cvd,
    last_value: Option<f64>,
    bars_seen: usize,
}

impl NautilusCvd {
    pub fn new() -> Self {
        Self { inner: Cvd::new(), last_value: None, bars_seen: 0 }
    }
    pub fn value(&self) -> Option<f64> { self.last_value }
}

impl NautilusIndicator for NautilusCvd {
    fn name(&self) -> String { "NautilusCvd".to_string() }
    fn has_inputs(&self) -> bool { self.bars_seen > 0 }
    fn initialized(&self) -> bool { self.bars_seen > self.inner.warmup_bars() }
    fn reset(&mut self) {
        self.inner = Cvd::new();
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

// ── Volume ────────────────────────────────────────────────────────────────────
pub struct NautilusVolume {
    inner: Volume,
    last_value: Option<f64>,
    bars_seen: usize,
}

impl NautilusVolume {
    pub fn new() -> Self {
        Self { inner: Volume::new(), last_value: None, bars_seen: 0 }
    }
    pub fn value(&self) -> Option<f64> { self.last_value }
}

impl NautilusIndicator for NautilusVolume {
    fn name(&self) -> String { "NautilusVolume".to_string() }
    fn has_inputs(&self) -> bool { self.bars_seen > 0 }
    fn initialized(&self) -> bool { self.bars_seen > self.inner.warmup_bars() }
    fn reset(&mut self) {
        self.inner = Volume::new();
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

// ── Open Interest ─────────────────────────────────────────────────────────────
pub struct NautilusOpenInterest {
    inner: OpenInterest,
    last_value: Option<f64>,
    bars_seen: usize,
}

impl NautilusOpenInterest {
    pub fn new() -> Self {
        Self { inner: OpenInterest::new(), last_value: None, bars_seen: 0 }
    }
    pub fn value(&self) -> Option<f64> { self.last_value }
}

impl NautilusIndicator for NautilusOpenInterest {
    fn name(&self) -> String { "NautilusOpenInterest".to_string() }
    fn has_inputs(&self) -> bool { self.bars_seen > 0 }
    fn initialized(&self) -> bool { self.bars_seen > self.inner.warmup_bars() }
    fn reset(&mut self) {
        self.inner = OpenInterest::new();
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

// ── PrevDayLevels ─────────────────────────────────────────────────────────────
pub struct NautilusPrevDayLevels {
    inner: PrevDayLevels,
    field: String,
    last_value: Option<f64>,
    bars_seen: usize,
}

impl NautilusPrevDayLevels {
    pub fn new(field: &str) -> Self {
        Self {
            inner: PrevDayLevels::new(field),
            field: field.to_string(),
            last_value: None,
            bars_seen: 0,
        }
    }
    pub fn value(&self) -> Option<f64> { self.last_value }
}

impl NautilusIndicator for NautilusPrevDayLevels {
    fn name(&self) -> String { format!("NautilusPrevDayLevels({})", self.field) }
    fn has_inputs(&self) -> bool { self.bars_seen > 0 }
    fn initialized(&self) -> bool { self.bars_seen > self.inner.warmup_bars() }
    fn reset(&mut self) {
        self.inner = PrevDayLevels::new(&self.field);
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

// ── AnchoredVwap ──────────────────────────────────────────────────────────────
/// Stores construction params as JSON so `from_params()` can be reused on reset.
pub struct NautilusAnchoredVwap {
    inner: AnchoredVwap,
    params: JsonValue,
    last_value: Option<f64>,
    bars_seen: usize,
}

impl NautilusAnchoredVwap {
    pub fn from_params(params: JsonValue) -> Self {
        Self {
            inner: AnchoredVwap::from_params(&params),
            params,
            last_value: None,
            bars_seen: 0,
        }
    }
    pub fn value(&self) -> Option<f64> { self.last_value }
}

impl NautilusIndicator for NautilusAnchoredVwap {
    fn name(&self) -> String { "NautilusAnchoredVwap".to_string() }
    fn has_inputs(&self) -> bool { self.bars_seen > 0 }
    fn initialized(&self) -> bool { self.bars_seen > self.inner.warmup_bars() }
    fn reset(&mut self) {
        self.inner = AnchoredVwap::from_params(&self.params);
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
