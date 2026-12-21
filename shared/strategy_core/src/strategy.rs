use crate::model::StrategyDecision;

/// The input bar/candle you feed; customize as needed.
#[derive(Debug, Clone)]
pub struct Candle {
    pub ts: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

pub trait Strategy {
    /// Required associated input type (fixes E0046 in your impls).
    type Input;

    /// Feed one datum; return a decision when a signal fires.
    fn on_input(&mut self, input: &Self::Input) -> Option<StrategyDecision>;
}
