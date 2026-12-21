// shared/strategy_core/src/runtime.rs
use std::collections::BTreeMap;
use std::marker::PhantomData;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use indicators_core::prelude::{CandleView, TradeView, PivotEmission};
use crate::types::{Decision, TraceLog};
use crate::context::Context;

/// Context passed to strategy initialization.
#[derive(Debug, Clone, Default)]
pub struct StrategyInitContext {
    pub source: String,
    pub timeframe: String,
    pub renko_brick_size: Option<f64>,
    pub tr_tick_trend: Option<f64>,
    pub tr_tick_reversal: Option<f64>,
}

/// A strongly-typed handle to a data series or event stream.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Token<T> {
    pub(crate) idx: usize,
    pub(crate) _marker: PhantomData<T>,
}

impl<T> Clone for Token<T> {
    fn clone(&self) -> Self { *self }
}
impl<T> Copy for Token<T> {}

impl<T> Token<T> {
    pub fn new(idx: usize) -> Self {
        Self { idx, _marker: PhantomData }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ReqKind {
    Series,
    Pivots,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Requirement {
    pub id: String,
    pub kind: ReqKind,
    pub params: Value,
}

/// The Builder passed to `init_strategy`.
pub struct Setup {
    requirements: Vec<Requirement>,
    context: StrategyInitContext,
    overrides: BTreeMap<String, Value>,
}

impl Setup {
    pub fn new(context: StrategyInitContext, overrides: BTreeMap<String, Value>) -> Self {
        Self { 
            requirements: Vec::new(),
            context,
            overrides,
        }
    }

    fn make_canonical_key(&self, id: &str, params: &Value) -> String {
        let params_map: BTreeMap<String, Value> = if let Some(obj) = params.as_object() {
            obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        } else {
            BTreeMap::new()
        };

        let mut extras = BTreeMap::new();
        if self.context.source == "renko" {
            if let Some(b) = self.context.renko_brick_size {
                extras.insert("brick".to_string(), b.to_string());
            }
        } else if self.context.source == "trendreversal" {
            if let Some(t) = self.context.tr_tick_trend {
                extras.insert("trend".to_string(), t.to_string());
            }
            if let Some(r) = self.context.tr_tick_reversal {
                extras.insert("reversal".to_string(), r.to_string());
            }
        }

        let source_str = format!("{}.close", self.context.source);

        let parts = indicators_core::key_format::IndicatorKeyParts {
            id: id.to_string(),
            params: params_map,
            timeframe: self.context.timeframe.clone(),
            source: source_str,
            extras,
        };

        indicators_core::key_format::build_key(&parts)
    }

    fn resolve_params(&self, id: &str, default_params: Value) -> Value {
        let key = self.make_canonical_key(id, &default_params);
        if let Some(overridden_params) = self.overrides.get(&key) {
            return overridden_params.clone();
        }
        default_params
    }

    pub fn require_series(&mut self, indicator_id: &str, params: Value) -> Token<f64> {
        let final_params = self.resolve_params(indicator_id, params);
        let idx = self.requirements.len();
        self.requirements.push(Requirement {
            id: indicator_id.to_string(),
            kind: ReqKind::Series,
            params: final_params,
        });
        Token::new(idx)
    }

    pub fn require_pivots(&mut self, indicator_id: &str, params: Value) -> Token<Vec<PivotEmission>> {
        let final_params = self.resolve_params(indicator_id, params);
        let idx = self.requirements.len();
        self.requirements.push(Requirement {
            id: indicator_id.to_string(),
            kind: ReqKind::Pivots,
            params: final_params,
        });
        Token::new(idx)
    }

    pub fn requirements(&self) -> &[Requirement] {
        &self.requirements
    }
}

impl Default for Setup {
    fn default() -> Self {
        Self::new(StrategyInitContext::default(), BTreeMap::new())
    }
}

pub struct StrategyFactory {
    pub id: &'static str,
    pub ctor: fn(&Value, &StrategyInitContext) -> anyhow::Result<(Box<dyn DynStrategy>, Vec<Requirement>)>,
}

/// Erased Runtime Trait
pub trait DynStrategy: Send {
    fn id(&self) -> &'static str;
    fn warmup_bars(&self) -> usize { 0 }
    
    // Updated: Includes trace
    fn update(
        &mut self, 
        c: &CandleView, 
        ctx: &Context, 
        trace: &mut TraceLog
    ) -> Option<Decision>;

    // New: Intrabar trade support
    fn update_trade(
        &mut self,
        t: &TradeView,
        ctx: &Context,
        trace: &mut TraceLog
    ) -> Option<Decision> {
        // Default impl
        let _ = t; let _ = ctx; let _ = trace;
        None
    }

    // Mark price real-time check — implemented by strategies that care about mark vs last divergence.
    fn update_mark_price(
        &mut self,
        _mark_price: f64,
        _ctx: &Context,
        _trace: &mut TraceLog,
    ) -> Option<Decision> { None }

    fn mark_triggered_exits(&self) -> u64 { 0 }

    // L2 book feed — called by the nautilus_service wrapper on every trade tick when a
    // BookSnapshotActor is configured.  Default is a no-op; Cctr overrides it to maintain
    // a 60-second ring buffer used for proper absorption detection.
    fn push_book_snapshot(&mut self, _snap: &crate::book_snapshot::BookSnapshot) {}

    /// True for strategies that run their trades on single price changes. The service then passes
    /// them every trade through `update_trade`, enters with a market order instead of a waiting
    /// limit order, reports what became of it, and leaves stop and targets to them.
    fn trades_on_ticks(&self) -> bool { false }
    /// The entry order was filled at this average price.
    fn on_entry_filled(&mut self, _price: f64) {}
    /// The entry order was never sent, or ended without a fill.
    fn on_entry_missed(&mut self) {}
    /// True while part of the trade stays open beyond the target in the entry decision.
    fn keeps_runner(&self) -> bool { false }
    /// False for strategies that work out their own levels. Saves loading years of them.
    fn needs_catalog_levels(&self) -> bool { true }

    // State persistence hooks — only implemented by strategies that carry serialisable Pos state.
    fn pos_as_json(&self) -> Option<Value> { None }
    fn restore_pos(&mut self, _v: Value) -> anyhow::Result<()> { Ok(()) }
    fn is_pos_dirty(&self) -> bool { false }
    fn clear_pos_dirty(&mut self) {}

    /// Drain any side-channel events the strategy wants the wrapper to publish
    /// (e.g. zone-machine state transitions for finplot overlay). Default: empty.
    /// Currently consumed only by the cctr_zone_fib variant; the wrapper XADDs
    /// each item to a Redis stream as a `RedisMsg::ZoneEvent`.
    fn drain_zone_events(&mut self) -> Vec<Value> { Vec::new() }
}

inventory::collect!(StrategyFactory);