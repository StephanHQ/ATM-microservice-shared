use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

use metrics::histogram;

use nautilus_common::actor::DataActor;
use nautilus_common::timer::TimeEvent;
use nautilus_model::enums::{OrderSide, PositionSide};
use nautilus_model::events::order::filled::OrderFilled;
use nautilus_model::identifiers::{ClientOrderId, InstrumentId, StrategyId};
use nautilus_model::orders::any::OrderAny;
use nautilus_model::orders::Order;
use nautilus_model::types::{Price, Quantity};
use tokio::sync::mpsc::UnboundedSender;

use nautilus_trading::{nautilus_strategy, strategy::{Strategy, StrategyConfig, StrategyCore, StrategyNative}};

use crate::config::BracketWatchdogConfig;
use crate::redis_publisher::RedisMsg;

pub struct BracketWatchdogActor {
    core: StrategyCore,
    instrument_ids: Vec<InstrumentId>,
    cfg: BracketWatchdogConfig,
    tx: UnboundedSender<RedisMsg>,
    /// Timestamp (ns) of the entry-order fill for each instrument, used to compute
    /// the bracket-completeness latency metric.
    entry_fill_ns: HashMap<InstrumentId, i64>,
    /// Timestamp (ns) when each reduce_only order was first observed without a
    /// matching position (orphan detection grace-period clock).
    orphan_first_seen: HashMap<ClientOrderId, i64>,
}

nautilus_strategy!(BracketWatchdogActor, {
    fn on_time_event(&mut self, event: &TimeEvent) -> anyhow::Result<()> {
        if event.name != "bracket-watchdog-check" {
            return Ok(());
        }
        let now_ns = event.ts_event.as_u64() as i64;
        let ts_ms  = now_ns / 1_000_000;

        for iid in self.instrument_ids.clone() {
            // Collect owned data before dropping the cache Ref.
            let (positions, reduce_only_count, orphan_orders_owned) = {
                let cache = self.cache();

                let positions: Vec<(PositionSide, f64, Quantity)> = cache
                    .positions_open(None, Some(&iid), None, None, None)
                    .into_iter()
                    .map(|p| (p.side, p.avg_px_open, p.quantity))
                    .collect();

                // Clone all reduce_only orders to owned values in one pass.
                // Use into_iter() on Vec<&OrderAny> so each element is &OrderAny,
                // then .clone() returns OrderAny (consistent with CCTR pattern).
                let reduce_only_owned: Vec<OrderAny> = cache
                    .orders_open(None, Some(&iid), None, None, None)
                    .into_iter()
                    .filter(|o| o.is_reduce_only())
                    .map(|o| o.clone())
                    .collect();

                let ro_count = reduce_only_owned.len();
                let orphan_owned = if positions.is_empty() { reduce_only_owned } else { vec![] };

                (positions, ro_count, orphan_owned)
            }; // cache Ref dropped here

            // ── Naked-position check ──────────────────────────────────────────
            for (side, avg_px, qty) in &positions {
                if reduce_only_count < 2 {
                    tracing::error!(
                        iid              = %iid,
                        side             = ?side,
                        reduce_only_count,
                        avg_px,
                        "BracketWatchdogActor: NAKED POSITION — fewer than 2 reduce_only bracket orders"
                    );
                    if self.cfg.auto_repair {
                        self.submit_repair_orders(iid, *side, *avg_px, *qty)?;
                    } else {
                        let _ = self.tx.send(RedisMsg::BracketWatchdogAlert {
                            stream_key:        "bracket_watchdog:naked_position".to_string(),
                            ts_ms,
                            instrument_id:     iid.to_string(),
                            position_side:     format!("{:?}", side),
                            position_qty:      qty.as_f64(),
                            avg_entry:         *avg_px,
                            reduce_only_count,
                        });
                    }
                    // Clear latency tracker — bracket repair/alert resets the clock.
                    self.entry_fill_ns.remove(&iid);
                } else if let Some(fill_ns) = self.entry_fill_ns.remove(&iid) {
                    // Bracket just became complete on this tick — emit latency metric.
                    let latency_ms = (now_ns - fill_ns) / 1_000_000;
                    let _ = self.tx.send(RedisMsg::BracketWatchdogMetrics {
                        stream_key:    "bracket_watchdog:metrics".to_string(),
                        ts_ms,
                        instrument_id: iid.to_string(),
                        latency_ms,
                    });
                    histogram!(crate::metrics::BRACKET_LATENCY_MS).record(latency_ms as f64);
                    tracing::debug!(
                        iid        = %iid,
                        latency_ms,
                        "BracketWatchdogActor: bracket complete"
                    );
                }
            }

            // ── Orphan-order detection ────────────────────────────────────────
            // An orphan is a reduce_only order with no corresponding open position.
            if positions.is_empty() {
                let grace_ns = self.cfg.orphan_cancel_grace_s as i64 * 1_000_000_000;
                let mut to_cancel: Vec<OrderAny> = vec![];

                for order in &orphan_orders_owned {
                    let coid       = order.client_order_id();
                    let first_seen = self.orphan_first_seen.entry(coid).or_insert(now_ns);
                    if now_ns - *first_seen >= grace_ns {
                        tracing::warn!(
                            order_id = %coid,
                            iid      = %iid,
                            "BracketWatchdogActor: canceling orphan reduce_only order after grace period"
                        );
                        to_cancel.push(order.clone());
                    }
                }

                for order in to_cancel {
                    let coid = order.client_order_id();
                    self.cancel_order(coid, None, None)?;
                    self.orphan_first_seen.remove(&coid);
                }

                // Prune stale orphan entries for orders that are no longer open.
                let live_coids: std::collections::HashSet<ClientOrderId> = orphan_orders_owned
                    .iter()
                    .map(|o| o.client_order_id())
                    .collect();
                self.orphan_first_seen.retain(|k, _| live_coids.contains(k));
            } else {
                // Position exists — clear orphan tracking for this instrument's orders.
                for order in &orphan_orders_owned {
                    self.orphan_first_seen.remove(&order.client_order_id());
                }
            }
        }

        Ok(())
    }
});

impl fmt::Debug for BracketWatchdogActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BracketWatchdogActor({:?})", self.instrument_ids)
    }
}

impl BracketWatchdogActor {
    pub fn new(
        cfg: &BracketWatchdogConfig,
        tx: UnboundedSender<RedisMsg>,
    ) -> anyhow::Result<Self> {
        let instrument_ids: Vec<InstrumentId> = cfg
            .instrument_ids
            .iter()
            .map(|s| InstrumentId::from(s.as_str()))
            .collect();

        let strategy_cfg = StrategyConfig {
            strategy_id: Some(StrategyId::from("BracketWatchdog-004")),
            ..Default::default()
        };

        Ok(Self {
            core: StrategyCore::new(strategy_cfg),
            instrument_ids,
            cfg: cfg.clone(),
            tx,
            entry_fill_ns: HashMap::new(),
            orphan_first_seen: HashMap::new(),
        })
    }

    fn submit_repair_orders(
        &mut self,
        iid: InstrumentId,
        side: PositionSide,
        avg_px: f64,
        qty: Quantity,
    ) -> anyhow::Result<()> {
        let close_side = match side {
            PositionSide::Long  => OrderSide::Sell,
            PositionSide::Short => OrderSide::Buy,
            _ => {
                tracing::warn!(iid = %iid, "BracketWatchdogActor: unknown position side, skipping repair");
                return Ok(());
            }
        };

        let (sl_f64, tp_f64) = match side {
            PositionSide::Long => (
                avg_px * (1.0 - self.cfg.emergency_sl_pct),
                avg_px * (1.0 + self.cfg.emergency_tp_pct),
            ),
            PositionSide::Short => (
                avg_px * (1.0 + self.cfg.emergency_sl_pct),
                avg_px * (1.0 - self.cfg.emergency_tp_pct),
            ),
            _ => return Ok(()),
        };

        let prec    = self.cfg.price_precision as usize;
        let sl_price = Price::from_str(&format!("{:.prec$}", sl_f64, prec = prec))
            .map_err(|e| anyhow::anyhow!("BracketWatchdog: SL price parse error: {e}"))?;
        let tp_price = Price::from_str(&format!("{:.prec$}", tp_f64, prec = prec))
            .map_err(|e| anyhow::anyhow!("BracketWatchdog: TP price parse error: {e}"))?;

        tracing::warn!(
            iid        = %iid,
            side       = ?side,
            avg_px,
            sl         = sl_f64,
            tp         = tp_f64,
            "BracketWatchdogActor: submitting emergency repair SL/TP orders"
        );

        // stop_market for SL — reduce_only=true
        let sl_order = self.core.order_factory().stop_market(
            iid, close_side, qty, sl_price,
            None,       // trigger_type
            None,       // time_in_force
            None,       // expire_time
            Some(true), // reduce_only
            None,       // quote_quantity
            None,       // display_qty
            None,       // emulation_trigger
            None,       // trigger_instrument_id
            None,       // exec_algorithm_id
            None,       // exec_algorithm_params
            None,       // tags
            None,       // client_order_id
        );

        // limit for TP — reduce_only=true
        let tp_order = self.core.order_factory().limit(
            iid, close_side, qty, tp_price,
            None,       // time_in_force
            None,       // expire_time
            None,       // post_only
            Some(true), // reduce_only
            None,       // quote_quantity
            None,       // display_qty
            None,       // emulation_trigger
            None,       // trigger_instrument_id
            None,       // exec_algorithm_id
            None,       // exec_algorithm_params
            None,       // tags
            None,       // client_order_id
        );

        self.submit_order(sl_order, None, None, None)?;
        self.submit_order(tp_order, None, None, None)?;

        Ok(())
    }
}

impl DataActor for BracketWatchdogActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        for &iid in &self.instrument_ids.clone() {
            self.subscribe_order_fills(iid);
        }

        let interval_ns = self.cfg.check_interval_s * 1_000_000_000;
        if let Err(e) = self.clock().set_timer_ns(
            "bracket-watchdog-check", interval_ns, None, None, None, None, None,
        ) {
            tracing::warn!(error = %e, "BracketWatchdogActor: failed to register check timer");
        }

        tracing::info!(
            instruments      = ?self.instrument_ids,
            check_interval_s = self.cfg.check_interval_s,
            auto_repair      = self.cfg.auto_repair,
            "BracketWatchdogActor started"
        );
        Ok(())
    }

    fn on_order_filled(&mut self, fill: &OrderFilled) -> anyhow::Result<()> {
        let iid = fill.instrument_id;
        if !self.instrument_ids.contains(&iid) {
            return Ok(());
        }

        let ts_ns = fill.ts_event.as_u64() as i64;

        // Check whether a position exists after this fill.
        // If yes → opening fill; start the bracket-completeness latency clock.
        // If no  → closing fill; clear the clock.
        let has_position = {
            let cache = self.cache();
            !cache.positions_open(None, Some(&iid), None, None, None).is_empty()
        };

        if has_position {
            self.entry_fill_ns.entry(iid).or_insert(ts_ns);
        } else {
            self.entry_fill_ns.remove(&iid);
        }

        Ok(())
    }
}
