// shared/indicators_core/src/vwap.rs
//! Session VWAP — cumulative (typical_price × volume) / volume, resets at UTC midnight.

use crate::candle_view::CandleView;
use crate::indicator::Indicator;
use chrono::{DateTime, Datelike, Utc};

pub struct Vwap {
    cum_pv: f64,
    cum_vol: f64,
    current_day: i32,
}

impl Vwap {
    pub fn new() -> Self {
        Self { cum_pv: 0.0, cum_vol: 0.0, current_day: -1 }
    }
}

impl Indicator for Vwap {
    fn name(&self) -> &'static str { "vwap" }
    fn warmup_bars(&self) -> usize { 0 }

    fn update(&mut self, c: &CandleView) -> Option<(i64, f64)> {
        let dt = DateTime::<Utc>::from_timestamp_millis(c.ts_ms)?;
        let day_id = dt.ordinal() as i32 + dt.year() * 400;

        // Reset accumulator at new UTC day
        if day_id != self.current_day {
            self.cum_pv = 0.0;
            self.cum_vol = 0.0;
            self.current_day = day_id;
        }

        let typical = (c.high + c.low + c.close) / 3.0;
        self.cum_pv += typical * c.volume;
        self.cum_vol += c.volume;

        let vwap = if self.cum_vol > 0.0 {
            self.cum_pv / self.cum_vol
        } else {
            c.close
        };

        Some((c.ts_ms, vwap))
    }
}

crate::define_series! {
    /// Session VWAP — resets at UTC midnight
    name = "vwap",
    display = "VWAP",
    struct Vwap,
    params VwapParams {
        #[serde(default)]
        pub interval: Option<String>,
    },
    ctor = |_| Ok(Box::new(crate::vwap::Vwap::new())),
    role = "ma",
    pane = "overlay",
    plot = { line_width: 2.0, color: "#FFEB3B" }
}
