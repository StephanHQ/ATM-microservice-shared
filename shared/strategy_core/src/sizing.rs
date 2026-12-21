// shared/strategy_core/src/sizing.rs
pub fn size_from_risk(entry: f64, stop_pct_abs: f64, equity_quote: f64, risk_frac: f64, leverage: f64) -> f64 {
    let risk_cash = equity_quote * risk_frac;
    let stop_dist = entry * stop_pct_abs.abs();
    if stop_dist <= 0.0 { return 0.0; }
    (risk_cash / stop_dist) * leverage.max(1.0)
}
