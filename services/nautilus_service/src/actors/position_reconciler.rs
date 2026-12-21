//! Position reconciliation alarm.
//!
//! `LiveExecEngineConfig` in `main.rs` already enables Nautilus's built-in
//! reconciliation (vendored in `nautilus-execution`) which queries Bybit
//! at startup and reconciles missing fills/positions into the local cache.
//! What's missing is a **runtime alarm** — if the cache and the broker
//! drift apart by more than `reconcile_alarm_pct` (default 0.1% of
//! quantity) at any point during the run, that's a serious bug we must
//! halt the bot for.
//!
//! This actor polls Bybit every `reconcile_interval_secs` (default 60s)
//! and compares `cache.positions_open()` against the broker side. On
//! mismatch it:
//!   - Trips `RiskGuardActor::kill_switch` with `manual_reset_required`
//!     so an operator must clear it deliberately.
//!   - Emits a `ReconcileMismatch` Redis alert with both quantities.
//!
//! ## Bybit REST integration (vendor TODO)
//!
//! Calling `GET /v5/position/list?category=inverse&symbol=BTCUSD` from
//! within an `on_time_event` is non-trivial because the vendored
//! `nautilus-bybit` REST client lives behind the LiveNode and isn't
//! ergonomically exposed for ad-hoc actor calls. The two viable paths:
//!
//! 1. **Subscribe to Bybit's account-position WS stream** (preferred —
//!    no REST, no rate limits). Vendor support is uncertain in 0.56;
//!    needs a probe.
//! 2. **Build a small Bybit REST helper module** that signs and submits
//!    `/v5/position/list`. The signing logic is in
//!    `vendor/nautilus-bybit-0.56.0/src/http/...` — reuse it.
//!
//! For the first deployment iteration this actor logs every check and
//! emits a heartbeat metric so an operator at least sees the loop is
//! alive; the actual broker-fetch step is gated behind a config flag
//! and marked TODO until vendor path #1 or #2 is wired.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use metrics::{counter, gauge};

use nautilus_common::actor::DataActor;
use nautilus_common::timer::TimeEvent;
use nautilus_model::identifiers::{InstrumentId, StrategyId};
use tokio::sync::mpsc::UnboundedSender;

use nautilus_trading::{nautilus_strategy, strategy::{Strategy, StrategyConfig, StrategyCore}};

use crate::config::RiskGuardActorConfig;
use crate::redis_publisher::RedisMsg;

pub struct PositionReconcilerActor {
    core: StrategyCore,
    instrument_ids: Vec<InstrumentId>,
    cfg: RiskGuardActorConfig,
    tx: UnboundedSender<RedisMsg>,
    /// Shared kill-switch from `RiskGuardActor`. Tripped on any reconcile
    /// mismatch over the alarm threshold.
    kill_switch: Arc<AtomicBool>,
    /// Last-observed broker-side position quantity per instrument (filled
    /// by the broker-fetch path once it lands).
    broker_qty: HashMap<InstrumentId, f64>,
}

impl fmt::Debug for PositionReconcilerActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PositionReconcilerActor({:?})", self.instrument_ids)
    }
}

nautilus_strategy!(PositionReconcilerActor, {
    fn on_time_event(&mut self, event: &TimeEvent) -> anyhow::Result<()> {
        if event.name != "position-reconciler-check" {
            return Ok(());
        }
        let now_ns = event.ts_event.as_u64() as i64;
        let ts_ms  = now_ns / 1_000_000;

        // Snapshot cache-side positions.
        let cache_positions: HashMap<InstrumentId, f64> = {
            let cache = self.cache();
            self.instrument_ids
                .iter()
                .map(|iid| {
                    let qty: f64 = cache
                        .positions_open(None, Some(iid), None, None, None)
                        .into_iter()
                        .map(|p| p.quantity.as_f64() * if p.side == nautilus_model::enums::PositionSide::Short { -1.0 } else { 1.0 })
                        .sum();
                    (*iid, qty)
                })
                .collect()
        };

        // TODO (vendor): replace this stub with a real Bybit REST/WS pull.
        // For now we publish a heartbeat so operators can see the loop
        // is alive and trip the kill switch only when the broker_qty map
        // is populated (which an out-of-band feeder can do).
        gauge!("position_reconciler_heartbeat_ts_ms").set(ts_ms as f64);

        for (iid, cache_qty) in &cache_positions {
            let Some(broker_qty) = self.broker_qty.get(iid).copied() else {
                continue;          // no broker snapshot yet, skip
            };
            let denom = cache_qty.abs().max(broker_qty.abs()).max(1.0);
            let mismatch_pct = (cache_qty - broker_qty).abs() / denom;
            if mismatch_pct > self.cfg.reconcile_alarm_pct {
                tracing::error!(
                    iid = %iid,
                    cache_qty,
                    broker_qty,
                    mismatch_pct,
                    "PositionReconcilerActor: MISMATCH — tripping kill switch (manual reset required)"
                );
                counter!(
                    "position_reconciler_mismatch_trips_total",
                    "iid" => iid.to_string()
                ).increment(1);
                let _ = self.tx.send(RedisMsg::ReconcileMismatch {
                    stream_key:    "risk_guard:reconcile_mismatch".to_string(),
                    ts_ms,
                    instrument_id: iid.to_string(),
                    cache_qty:     *cache_qty,
                    broker_qty,
                    mismatch_pct,
                });
                // Set kill switch directly. `RiskGuardActor` reads the
                // same `Arc<AtomicBool>` and will skip its own reset on
                // day rollover because reconcile mismatches require
                // operator-initiated `risk_guard:reset` to clear.
                self.kill_switch.store(true, Ordering::SeqCst);
                gauge!(crate::metrics::KILL_SWITCH_ACTIVE).set(1.0);
            }
        }
        Ok(())
    }
});

impl PositionReconcilerActor {
    pub fn new(
        cfg: &RiskGuardActorConfig,
        tx: UnboundedSender<RedisMsg>,
        kill_switch: Arc<AtomicBool>,
    ) -> anyhow::Result<Self> {
        let instrument_ids: Vec<InstrumentId> = cfg
            .instrument_ids
            .iter()
            .map(|s| InstrumentId::from(s.as_str()))
            .collect();
        let strategy_cfg = StrategyConfig {
            strategy_id: Some(StrategyId::from("PositionReconciler-006")),
            ..Default::default()
        };
        Ok(Self {
            core: StrategyCore::new(strategy_cfg),
            instrument_ids,
            cfg: cfg.clone(),
            tx,
            kill_switch,
            broker_qty: HashMap::new(),
        })
    }

    /// Externally-injected broker-side position snapshot. Wire this from
    /// a Bybit WS account-stream subscription or a REST poller in
    /// `main.rs` once the vendor integration is finalised.
    pub fn update_broker_qty(&mut self, iid: InstrumentId, qty: f64) {
        self.broker_qty.insert(iid, qty);
    }
}

impl DataActor for PositionReconcilerActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        if self.cfg.reconcile_interval_secs == 0 {
            tracing::info!("PositionReconcilerActor: disabled (reconcile_interval_secs=0)");
            return Ok(());
        }
        let interval_ns = self.cfg.reconcile_interval_secs * 1_000_000_000;
        if let Err(e) = self.clock().set_timer_ns(
            "position-reconciler-check", interval_ns, None, None, None, None, None,
        ) {
            tracing::warn!(error = %e, "PositionReconcilerActor: failed to register check timer");
        }
        tracing::info!(
            instruments         = ?self.instrument_ids,
            interval_secs       = self.cfg.reconcile_interval_secs,
            alarm_pct           = self.cfg.reconcile_alarm_pct,
            "PositionReconcilerActor started"
        );
        Ok(())
    }
}
