// shared/strategy_core/src/modules/mod.rs
//
// Shared strategy building blocks.
//
// Modules in this directory are pure, stateful helpers — NOT strategies
// and NOT indicators. They encapsulate reusable pieces of logic that
// multiple strategies compose as fields:
//
//   pub struct MyStrategy {
//       cvd_divergence: DivergenceDetector,              // from modules::divergence
//       cvd_tentative:  TentativeDivergenceDetector,     // from modules::tentative_divergence
//       sl_cooldown:    SlCooldownTracker,                // from modules::sl_cooldown
//       ...
//   }
//
// Each module knows nothing about:
//   - the strategy runtime (Context, Token, Setup, etc.)
//   - the database or Flight queries
//   - candle types or feed injection
//
// It only knows its own inputs and outputs. Strategies are the glue
// layer that wires these modules to framework-provided data.

pub mod divergence;
pub mod key_levels;
pub mod tentative_divergence;

// Re-export the most commonly used items for ergonomic imports:
//
//   use crate::modules::{DivergenceDetector, DivergenceSource, DivergenceKind};
//   use crate::modules::{TentativeDivergenceDetector, TentativeDivergenceEvent};
//
pub use divergence::{
    DivergenceDetector,
    DivergenceEvent,
    DivergenceKind,
    DivergenceSource,
};

pub use tentative_divergence::{
    TentativeDivergenceDetector,
    TentativeDivergenceEvent,
};