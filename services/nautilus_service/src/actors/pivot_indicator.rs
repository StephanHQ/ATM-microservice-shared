use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use nautilus_common::actor::data_actor::{DataActor, DataActorConfig, DataActorCore};
use nautilus_common::nautilus_actor;
use nautilus_core::UnixNanos;
use nautilus_model::data::CustomData;
use nautilus_model::data::bar::{Bar, BarType};
use nautilus_model::identifiers::{ActorId, InstrumentId};
use tokio::sync::mpsc::UnboundedSender;

use historical_events::ZigZagPivotEvent;
use nautilus_serialization::arrow::custom::ensure_custom_data_registered;

use indicators_core::indicator::{PivotIndicator, PivotIndicatorFactory};

use crate::actors::catalog_sink::CatalogSink;
use crate::actors::indicator::{bar_to_candle_view, make_bar_type};
use crate::config::PivotActorConfig;
use crate::redis_publisher::RedisMsg;

pub struct PivotActor {
    core: DataActorCore,
    bar_type: BarType,
    iid: InstrumentId,
    indicator_id: String,
    indicator: Box<dyn PivotIndicator>,
    stream_key: String,
    tx: UnboundedSender<RedisMsg>,
    sink: CatalogSink,
}

nautilus_actor!(PivotActor);

impl fmt::Debug for PivotActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PivotActor({})", self.stream_key)
    }
}

impl PivotActor {
    pub fn new(
        cfg: &PivotActorConfig,
        tx: UnboundedSender<RedisMsg>,
        catalog_path: Option<PathBuf>,
    ) -> anyhow::Result<Self> {
        ensure_custom_data_registered::<ZigZagPivotEvent>();
        let bar_type = make_bar_type(&cfg.instrument_id, cfg.bar_step, &cfg.bar_aggregation)?;
        let bar_key  = format!("{}-{}", cfg.bar_step, cfg.bar_aggregation.to_uppercase());

        let factory = inventory::iter::<PivotIndicatorFactory>
            .into_iter()
            .find(|f| f.id == cfg.indicator_name.as_str())
            .ok_or_else(|| anyhow::anyhow!("Unknown pivot indicator '{}'", cfg.indicator_name))?;
        let indicator = (factory.ctor)(&cfg.params)?;

        let label      = cfg.label.as_deref().unwrap_or(cfg.indicator_name.as_str());
        let stream_key = format!("pivot:{}:{}:{}", cfg.instrument_id, bar_key, label);
        let actor_id   = format!("PivotActor-{}-{}-{}", cfg.instrument_id, bar_key, label);

        Ok(Self {
            core: DataActorCore::new(DataActorConfig {
                actor_id: Some(ActorId::from(actor_id.as_str())),
                ..Default::default()
            }),
            bar_type,
            iid: InstrumentId::from(cfg.instrument_id.as_str()),
            indicator_id: cfg.indicator_name.clone(),
            indicator,
            stream_key,
            tx,
            sink: CatalogSink::new(catalog_path),
        })
    }
}

impl DataActor for PivotActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        self.subscribe_bars(self.bar_type, None, None);
        Ok(())
    }

    fn on_stop(&mut self) -> anyhow::Result<()> {
        self.sink.flush()
    }

    fn on_bar(&mut self, bar: &Bar) -> anyhow::Result<()> {
        let cv = bar_to_candle_view(bar);
        for emission in self.indicator.update(&cv) {
            let _ = self.tx.send(RedisMsg::Pivot {
                stream_key: self.stream_key.clone(),
                ts_ms:      emission.ts_ms,
                price:      emission.price,
                is_high:    emission.is_high,
                pivot_kind: emission.pivot_kind.clone(),
                cum_volume: emission.cum_volume,
                label_text: emission.label.clone(),
            });
            if self.sink.is_enabled() {
                let ts_ns = emission.ts_ms.saturating_mul(1_000_000);
                let ts = UnixNanos::from(ts_ns as u64);
                let event = CustomData::from_arc(Arc::new(ZigZagPivotEvent {
                    instrument_id: self.iid.clone(),
                    indicator: self.indicator_id.clone(),
                    label: emission.label.clone(),
                    pivot_kind: emission.pivot_kind.clone(),
                    price: emission.price,
                    is_high: emission.is_high,
                    cum_volume: emission.cum_volume,
                    ts_event: ts,
                    ts_init: ts,
                }));
                self.sink.push(event, ts_ns)?;
            }
        }
        Ok(())
    }
}
