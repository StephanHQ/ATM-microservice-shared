/// Neutral OHLCV input view passed to all indicators.
/// Pre-computed order-flow fields are injected when available (e.g. from tick enrichment).
#[derive(Clone, Copy, Debug)]
pub struct CandleView {
    pub ts_ms: i64,
    pub open: f64,
    pub high: f64,
    pub low:  f64,
    pub close: f64,
    pub volume: f64,
    pub open_interest: Option<f64>,
    pub cvd: Option<f64>,
    pub obv: Option<f64>,
    pub delta: Option<f64>,
    pub buy_volume: Option<f64>,
    pub sell_volume: Option<f64>,
}