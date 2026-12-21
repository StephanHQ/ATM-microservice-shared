// shared/indicators_core/src/acr.rs
//! Average Candle Range — rolling SMA of (high − low).
//! Used by CCTR for take-profit targeting:
//!   TP1 ≈ 1× ACR (~$100–150 on BTC 5m)
//!   TP2 ≈ 2× ACR (~$200–300 on BTC 10m)

use crate::candle_view::CandleView;
use crate::indicator::Indicator;

pub struct Acr {
    period: usize,
    buf: Vec<f64>,
    idx: usize,
    sum: f64,
    filled: bool,
    seen: usize,
}

impl Acr {
    pub fn new(period: usize) -> Self {
        let p = period.max(1);
        Self {
            period: p,
            buf: vec![0.0; p],
            idx: 0,
            sum: 0.0,
            filled: false,
            seen: 0,
        }
    }
}

impl Indicator for Acr {
    fn name(&self) -> &'static str { "acr" }
    fn warmup_bars(&self) -> usize { self.period.saturating_sub(1) }

    fn update(&mut self, c: &CandleView) -> Option<(i64, f64)> {
        let range = c.high - c.low;

        let old = if self.filled { self.buf[self.idx] } else { 0.0 };
        self.sum += range - old;
        self.buf[self.idx] = range;
        self.idx = (self.idx + 1) % self.period;
        if self.idx == 0 && !self.filled {
            self.filled = true;
        }
        self.seen += 1;

        if self.seen >= self.period {
            Some((c.ts_ms, self.sum / self.period as f64))
        } else {
            None
        }
    }
}

// ── Spec + Registry ─────────────────────────────────────────────────────

fn def_period() -> usize { 14 }

crate::define_series! {
    /// Average Candle Range (rolling mean of high − low)
    name = "acr",
    display = "ACR",
    struct Acr,
    params AcrParams {
        #[serde(default = "def_period")]
        #[schemars(range(min = 1))]
        pub period: usize,
        #[serde(default)]
        pub interval: Option<String>,
    },
    ctor = |params| {
        let p = params.get("period").and_then(|v| v.as_u64()).unwrap_or(14) as usize;
        Ok(Box::new(crate::acr::Acr::new(p)))
    },
    role = "osc",
    pane = "separate",
    plot = { line_width: 1.5, color: "#4CAF50" }
}