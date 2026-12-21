// Wilder RSI
use crate::candle_view::CandleView;
use crate::indicator::Indicator;

pub struct Rsi {
    period: usize,
    seeded: bool,
    seen: usize,
    prev: f64,
    avg_gain: f64,
    avg_loss: f64,
}

impl Rsi {
    pub fn new(period: usize) -> Self {
        Self { period, seeded:false, seen:0, prev:f64::NAN, avg_gain:0.0, avg_loss:0.0 }
    }

    pub fn value(&self) -> Option<f64> {
        if !self.seeded { None } else {
            let rs = if self.avg_loss == 0.0 { f64::INFINITY } else { self.avg_gain / self.avg_loss };
            Some(100.0 - 100.0 / (1.0 + rs))
        }
    }

    #[inline]
    pub fn period(&self) -> usize { self.period }
}

impl Indicator for Rsi {
    fn name(&self) -> &'static str { "rsi" }
    fn warmup_bars(&self) -> usize { self.period }

    fn update(&mut self, c: &CandleView) -> Option<(i64, f64)> {
        let price = c.close;
        if self.prev.is_nan() {
            self.prev = price;
            return None;
        }

        let change = price - self.prev;
        self.prev = price;

        let (gain, loss) = (change.max(0.0), (-change).max(0.0));

        if !self.seeded {
            self.seen += 1;
            self.avg_gain += gain;
            self.avg_loss += loss;

            if self.seen == self.period {
                self.avg_gain /= self.period as f64;
                self.avg_loss /= self.period as f64;
                self.seeded = true;

                let rs = if self.avg_loss == 0.0 { f64::INFINITY } else { self.avg_gain / self.avg_loss };
                let rsi = 100.0 - 100.0 / (1.0 + rs);
                return Some((c.ts_ms, rsi));
            }
            return None;
        }

        // Wilder smoothing
        self.avg_gain = (self.avg_gain * (self.period as f64 - 1.0) + gain) / self.period as f64;
        self.avg_loss = (self.avg_loss * (self.period as f64 - 1.0) + loss) / self.period as f64;

        let rs = if self.avg_loss == 0.0 { f64::INFINITY } else { self.avg_gain / self.avg_loss };
        let rsi = 100.0 - 100.0 / (1.0 + rs);
        Some((c.ts_ms, rsi))
    }
}

// ---- Params + Spec + UI + Registry ----------------------------------------

fn def_period() -> usize { 14 }

crate::define_series! {
    /// RSI configuration (Wilder)
    name = "rsi",
    display = "RSI",
    struct Rsi,
    params RsiParams {
        #[serde(default = "def_period")]
        #[schemars(range(min = 1))]
        pub period: usize,
        #[serde(default)]
        pub interval: Option<String>,
    },
    ctor = |params| {
        let p = params.get("period").and_then(|v| v.as_u64()).unwrap_or(14) as usize;
        Ok(Box::new(crate::rsi::Rsi::new(p)))
    },
    role = "osc",
    pane = "separate",
    domain = [0.0, 100.0],
    plot = { line_width: 1.5, color: "#FFB74D" }
}
