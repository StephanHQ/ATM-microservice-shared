//! Bybit WebSocket silence watchdog.
//!
//! The vendored `nautilus-bybit 0.56` already auto-reconnects internally
//! on TCP/WS-level errors, but it can't detect a *logically* dead
//! connection — a stream that is "open" but has stopped delivering events
//! because of an exchange-side hiccup, a NAT/router stall, or a degraded
//! peering route. Symptoms in production look like "the bot is up but
//! hasn't placed any orders for 20 minutes."
//!
//! This actor watches each subscribed instrument's tick stream and:
//!   1. Logs warn + emits a `WsSilenceAlert{severity="warn"}` Redis event
//!      when silence exceeds `silence_warn_secs` (default 60s).
//!   2. Forces a process exit (relying on the systemd `Restart=always`
//!      unit to bring it back up cleanly) when silence exceeds
//!      `silence_reconnect_secs` (default 180s). The fresh start
//!      re-establishes the WS connection from scratch — heavier hammer
//!      than `LiveNode::disconnect()` + reconnect but bulletproof when
//!      the vendor client has gotten into a bad internal state.
//!
//! Pattern modelled on `actors/bracket_watchdog.rs` — same actor shape:
//! periodic `set_timer_ns` callback, `on_data` for `ParsedTick`
//! subscription, Redis alerts via the existing publisher pipeline.

use std::collections::HashMap;
use std::fmt;

use metrics::counter;

use nautilus_common::actor::DataActor;
use nautilus_common::timer::TimeEvent;
use nautilus_model::data::custom::CustomData;
use nautilus_model::identifiers::{InstrumentId, StrategyId};
use tokio::sync::mpsc::UnboundedSender;

use nautilus_trading::{nautilus_strategy, strategy::{Strategy, StrategyConfig, StrategyCore}};

use crate::actors::ParsedTick;
use crate::actors::tick_fanout::parsed_tick_data_type;
use crate::config::WsWatchdogConfig;
use crate::redis_publisher::RedisMsg;

pub struct WsWatchdogActor {
    core: StrategyCore,
    instrument_ids: Vec<InstrumentId>,
    cfg: WsWatchdogConfig,
    tx: UnboundedSender<RedisMsg>,
    /// Last-seen tick nanos across ANY subscribed instrument. The
    /// `parsed_tick_data_type()` stream is global (not per-instrument),
    /// so per-instrument breakdowns aren't trivially possible here; this
    /// is fine in practice because a WS-dead failure mode kills all
    /// streams simultaneously. If finer granularity is needed later,
    /// instrument_id can be added to `ParsedTick`.
    last_tick_ns: i64,
    /// Whether the warn-level alert has already fired in the current
    /// silence episode (cleared on the next tick).
    warn_fired: bool,
}
// Unused-import suppression for `HashMap` etc. once we collapsed to
// single-track state — keep the import for future per-instrument expansion.
#[allow(dead_code)]
fn _phantom_hashmap_use() -> Option<HashMap<InstrumentId, i64>> { None }

impl fmt::Debug for WsWatchdogActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "WsWatchdogActor({:?})", self.instrument_ids)
    }
}

nautilus_strategy!(WsWatchdogActor, {
    fn on_time_event(&mut self, event: &TimeEvent) -> anyhow::Result<()> {
        if event.name != "ws-watchdog-check" {
            return Ok(());
        }
        let now_ns = event.ts_event.as_u64() as i64;
        let ts_ms  = now_ns / 1_000_000;
        let warn_ns      = (self.cfg.silence_warn_secs as i64)      * 1_000_000_000;
        let reconnect_ns = (self.cfg.silence_reconnect_secs as i64) * 1_000_000_000;

        // Startup grace period: until the first tick lands, anchor the
        // silence clock to "now" so we don't trip on epoch-zero.
        if self.last_tick_ns == 0 {
            self.last_tick_ns = now_ns;
            return Ok(());
        }
        let silent_ns = now_ns - self.last_tick_ns;
        let any_iid = self.instrument_ids
            .first()
            .map(|i| i.to_string())
            .unwrap_or_else(|| "<any>".to_string());

        if silent_ns >= reconnect_ns {
            tracing::error!(
                silent_secs = silent_ns / 1_000_000_000,
                "WsWatchdogActor: WS silent past reconnect threshold — exiting process for systemd restart"
            );
            counter!("ws_silent_reconnect_trips_total").increment(1);
            let _ = self.tx.send(RedisMsg::WsSilenceAlert {
                stream_key:    "ws_watchdog:silence_alert".to_string(),
                ts_ms,
                instrument_id: any_iid,
                silent_secs:   (silent_ns / 1_000_000_000) as u64,
                severity:      "reconnect".to_string(),
            });
            // Flush before exit so the alert lands in Redis. systemd will
            // restart us after RestartSec=300s (subject to StartLimitBurst).
            std::thread::sleep(std::time::Duration::from_secs(2));
            std::process::exit(2);
        } else if silent_ns >= warn_ns && !self.warn_fired {
            tracing::warn!(
                silent_secs = silent_ns / 1_000_000_000,
                warn_threshold_secs = self.cfg.silence_warn_secs,
                "WsWatchdogActor: WS silent past warn threshold"
            );
            counter!("ws_silent_warn_trips_total").increment(1);
            let _ = self.tx.send(RedisMsg::WsSilenceAlert {
                stream_key:    "ws_watchdog:silence_alert".to_string(),
                ts_ms,
                instrument_id: any_iid,
                silent_secs:   (silent_ns / 1_000_000_000) as u64,
                severity:      "warn".to_string(),
            });
            self.warn_fired = true;
        }
        Ok(())
    }
});

impl WsWatchdogActor {
    pub fn new(
        cfg: &WsWatchdogConfig,
        tx: UnboundedSender<RedisMsg>,
    ) -> anyhow::Result<Self> {
        let instrument_ids: Vec<InstrumentId> = cfg
            .instrument_ids
            .iter()
            .map(|s| InstrumentId::from(s.as_str()))
            .collect();
        let strategy_cfg = StrategyConfig {
            strategy_id: Some(StrategyId::from("WsWatchdog-007")),
            ..Default::default()
        };
        Ok(Self {
            core: StrategyCore::new(strategy_cfg),
            instrument_ids,
            cfg: cfg.clone(),
            tx,
            last_tick_ns: 0,
            warn_fired: false,
        })
    }
}

impl DataActor for WsWatchdogActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        // ParsedTick stream is global (one DataType for all instruments),
        // so a single subscribe covers every instrument that publishes
        // through TickFanoutActor.
        self.subscribe_data(parsed_tick_data_type(), None, None);

        let interval_ns = self.cfg.check_interval_s * 1_000_000_000;
        if let Err(e) = self.clock().set_timer_ns(
            "ws-watchdog-check", interval_ns, None, None, None, None, None,
        ) {
            tracing::warn!(error = %e, "WsWatchdogActor: failed to register check timer");
        }
        tracing::info!(
            instruments        = ?self.instrument_ids,
            check_interval_s   = self.cfg.check_interval_s,
            silence_warn_secs  = self.cfg.silence_warn_secs,
            silence_reconnect  = self.cfg.silence_reconnect_secs,
            "WsWatchdogActor started"
        );
        Ok(())
    }

    fn on_data(&mut self, data: &CustomData) -> anyhow::Result<()> {
        if data.data_type.type_name() != "ParsedTick" {
            return Ok(());
        }
        let Some(pt) = data.data.as_any().downcast_ref::<ParsedTick>() else {
            return Ok(());
        };
        let ts_ns = pt.ts_event.as_u64() as i64;
        self.last_tick_ns = ts_ns;
        // Fresh tick clears the warn-fired latch so a subsequent silence
        // episode triggers a fresh alert rather than getting suppressed.
        self.warn_fired = false;
        Ok(())
    }
}
