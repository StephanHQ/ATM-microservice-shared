//! Session Template Actor.
//!
//! Subscribes to `ParsedTick` and emits a `SessionSnapshot` per 5-min bucket
//! rollover (and on every session rollover). Bundles 5m/10m ACR + session
//! open/high/low into a single payload the CCTR strategy consumes via
//! `on_data` to feed `Context::with_session_template`.
//!
//! Follows the same DataActor pattern as `MarketProfileActor` and
//! `TickFanoutActor`.

use std::any::Any;
use std::fmt;
use std::sync::Arc;

use nautilus_common::actor::data_actor::{DataActor, DataActorConfig, DataActorCore};
use nautilus_common::nautilus_actor;
use nautilus_core::UnixNanos;
use nautilus_model::data::custom::CustomDataTrait;
use nautilus_model::data::{CustomData, DataType, HasTsInit};
use nautilus_model::identifiers::{ActorId, InstrumentId};

use crate::actors::fsm::session_template::SessionTemplateFsm;
use crate::actors::tick_fanout::{ParsedTick, parsed_tick_data_type};
use crate::config::SessionTemplateActorConfig;

/// In-process custom-data payload published per 5-min cadence by
/// `SessionTemplateActor`. The CCTR strategy reads it in `on_data` and
/// forwards it into the execution `Context` via
/// `Context::with_session_template`.
#[derive(Debug, Clone)]
pub struct SessionSnapshot {
    pub ts_event: UnixNanos,
    pub acr_5m: f64,
    pub acr_10m: f64,
    pub session_open: f64,
    pub session_high: f64,
    pub session_low: f64,
    pub session_start_ms: i64,
    pub session_length_ms: i64,
}

impl HasTsInit for SessionSnapshot {
    fn ts_init(&self) -> UnixNanos { self.ts_event }
}

impl CustomDataTrait for SessionSnapshot {
    fn type_name(&self) -> &'static str { "SessionSnapshot" }
    fn ts_event(&self) -> UnixNanos { self.ts_event }
    fn as_any(&self) -> &dyn Any { self }
    fn clone_arc(&self) -> Arc<dyn CustomDataTrait> { Arc::new(self.clone()) }
    fn eq_arc(&self, other: &dyn CustomDataTrait) -> bool {
        other.as_any()
            .downcast_ref::<Self>()
            .map_or(false, |o| o.ts_event == self.ts_event)
    }
    fn to_json(&self) -> anyhow::Result<String> {
        Ok(format!(
            r#"{{"ts_event":{},"acr_5m":{},"acr_10m":{},"session_open":{},"session_high":{},"session_low":{}}}"#,
            self.ts_event.as_u64(),
            self.acr_5m, self.acr_10m,
            self.session_open, self.session_high, self.session_low,
        ))
    }
}

pub fn session_snapshot_to_custom(s: SessionSnapshot) -> CustomData {
    CustomData::from_arc(Arc::new(s))
}

pub fn session_snapshot_data_type() -> DataType {
    DataType::new("SessionSnapshot", None, None)
}

pub struct SessionTemplateActor {
    core: DataActorCore,
    fsm: SessionTemplateFsm,
    iid: InstrumentId,
}

nautilus_actor!(SessionTemplateActor);

impl fmt::Debug for SessionTemplateActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SessionTemplateActor({})", self.iid)
    }
}

impl SessionTemplateActor {
    pub fn new(cfg: &SessionTemplateActorConfig) -> Self {
        let actor_id = format!("SessionTemplateActor-{}", cfg.instrument_id);
        let session_length_ms = (cfg.session_hours as i64).max(1) * 3_600_000;
        Self {
            core: DataActorCore::new(DataActorConfig {
                actor_id: Some(ActorId::from(actor_id.as_str())),
                ..Default::default()
            }),
            fsm: SessionTemplateFsm::new(session_length_ms, cfg.acr_period),
            iid: InstrumentId::from(cfg.instrument_id.as_str()),
        }
    }
}

impl DataActor for SessionTemplateActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        self.subscribe_data(parsed_tick_data_type(), None, None);
        Ok(())
    }

    fn on_data(&mut self, data: &CustomData) -> anyhow::Result<()> {
        if let Some(pt) = data.data.as_any().downcast_ref::<ParsedTick>() {
            let ts_ns = pt.ts_event.as_u64() as i64;
            if let Some(snap) = self.fsm.process_tick(ts_ns, pt.price) {
                let payload = SessionSnapshot {
                    ts_event: pt.ts_event,
                    acr_5m: snap.acr_5m,
                    acr_10m: snap.acr_10m,
                    session_open: snap.session_open,
                    session_high: snap.session_high,
                    session_low: snap.session_low,
                    session_start_ms: snap.session_start_ms,
                    session_length_ms: snap.session_length_ms,
                };
                let dt = session_snapshot_data_type();
                self.core.publish_data(&dt, &session_snapshot_to_custom(payload));
            }
        }
        Ok(())
    }
}
