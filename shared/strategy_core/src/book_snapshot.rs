#[derive(Debug, Clone)]
pub struct BookSnapshot {
    pub ts_ns:     i64,
    pub best_bid:  f64,
    pub best_ask:  f64,
    pub spread:    f64,
    /// Depth-weighted mid price (mark proxy).
    pub mid:       f64,
    /// Sum of sizes across top-N bid levels.
    pub bid_vol:   f64,
    /// Sum of sizes across top-N ask levels.
    pub ask_vol:   f64,
    /// (bid_vol - ask_vol) / (bid_vol + ask_vol)
    pub imbalance: f64,
}
