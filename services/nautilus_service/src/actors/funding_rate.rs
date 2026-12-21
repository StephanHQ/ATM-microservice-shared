use std::fmt;
use std::sync::{Arc, Mutex};

use nautilus_common::actor::DataActor;
use nautilus_model::data::{CustomData, DataType, TradeTick};
use nautilus_model::enums::PositionSide;
use nautilus_model::identifiers::{InstrumentId, StrategyId};
use nautilus_serialization::arrow::custom::ensure_custom_data_registered;
use nautilus_trading::{
    nautilus_strategy,
    strategy::{Strategy, StrategyConfig, StrategyCore},
};
use tokio::sync::mpsc::UnboundedSender;

use historical_events::FundingRateEvent;
use crate::redis_publisher::RedisMsg;

/// One funding settlement over all open positions. Positive = the strategy paid.
#[derive(Debug, Clone, Copy)]
pub struct FundingPayment {
    pub ts_ns: u64,
    pub btc: f64,
    pub usd: f64,
}

pub struct FundingRateActor {
    core: StrategyCore,
    instrument_ids: Vec<InstrumentId>,
    /// Shared with backtest_runner, which takes the payments off the result.
    payments: Arc<Mutex<Vec<FundingPayment>>>,
    /// Redis sender; Some in live mode, None in backtest.
    tx: Option<UnboundedSender<RedisMsg>>,
    last_price: f64,
}

nautilus_strategy!(FundingRateActor, {});

impl fmt::Debug for FundingRateActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FundingRateActor({:?})", self.instrument_ids)
    }
}

impl FundingRateActor {
    pub fn new(
        instrument_ids: Vec<InstrumentId>,
        payments: Arc<Mutex<Vec<FundingPayment>>>,
        tx: Option<UnboundedSender<RedisMsg>>,
    ) -> anyhow::Result<Self> {
        let strategy_id = StrategyId::from("FundingRateActor-001");
        let strategy_cfg = StrategyConfig {
            strategy_id: Some(strategy_id),
            ..Default::default()
        };
        Ok(Self {
            core: StrategyCore::new(strategy_cfg),
            instrument_ids,
            payments,
            tx,
            last_price: 0.0,
        })
    }
}

impl DataActor for FundingRateActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        ensure_custom_data_registered::<FundingRateEvent>();
        for &iid in &self.instrument_ids.clone() {
            self.subscribe_trades(iid, None, None);
        }
        self.subscribe_data(DataType::new("FundingRateEvent", None, None), None, None);
        tracing::info!(instruments = ?self.instrument_ids, "FundingRateActor started");
        Ok(())
    }

    fn on_trade(&mut self, tick: &TradeTick) -> anyhow::Result<()> {
        self.last_price = f64::from(tick.price);
        Ok(())
    }

    fn on_data(&mut self, data: &CustomData) -> anyhow::Result<()> {
        if data.data_type.type_name() != "FundingRateEvent" {
            return Ok(());
        }
        let event = match data.data.as_any().downcast_ref::<FundingRateEvent>() {
            Some(e) => e,
            None => return Ok(()),
        };
        if !self.instrument_ids.contains(&event.instrument_id) {
            return Ok(());
        }

        let mark_px = if event.mark_price > 0.0 {
            event.mark_price
        } else if self.last_price > 0.0 {
            self.last_price
        } else {
            tracing::warn!(
                instrument = ?event.instrument_id,
                "FundingRateActor: no price available at funding event, skipping"
            );
            return Ok(());
        };

        // For BTCUSD inverse perp: 1 contract = $1 face value.
        //   funding_cost_usd = signed_qty_contracts × rate
        //   funding_cost_btc = funding_cost_usd / mark_px
        // Positive = strategy paid funding (long, positive rate).
        //
        // positions_open() returns borrowed &Position; extract what we need
        // and drop the cache borrow before computing.
        let position_info: Vec<(PositionSide, f64)> = {
            let cache = self.cache();
            cache.positions_open(None, Some(&event.instrument_id), None, None, None)
                .into_iter()
                .map(|pos| (pos.side, pos.quantity.as_f64()))
                .collect()
        };

        let mut total_usd = 0.0_f64;
        for (side, qty) in &position_info {
            let signed_qty: f64 = match side {
                PositionSide::Long  =>  *qty,
                PositionSide::Short => -*qty,
                _ => 0.0,
            };
            total_usd += signed_qty * event.rate;
        }

        if total_usd == 0.0 {
            return Ok(());
        }

        let total_btc = total_usd / mark_px;

        let (cum_btc, cum_usd) = {
            let mut payments = self.payments.lock().unwrap();
            payments.push(FundingPayment {
                ts_ns: event.ts_event.as_u64(),
                btc: total_btc,
                usd: total_usd,
            });
            payments.iter().fold((0.0, 0.0), |(btc, usd), p| (btc + p.btc, usd + p.usd))
        };

        tracing::debug!(
            rate = event.rate,
            mark_px,
            n_positions = position_info.len(),
            cost_btc = total_btc,
            cost_usd = total_usd,
            cum_btc,
            cum_usd,
            "FundingRateActor: funding payment"
        );

        if let Some(tx) = &self.tx {
            let _ = tx.send(RedisMsg::FundingAccrued {
                instrument_id: event.instrument_id.to_string(),
                cost_btc: total_btc,
                cost_usd: total_usd,
                cum_btc,
                cum_usd,
                ts_ms: (event.ts_event.as_u64() / 1_000_000) as i64,
            });
        }
        Ok(())
    }
}
