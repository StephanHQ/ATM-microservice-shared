// shared/indicators_core/src/obv.rs
use crate::candle_view::CandleView;
use crate::indicator::Indicator;

pub struct Obv {
    prev_close: f64,
    current_obv: f64,
    initialized: bool,
}

impl Obv {
    pub fn new() -> Self {
        Self { 
            prev_close: 0.0, 
            current_obv: 0.0, 
            initialized: false 
        }
    }
}

impl Indicator for Obv {
    fn name(&self) -> &'static str { "obv" }
    fn warmup_bars(&self) -> usize { 1 }
    
    fn update(&mut self, c: &CandleView) -> Option<(i64, f64)> {
        // Prefer pre-computed tick-level OBV when available
        if let Some(obv) = c.obv {
            self.prev_close = c.close;
            self.initialized = true;
            return Some((c.ts_ms, obv));
        }

        // Fallback: approximate from candle close-vs-prev-close
        if !self.initialized {
            self.prev_close = c.close;
            self.initialized = true;
            return Some((c.ts_ms, self.current_obv));
        }

        if c.close > self.prev_close {
            self.current_obv += c.volume;
        } else if c.close < self.prev_close {
            self.current_obv -= c.volume;
        }

        self.prev_close = c.close;
        Some((c.ts_ms, self.current_obv))
    }
}

crate::define_series! {
    /// On-Balance Volume (OBV) configuration
    name = "obv",
    display = "OBV",
    struct Obv,
    params ObvParams {
        #[serde(default)]
        pub interval: Option<String>,
    },
    ctor = |_| Ok(Box::new(crate::obv::Obv::new())),
    role = "volume",
    pane = "separate",
    is_computational = false,
    plot = { line_width: 2.0, color: "#9C27B0" }
}
