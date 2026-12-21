use std::fmt;

use nautilus_common::actor::data_actor::{DataActor, DataActorConfig, DataActorCore};
use nautilus_common::nautilus_actor;
use nautilus_model::data::CustomData;
use nautilus_model::identifiers::{ActorId, InstrumentId};
use tokio::sync::mpsc::UnboundedSender;

use crate::actors::fsm::market_profile::MarketProfileFsm;
use crate::actors::tick_fanout::{ParsedTick, parsed_tick_data_type};
use crate::config::MarketProfileActorConfig;
use crate::redis_publisher::RedisMsg;

pub struct MarketProfileActor {
    core:          DataActorCore,
    fsm:           MarketProfileFsm,
    iid:           InstrumentId,
    stream_prefix: String,
    tx:            UnboundedSender<RedisMsg>,
}

nautilus_actor!(MarketProfileActor);

impl fmt::Debug for MarketProfileActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MarketProfileActor({})", self.stream_prefix)
    }
}

impl MarketProfileActor {
    pub fn new(cfg: &MarketProfileActorConfig, tx: UnboundedSender<RedisMsg>) -> Self {
        let actor_id = format!("MarketProfileActor-{}-{}", cfg.instrument_id, cfg.interval_ms);
        Self {
            core: DataActorCore::new(DataActorConfig {
                actor_id: Some(ActorId::from(actor_id.as_str())),
                ..Default::default()
            }),
            fsm:          MarketProfileFsm::new(cfg.interval_ms, cfg.price_tick),
            iid:          InstrumentId::from(cfg.instrument_id.as_str()),
            stream_prefix: format!("mprofile:{}:{}ms", cfg.instrument_id, cfg.interval_ms),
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

impl DataActor for MarketProfileActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        self.subscribe_data(parsed_tick_data_type(), None, None);
        Ok(())
    }

    fn on_data(&mut self, data: &CustomData) -> anyhow::Result<()> {
        if let Some(pt) = data.data.as_any().downcast_ref::<ParsedTick>() {
            let ts_ns = pt.ts_event.as_u64() as i64;
            let snaps = self.fsm.process_tick(ts_ns, pt.price, pt.size, side_str(pt));
            for snap in snaps {
                let stream_key = format!("{}:{}", self.stream_prefix, snap.profile_type);
                let _ = self.tx.send(RedisMsg::MarketProfile { stream_key, snap });
            }
        }
        Ok(())
    }
}
