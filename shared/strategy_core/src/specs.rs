// shared/strategy_core/src/specs.rs
use serde::{Serialize, Deserialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum OrderType { Market, Limit }

impl Default for OrderType {
    fn default() -> Self { OrderType::Market }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TradingSpecs {
    pub size: Option<f64>,
    pub take_profit_pct: Option<f64>,
    pub stop_loss_pct: Option<f64>,
    pub take_profit_price: Option<f64>,
    pub stop_loss_price: Option<f64>,
    pub order_type: OrderType,                // now has Default
    pub time_in_force: Option<String>,
    pub post_only: Option<bool>,
    pub reduce_only: Option<bool>,
    pub leverage: Option<f64>,
    pub max_slippage_pct: Option<f64>,
    pub tags: Option<Vec<String>>,
}

pub struct SpecBuilder {
    entry: f64,
    side_is_long: bool,
    tp_pct: Option<f64>,
    sl_pct: Option<f64>,
    tp_px: Option<f64>,
    sl_px: Option<f64>,
    order_type: OrderType,
    tif: Option<String>,
    post_only: Option<bool>,
    reduce_only: Option<bool>,
    leverage: Option<f64>,
    max_slip: Option<f64>,
    tags: Vec<String>,
}

impl SpecBuilder {
    pub fn new(entry: f64, side_is_long: bool) -> Self {
        Self {
            entry, side_is_long,
            tp_pct: None, sl_pct: None, tp_px: None, sl_px: None,
            order_type: OrderType::Market,
            tif: Some("GTC".into()),
            post_only: None, reduce_only: Some(false),
            leverage: None, max_slip: Some(0.001),
            tags: vec![],
        }
    }
    pub fn tp_pct(mut self, v: f64) -> Self { self.tp_pct = Some(v); self }
    pub fn sl_pct(mut self, v: f64) -> Self { self.sl_pct = Some(v); self }
    pub fn tp_px(mut self, v: f64) -> Self { self.tp_px = Some(v); self }
    pub fn sl_px(mut self, v: f64) -> Self { self.sl_px = Some(v); self }
    pub fn order_type(mut self, v: OrderType) -> Self { self.order_type = v; self }
    pub fn tif(mut self, v: &str) -> Self { self.tif = Some(v.into()); self }
    pub fn post_only(mut self, v: bool) -> Self { self.post_only = Some(v); self }
    pub fn reduce_only(mut self, v: bool) -> Self { self.reduce_only = Some(v); self }
    pub fn leverage(mut self, v: f64) -> Self { self.leverage = Some(v); self }
    pub fn max_slippage_pct(mut self, v: f64) -> Self { self.max_slip = Some(v); self }
    pub fn tag(mut self, t: &str) -> Self { self.tags.push(t.into()); self }

    pub fn finish_with_size(self, equity_quote: f64, risk_per_trade: f64) -> TradingSpecs {
        let (sl_px, sl_pct) = match (self.sl_px, self.sl_pct) {
            (Some(px), _) => (Some(px), Some((px / self.entry) - 1.0)),
            (None, Some(pct)) => (Some(self.entry * (1.0 + pct)), Some(pct)),
            _ => (None, None),
        };
        let size = if let (Some(sl_pct), true) = (sl_pct, risk_per_trade > 0.0) {
            Some(super::sizing::size_from_risk(self.entry, sl_pct, equity_quote, risk_per_trade, self.leverage.unwrap_or(1.0)))
        } else { None };

        TradingSpecs {
            size,
            take_profit_pct: self.tp_pct,
            stop_loss_pct: sl_pct,
            take_profit_price: self.tp_px,
            stop_loss_price: sl_px,
            order_type: self.order_type,
            time_in_force: self.tif,
            post_only: self.post_only,
            reduce_only: self.reduce_only,
            leverage: self.leverage,
            max_slippage_pct: self.max_slip,
            tags: if self.tags.is_empty() { None } else { Some(self.tags) },
        }
    }

    pub fn finish(self) -> TradingSpecs {
        self.finish_with_size(0.0, 0.0)
    }
}
