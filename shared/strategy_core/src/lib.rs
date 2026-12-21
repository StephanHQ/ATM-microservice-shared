// shared/strategy_core/src/lib.rs
#![recursion_limit = "256"]
pub mod book_snapshot;
pub mod runtime;
pub mod types;
pub mod prelude;
pub mod sizing;
pub mod specs;
pub mod context;
pub mod strategies;
pub mod modules;
pub mod state_store;

pub use book_snapshot::BookSnapshot;

use indicators_core::prelude::{CandleView, TradeView};

// StrategySpec trait definition
// Now includes TraceLog in update and update_trade
pub trait StrategySpec: 'static + Send + Sync {
    type Params;
    type Input;
    type Output;
    const ID: &'static str;

    fn init(params: &Self::Params, setup: &mut runtime::Setup) -> Self;

    fn warmup_bars(&self) -> usize { 0 }

    fn update(
        &mut self, 
        input: &Self::Input, 
        ctx: &context::Context, 
        trace: &mut types::TraceLog
    ) -> Option<Self::Output>;

    /// Optional: Process intrabar trades
    fn update_trade(
        &mut self,
        _trade: &TradeView,
        _ctx: &context::Context,
        _trace: &mut types::TraceLog
    ) -> Option<Self::Output> {
        None
    }
}

pub use trading_specs::strategy_descriptors;