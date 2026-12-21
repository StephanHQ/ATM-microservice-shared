use std::fmt;

use nautilus_common::actor::data_actor::{DataActor, DataActorConfig, DataActorCore};
use nautilus_common::nautilus_actor;
use nautilus_model::data::CustomData;
use nautilus_model::identifiers::{ActorId, InstrumentId};
use tokio::sync::mpsc::UnboundedSender;

use crate::actors::fsm::trend_reversal::TrendReversalFsm;
use crate::actors::tick_fanout::{ParsedTick, parsed_tick_data_type};
use crate::config::TrendReversalActorConfig;
use crate::redis_publisher::RedisMsg;

pub struct TrendReversalActor {
    core:          DataActorCore,
    fsm:           Option<TrendReversalFsm>,
    iid:           InstrumentId,
    stream_key:    String,
    tick_trend:    f64,
    tick_reversal: f64,
    price_tick:    f64,
    tx:            UnboundedSender<RedisMsg>,
}

nautilus_actor!(TrendReversalActor);

impl fmt::Debug for TrendReversalActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TrendReversalActor({})", self.stream_key)
    }
}

impl TrendReversalActor {
    pub fn new(cfg: &TrendReversalActorConfig, tx: UnboundedSender<RedisMsg>) -> Self {
        let label    = format!("{:.0}x{:.0}", cfg.tick_trend, cfg.tick_reversal);
        let actor_id = format!("TrendReversalActor-{}-{}", cfg.instrument_id, label);
        Self {
            core: DataActorCore::new(DataActorConfig {
                actor_id: Some(ActorId::from(actor_id.as_str())),
                ..Default::default()
            }),
            fsm:           None,
            iid:           InstrumentId::from(cfg.instrument_id.as_str()),
            stream_key:    format!("trendreversal:{}:{}", cfg.instrument_id, label),
            tick_trend:    cfg.tick_trend,
            tick_reversal: cfg.tick_reversal,
            price_tick:    cfg.price_tick,
            tx,
        }
    }
}

#[inline]
fn side_str(pt: &ParsedTick) -> &'static str {
    match pt.side {
        nautilus_model::enums::AggressorSide::Buyer  => "B",
        nautilus_model::enums::AggressorSide::Seller => "S",
        _                                             => "N",
    }
}

impl DataActor for TrendReversalActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        self.subscribe_data(parsed_tick_data_type(), None, None);
        Ok(())
    }

    fn on_data(&mut self, data: &CustomData) -> anyhow::Result<()> {
        let pt = match data.data.as_any().downcast_ref::<ParsedTick>() {
            Some(pt) => pt,
            None => return Ok(()),
        };
        let ts_ns = pt.ts_event.as_u64() as i64;

        // Initialise FSM on first tick (needs first_price + ts_ns).
        if self.fsm.is_none() {
            self.fsm = Some(TrendReversalFsm::new(
                self.tick_trend, self.tick_reversal, pt.price, ts_ns, self.price_tick,
            ));
            return Ok(());
        }

        for bar in self.fsm.as_mut().unwrap().process_tick(ts_ns, pt.price, pt.size, side_str(pt)) {
            let _ = self.tx.send(RedisMsg::TrendReversal {
                stream_key: self.stream_key.clone(),
                bar,
            });
        }
        Ok(())
    }
}
