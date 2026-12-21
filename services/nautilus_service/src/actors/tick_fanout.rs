use std::any::Any;
use std::fmt;
use std::sync::Arc;

use nautilus_common::actor::data_actor::{DataActor, DataActorConfig, DataActorCore};
use nautilus_common::nautilus_actor;
use nautilus_core::UnixNanos;
use nautilus_model::data::custom::CustomDataTrait;
use nautilus_model::data::{CustomData, DataType, HasTsInit, TradeTick};
use nautilus_model::enums::AggressorSide;
use nautilus_model::identifiers::{ActorId, InstrumentId};

use crate::config::TickFanoutActorConfig;

/// Pre-parsed tick delivered to all downstream actors via NT MessageBus.
///
/// Produced once per raw `TradeTick` by `TickFanoutActor` and received via `on_data` by
/// `CvdObvActor`, `MarketProfileActor`, `TrendReversalActor`, `TrStrategyActor`,
/// `CctrStrategy`, and `BarOrderStrategy`. Eliminates duplicate string allocations
/// (`AggressorSide::to_string()`) and standardises the `classify_side` fallback
/// (unknown aggressors → zero volumes across all consumers).
#[derive(Debug, Clone)]
pub struct ParsedTick {
    pub ts_event:  UnixNanos,
    pub price:     f64,
    pub size:      f64,
    pub side:      AggressorSide,
    pub buy_vol:   f64,
    pub sell_vol:  f64,
    pub delta:     f64,
    /// True if this trade filled against Bybit's "Retail Price Improvement"
    /// liquidity (institutional LP, retail-only-takeable). Decoded by
    /// `TickFanoutActor::on_trade` from the trade_id's last byte == 'R'
    /// sentinel (set by `pipeline/parse.rs` when the CSV's RPI column is 1).
    /// Field is `false` for any tick from pre-2025-06 catalog data
    /// (RPI column did not exist) or from a live data path that doesn't
    /// propagate the flag.
    pub rpi:       bool,
}

impl HasTsInit for ParsedTick {
    fn ts_init(&self) -> UnixNanos { self.ts_event }
}

impl CustomDataTrait for ParsedTick {
    fn type_name(&self) -> &'static str { "ParsedTick" }
    fn ts_event(&self) -> UnixNanos { self.ts_event }
    fn as_any(&self) -> &dyn Any { self }
    fn clone_arc(&self) -> Arc<dyn CustomDataTrait> { Arc::new(self.clone()) }
    fn eq_arc(&self, other: &dyn CustomDataTrait) -> bool {
        other.as_any()
            .downcast_ref::<Self>()
            .map_or(false, |o| o.ts_event == self.ts_event)
    }
    fn to_json(&self) -> anyhow::Result<String> {
        // ParsedTick is ephemeral (in-process only); not persisted to catalog.
        Ok(format!(
            r#"{{"ts_event":{},"price":{},"size":{}}}"#,
            self.ts_event.as_u64(), self.price, self.size
        ))
    }
}

/// Convenience: create a `CustomData` wrapping a `ParsedTick`.
pub fn parsed_tick_to_custom(pt: ParsedTick) -> CustomData {
    CustomData::from_arc(Arc::new(pt))
}

/// NT `DataType` used consistently by publisher and subscribers.
pub fn parsed_tick_data_type() -> DataType {
    DataType::new("ParsedTick", None, None)
}

/// Classify aggressor side → (buy_vol, sell_vol, delta).
/// Using the enum directly avoids a String allocation and unifies the "unknown"
/// fallback to (0, 0, 0) across all consumers (was previously divergent between
/// `classify_side` with price_diff fallback and `classify_aggressor` with zero fallback).
pub fn classify_side(side: AggressorSide, size: f64) -> (f64, f64, f64) {
    match side {
        AggressorSide::Buyer  => (size, 0.0, size),
        AggressorSide::Seller => (0.0, size, -size),
        _                     => (0.0, 0.0, 0.0),
    }
}

/// Subscribes to raw `TradeTick`, parses each tick exactly once, and publishes the
/// result as a [`ParsedTick`] `CustomData` payload on the NT MessageBus.
/// Downstream actors subscribe via `subscribe_data(parsed_tick_data_type(), ...)` in
/// their `on_start` and receive ticks via `on_data`.
///
/// **Registration order**: this actor must still be registered via `node.add_actor()`
/// before any of its downstream consumers so the parse fires before each downstream
/// `on_data` callback for the same tick.
pub struct TickFanoutActor {
    core: DataActorCore,
    iid:  InstrumentId,
}

nautilus_actor!(TickFanoutActor);

impl fmt::Debug for TickFanoutActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TickFanoutActor({})", self.iid)
    }
}

impl TickFanoutActor {
    pub fn new(cfg: &TickFanoutActorConfig) -> Self {
        let actor_id = format!("TickFanoutActor-{}", cfg.instrument_id);
        Self {
            core: DataActorCore::new(DataActorConfig {
                actor_id: Some(ActorId::from(actor_id.as_str())),
                ..Default::default()
            }),
            iid: InstrumentId::from(cfg.instrument_id.as_str()),
        }
    }
}

impl DataActor for TickFanoutActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        self.subscribe_trades(self.iid, None, None);
        Ok(())
    }

    fn on_trade(&mut self, tick: &TradeTick) -> anyhow::Result<()> {
        let size = f64::from(tick.size);
        let side = tick.aggressor_side;
        let (buy_vol, sell_vol, delta) = classify_side(side, size);
        // Decode RPI sentinel set in pipeline/parse.rs:
        // backtest trade_ids ending in 'R' = filled against Bybit retail-LP tier.
        let rpi = tick.trade_id.as_str().as_bytes().last().copied() == Some(b'R');
        let pt = ParsedTick {
            ts_event: tick.ts_event,
            price: f64::from(tick.price),
            size,
            side,
            buy_vol,
            sell_vol,
            delta,
            rpi,
        };
        let dt = parsed_tick_data_type();
        self.core.publish_data(&dt, &parsed_tick_to_custom(pt));
        Ok(())
    }
}
