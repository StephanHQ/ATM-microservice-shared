// shared/indicators_core/src/open_interest.rs
use crate::candle_view::CandleView;
use crate::indicator::Indicator;

pub struct OpenInterest;

impl OpenInterest {
    pub fn new() -> Self { Self }
}

impl Indicator for OpenInterest {
    fn name(&self) -> &'static str { "open_interest" }
    fn warmup_bars(&self) -> usize { 0 }
    
    fn update(&mut self, c: &CandleView) -> Option<(i64, f64)> {
        // No reading must not become 0: the step between 0 and a real value would look
        // like a divergence.
        c.open_interest.map(|oi| (c.ts_ms, oi))
    }
}


crate::define_series! {
    /// Open Interest configuration
    name = "open_interest",
    display = "Open Interest",
    struct OpenInterest,
    params OpenInterestParams {
        #[serde(default)]
        pub interval: Option<String>,
    },
    ctor = |_| Ok(Box::new(crate::open_interest::OpenInterest::new())),
    role = "volume",
    pane = "separate",
    is_computational = false,
    plot = { line_width: 2.0, color: "#FFA500" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_reading_gives_no_value() {
        let mut candle = CandleView {
            ts_ms: 60_000,
            open: 1.0, high: 1.0, low: 1.0, close: 1.0, volume: 1.0,
            open_interest: None, cvd: None, obv: None, delta: None,
            buy_volume: None, sell_volume: None,
        };
        assert_eq!(OpenInterest::new().update(&candle), None);

        candle.open_interest = Some(500.0);
        assert_eq!(OpenInterest::new().update(&candle), Some((60_000, 500.0)));
    }
}
