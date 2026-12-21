// EMA — Exponential Moving Average
use crate::candle_view::CandleView;
use crate::indicator::Indicator;

pub struct Ema {
    period: usize,
    alpha: f64,
    seeded: bool,
    seen: usize,
    ema: f64,
}

impl Ema {
    pub fn new(period: usize) -> Self {
        Self {
            period,
            alpha: 2.0 / (period as f64 + 1.0),
            seeded: false,
            seen: 0,
            ema: 0.0,
        }
    }

    pub fn value(&self) -> Option<f64> {
        if self.seen > 0 { Some(self.ema) } else { None }
    }

    #[inline]
    pub fn period(&self) -> usize { self.period }
}

impl Indicator for Ema {
    fn name(&self) -> &'static str { "ema" }
    fn warmup_bars(&self) -> usize { self.period.saturating_sub(1) }

    fn update(&mut self, c: &CandleView) -> Option<(i64, f64)> {
        let p = c.close;
        if !self.seeded {
            self.ema = p;
            self.seeded = true;
            self.seen = 1;
        } else {
            self.ema = self.alpha * p + (1.0 - self.alpha) * self.ema;
            self.seen += 1;
        }
        (self.seen > self.warmup_bars()).then_some((c.ts_ms, self.ema))
    }
}

// ---- Params + Spec + UI + Registry ---------------------------------

fn def_period() -> usize { 20 }

crate::define_series! {
    /// EMA configuration
    name = "ema",
    display = "EMA",
    struct Ema,
    params EmaParams {
        #[serde(default = "def_period")]
        #[schemars(range(min = 1))]
        pub period: usize,
        #[serde(default)]
        pub interval: Option<String>,
    },
    ctor = |params| {
        let p = params.get("period").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
        Ok(Box::new(crate::ema::Ema::new(p)))
    },
    role = "ma",
    pane = "overlay",
}