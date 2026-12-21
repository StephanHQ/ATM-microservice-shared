// shared/indicators_core/src/sma.rs
use crate::candle_view::CandleView;

pub struct Sma {
    period: usize,
    sum: f64,
    buf: Vec<f64>,
    idx: usize,
    filled: bool,
    seen: usize,
}

impl Sma {
    pub fn new(period: usize) -> Self {
        Self { period, sum: 0.0, buf: vec![0.0; period.max(1)], idx: 0, filled: false, seen: 0 }
    }
    pub fn value(&self) -> Option<f64> {
        if self.seen >= self.period { Some(self.sum / self.period as f64) } else { None }
    }
    #[inline] pub fn period(&self) -> usize { self.period }
}

impl crate::indicator::Indicator for Sma {
    fn name(&self) -> &'static str { "sma" }
    fn warmup_bars(&self) -> usize { self.period.saturating_sub(1) }

    fn update(&mut self, c: &CandleView) -> Option<(i64, f64)> {
        let old = if self.filled { self.buf[self.idx] } else { 0.0 };
        let p = c.close;

        self.sum += p - old;
        self.buf[self.idx] = p;
        self.idx = (self.idx + 1) % self.period;
        if self.idx == 0 && !self.filled { self.filled = true; }
        self.seen += 1;

        (self.seen >= self.period).then_some((c.ts_ms, self.sum / self.period as f64))
    }
}

// ---- Params + Spec + UI + Registry ----------------------------------------

fn def_period() -> usize { 20 }

crate::define_series! {
    /// SMA configuration
    name = "sma",
    display = "SMA",
    struct Sma,
    params SmaParams {
        #[serde(default = "def_period")]
        #[schemars(range(min = 1))]
        pub period: usize,
        #[serde(default)]
        pub interval: Option<String>,
    },
    ctor = |params| {
        let p = params.get("period").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
        Ok(Box::new(crate::sma::Sma::new(p)))
    },
    role = "ma",
    pane = "overlay",
}