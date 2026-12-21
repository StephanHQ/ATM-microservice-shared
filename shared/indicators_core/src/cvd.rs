// shared/indicators_core/src/cvd.rs
use crate::candle_view::CandleView;
use crate::indicator::Indicator;

pub struct Cvd {
    cum_delta: f64,
}

impl Cvd {
    pub fn new() -> Self { Self { cum_delta: 0.0 } }
}

impl Indicator for Cvd {
    fn name(&self) -> &'static str { "cvd" }
    fn warmup_bars(&self) -> usize { 0 }
    
    fn update(&mut self, c: &CandleView) -> Option<(i64, f64)> {
        // Prefer pre-computed tick-level CVD when available
        if let Some(cvd) = c.cvd {
            return Some((c.ts_ms, cvd));
        }

        // Fallback: approximate from candle direction
        let delta = if c.close > c.open {
            c.volume
        } else if c.close < c.open {
            -c.volume
        } else {
            0.0
        };

        self.cum_delta += delta;
        Some((c.ts_ms, self.cum_delta))
    }
}

crate::define_series! {
    /// Cumulative Volume Delta (CVD) configuration
    name = "cvd",
    display = "CVD",
    struct Cvd,
    params CvdParams {
        #[serde(default)]
        pub interval: Option<String>,
    },
    ctor = |_| Ok(Box::new(crate::cvd::Cvd::new())),
    role = "volume",
    pane = "separate",
    is_computational = false,
    plot = { line_width: 2.0, color: "#00BCD4" }
}
