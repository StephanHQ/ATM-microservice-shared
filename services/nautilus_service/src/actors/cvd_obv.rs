use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use nautilus_common::actor::data_actor::{DataActor, DataActorConfig, DataActorCore};
use nautilus_common::nautilus_actor;
use nautilus_core::UnixNanos;
use nautilus_model::data::CustomData;
use nautilus_model::identifiers::{ActorId, InstrumentId};
use tokio::sync::mpsc::UnboundedSender;

use historical_events::CvdObvSnapshot as PersistedCvdObv;
use nautilus_serialization::arrow::custom::ensure_custom_data_registered;

use crate::actors::catalog_sink::CatalogSink;
use crate::actors::fsm::cvd_obv::CvdObvFsm;
use crate::actors::tick_fanout::{ParsedTick, parsed_tick_data_type};
use crate::config::CvdObvActorConfig;
use crate::redis_publisher::RedisMsg;

pub struct CvdObvActor {
    core:        DataActorCore,
    fsm:         CvdObvFsm,
    iid:         InstrumentId,
    interval_ms: i64,
    stream_key:  String,
    tx:          UnboundedSender<RedisMsg>,
    sink:        CatalogSink,
}

nautilus_actor!(CvdObvActor);

impl fmt::Debug for CvdObvActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CvdObvActor({})", self.stream_key)
    }
}

impl CvdObvActor {
    pub fn new(
        cfg: &CvdObvActorConfig,
        tx: UnboundedSender<RedisMsg>,
        catalog_path: Option<PathBuf>,
    ) -> Self {
        ensure_custom_data_registered::<PersistedCvdObv>();
        let actor_id = format!("CvdObvActor-{}-{}ms", cfg.instrument_id, cfg.interval_ms);
        Self {
            core: DataActorCore::new(DataActorConfig {
                actor_id: Some(ActorId::from(actor_id.as_str())),
                ..Default::default()
            }),
            fsm: CvdObvFsm::new(cfg.interval_ms),
            iid: InstrumentId::from(cfg.instrument_id.as_str()),
            interval_ms: cfg.interval_ms,
            stream_key: format!("cvd_obv:{}:{}ms", cfg.instrument_id, cfg.interval_ms),
            tx,
            sink: CatalogSink::new(catalog_path),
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

impl DataActor for CvdObvActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        self.subscribe_data(parsed_tick_data_type(), None, None);
        Ok(())
    }

    fn on_stop(&mut self) -> anyhow::Result<()> {
        self.sink.flush()
    }

    fn on_data(&mut self, data: &CustomData) -> anyhow::Result<()> {
        if let Some(pt) = data.data.as_any().downcast_ref::<ParsedTick>() {
            let ts_ns = pt.ts_event.as_u64() as i64;
            if let Some(snap) = self.fsm.process_tick(ts_ns, pt.price, pt.size, side_str(pt)) {
                let _ = self.tx.send(RedisMsg::CvdObv {
                    stream_key: self.stream_key.clone(),
                    snap: snap.clone(),
                });
                if self.sink.is_enabled() {
                    let ts = UnixNanos::from(snap.ts_ns as u64);
                    let event = CustomData::from_arc(Arc::new(PersistedCvdObv {
                        instrument_id: self.iid.clone(),
                        interval_ms: self.interval_ms,
                        cvd: snap.cvd,
                        obv: snap.obv,
                        delta: snap.delta,
                        buy_vol: snap.buy_vol,
                        sell_vol: snap.sell_vol,
                        ts_event: ts,
                        ts_init: ts,
                    }));
                    self.sink.push(event, snap.ts_ns)?;
                }
            }
        }
        Ok(())
    }
}
