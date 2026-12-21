// shared/strategy_core/src/prelude.rs
//! Public prelude for strategy implementers.

pub use crate::runtime::{DynStrategy, StrategyFactory, Setup, Token, StrategyInitContext};
pub use crate::types::{Decision, Side, DecisionExtra, CctrEntryFeatures, CctrExitFeatures};
pub use crate::context::Context;
pub use crate::StrategySpec;

// Re-export indicator prelude
pub use indicators_core::prelude::*;

// serde/anyhow are commonly used in Params & plumbing:
pub use serde_json::{self, Value};
pub use anyhow::{self, Result};

// ------------- Registration macro -------------
#[macro_export]
macro_rules! register_strategy_factory {
    ($id:literal, $Ty:ty, $Params:ty) => {
        inventory::submit! {
            $crate::runtime::StrategyFactory {
                id: $id,
                // Updated signature: accepts Params Value AND Context
                ctor: |v: &serde_json::Value, ctx: &$crate::runtime::StrategyInitContext|
                    -> anyhow::Result<(Box<dyn $crate::runtime::DynStrategy>, Vec<$crate::runtime::Requirement>)>
                {
                    // 1. Extract overrides from the params JSON (if present)
                    let overrides = if let Some(ov) = v.get("_indicator_overrides").and_then(|x| x.as_object()) {
                        ov.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
                    } else {
                        std::collections::BTreeMap::new()
                    };

                    // 2. Parse Params
                    let p: $Params = if v.is_null() {
                        serde_json::from_value(serde_json::json!({}))?
                    } else {
                        serde_json::from_value(v.clone())?
                    };

                    // 3. Initialize Setup Builder
                    let mut setup = $crate::runtime::Setup::new(ctx.clone(), overrides);

                    // 4. Init Strategy
                    let strat = < $Ty as $crate::StrategySpec >::init(&p, &mut setup);

                    // 5. Create Erased Runner
                    struct Runner<T>(T);

                    impl<T> $crate::runtime::DynStrategy for Runner<T>
                    where
                        T: $crate::StrategySpec<
                            Input = indicators_core::prelude::CandleView,
                            Output = $crate::types::Decision
                        > + Send
                    {
                        fn id(&self) -> &'static str { <T as $crate::StrategySpec>::ID }
                        fn warmup_bars(&self) -> usize { self.0.warmup_bars() }
                        
                        fn update(
                            &mut self,
                            c: &indicators_core::prelude::CandleView,
                            ctx: &$crate::context::Context,
                            trace: &mut $crate::types::TraceLog
                        ) -> Option<$crate::types::Decision> {
                            <T as $crate::StrategySpec>::update(&mut self.0, c, ctx, trace)
                        }

                        fn update_trade(
                            &mut self,
                            t: &indicators_core::prelude::TradeView,
                            ctx: &$crate::context::Context,
                            trace: &mut $crate::types::TraceLog
                        ) -> Option<$crate::types::Decision> {
                             <T as $crate::StrategySpec>::update_trade(&mut self.0, t, ctx, trace)
                        }
                    }

                    // 6. Return Boxed Strategy AND Requirements
                    Ok((Box::new(Runner(strat)), setup.requirements().to_vec()))
                }
            }
        }
    };
}
pub use register_strategy_factory;