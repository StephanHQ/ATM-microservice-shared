// shared/indicators_core/src/trade_view.rs

#[derive(Clone, Copy, Debug)]
pub struct TradeView {
    pub ts_ms: i64,
    pub price: f64,
    pub size: f64,
    /// true if the aggressor was a seller (price likely went down/hit bid)
    /// false if the aggressor was a buyer (price likely went up/hit ask)
    pub side_is_sell: bool, 
}