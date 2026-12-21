use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use nautilus_common::actor::DataActor;
use nautilus_model::data::TradeTick;
use nautilus_model::enums::PositionSide;
use nautilus_model::identifiers::{InstrumentId, StrategyId};
use nautilus_trading::{
    nautilus_strategy,
    strategy::{Strategy, StrategyConfig, StrategyCore},
};

/// Simulates exchange liquidation in backtest by force-closing any open position
/// when the estimated account equity falls below the maintenance margin requirement.
///
/// Liquidation condition (BTCUSD-INVERSE cross-margin):
///   equity_btc = initial_balance_btc + Σ unrealized_pnl_btc
///   maintenance_req_btc = maintenance_margin_pct × Σ (qty_contracts / mark_price)
///   Liquidate when: equity_btc < maintenance_req_btc
///
/// Unrealized PnL approximation (inverse perp, first-order):
///   long:  upnl_btc = qty × (1/entry_price − 1/mark_price)
///   short: upnl_btc = qty × (1/mark_price − 1/entry_price)
pub struct LiquidationGuardActor {
    core: StrategyCore,
    instrument_id: InstrumentId,
    /// 0.5% cross-margin maintenance margin for Bybit BTCUSD-INVERSE.
    maintenance_margin_pct: f64,
    /// Tick buffer below the theoretical bankruptcy price (unused in the current
    /// close_all_positions path, preserved for future limit-order liquidations).
    #[allow(dead_code)]
    liq_buffer_ticks: f64,
    /// Shared with backtest_runner to populate BacktestStats.liquidations.
    counter: Arc<AtomicU64>,
    /// Starting BTC balance for the account — used as the equity baseline.
    /// Must match SimulatedVenueConfig::starting_balances.
    initial_balance_btc: f64,
}

nautilus_strategy!(LiquidationGuardActor, {});

impl fmt::Debug for LiquidationGuardActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "LiquidationGuardActor({}, mm={:.4}%)",
            self.instrument_id,
            self.maintenance_margin_pct * 100.0,
        )
    }
}

impl LiquidationGuardActor {
    pub fn new(
        instrument_id: InstrumentId,
        maintenance_margin_pct: f64,
        liq_buffer_ticks: f64,
        counter: Arc<AtomicU64>,
    ) -> anyhow::Result<Self> {
        let strategy_id = StrategyId::from("LiquidationGuardActor-002");
        let strategy_cfg = StrategyConfig {
            strategy_id: Some(strategy_id),
            ..Default::default()
        };
        Ok(Self {
            core: StrategyCore::new(strategy_cfg),
            instrument_id,
            maintenance_margin_pct,
            liq_buffer_ticks,
            counter,
            initial_balance_btc: 1.0,
        })
    }
}

impl DataActor for LiquidationGuardActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        self.subscribe_trades(self.instrument_id, None, None);
        tracing::info!(
            instrument = %self.instrument_id,
            maintenance_margin_pct = self.maintenance_margin_pct,
            "LiquidationGuardActor started"
        );
        Ok(())
    }

    fn on_trade(&mut self, tick: &TradeTick) -> anyhow::Result<()> {
        let mark_price = f64::from(tick.price);
        if mark_price <= 0.0 {
            return Ok(());
        }

        // Extract position geometry; drop cache borrow before calling close_all_positions.
        let positions: Vec<(PositionSide, f64, f64)> = {
            let cache = self.cache();
            cache
                .positions_open(None, Some(&self.instrument_id), None, None, None)
                .into_iter()
                .map(|p| (p.side, p.quantity.as_f64(), f64::from(p.avg_px_open)))
                .collect()
        };

        if positions.is_empty() {
            return Ok(());
        }

        // Compute per-position unrealized PnL and maintenance margin requirement.
        let mut total_upnl_btc: f64 = 0.0;
        let mut total_maintenance_btc: f64 = 0.0;

        for (side, qty, entry_price) in &positions {
            if *entry_price <= 0.0 {
                continue;
            }
            // BTCUSD-INVERSE: 1 contract = $1 USD face value.
            // upnl (BTC) = qty × (1/entry − 1/mark) for long
            let upnl = match side {
                PositionSide::Long  => qty * (1.0 / entry_price - 1.0 / mark_price),
                PositionSide::Short => qty * (1.0 / mark_price - 1.0 / entry_price),
                _ => 0.0,
            };
            total_upnl_btc += upnl;
            total_maintenance_btc += self.maintenance_margin_pct * qty / mark_price;
        }

        let equity_btc = self.initial_balance_btc + total_upnl_btc;

        if equity_btc < total_maintenance_btc {
            let prev_count = self.counter.fetch_add(1, AtomicOrdering::Relaxed);
            tracing::warn!(
                instrument = %self.instrument_id,
                equity_btc,
                maintenance_req_btc = total_maintenance_btc,
                mark_price,
                liquidation_n = prev_count + 1,
                "LiquidationGuardActor: equity below maintenance margin — force-closing",
            );
            self.close_all_positions(
                self.instrument_id,
                None, None, None, None, None, None,
            )?;
        }

        Ok(())
    }
}
