use std::fmt;

use nautilus_common::actor::data_actor::{DataActor, DataActorConfig, DataActorCore};
use nautilus_common::nautilus_actor;
use nautilus_model::data::bar::{Bar, BarType};
use nautilus_model::identifiers::ActorId;
use tokio::sync::mpsc::UnboundedSender;

use crate::actors::indicator::{bar_to_candle_view, make_bar_type};
use crate::config::BarPublisherActorConfig;
use crate::redis_publisher::RedisMsg;

pub struct BarPublisherActor {
    core: DataActorCore,
    bar_type: BarType,
    stream_key: String,
    tx: UnboundedSender<RedisMsg>,
}

nautilus_actor!(BarPublisherActor);

impl fmt::Debug for BarPublisherActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BarPublisherActor({})", self.stream_key)
    }
}

impl BarPublisherActor {
    pub fn new(cfg: &BarPublisherActorConfig, tx: UnboundedSender<RedisMsg>) -> anyhow::Result<Self> {
        let bar_type  = make_bar_type(&cfg.instrument_id, cfg.bar_step, &cfg.bar_aggregation)?;
        let bar_key   = format!("{}-{}", cfg.bar_step, cfg.bar_aggregation.to_uppercase());
        let stream_key = format!("bar:{}:{}", cfg.instrument_id, bar_key);
        let actor_id  = format!("BarPublisherActor-{}-{}", cfg.instrument_id, bar_key);

        Ok(Self {
            core: DataActorCore::new(DataActorConfig {
                actor_id: Some(ActorId::from(actor_id.as_str())),
                ..Default::default()
            }),
            bar_type,
            stream_key,
            tx,
        })
    }
}

impl DataActor for BarPublisherActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        self.subscribe_bars(self.bar_type, None, None);
        Ok(())
    }

    fn on_bar(&mut self, bar: &Bar) -> anyhow::Result<()> {
        let cv = bar_to_candle_view(bar);
        let _ = self.tx.send(RedisMsg::Bar {
            stream_key: self.stream_key.clone(),
            ts_ms:  cv.ts_ms,
            open:   cv.open,
            high:   cv.high,
            low:    cv.low,
            close:  cv.close,
            volume: cv.volume,
        });
        Ok(())
    }
}
