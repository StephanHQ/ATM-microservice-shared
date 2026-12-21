//! Cold-wallet sweep actor.
//!
//! Every `sweep_interval_days` (default 7), query the exchange balance
//! and withdraw the excess (above `2 × max_position_size_btc` working
//! capital) to a pre-whitelisted cold address. The goal: a single
//! exchange-insolvency event (or compromised API key) should cost at
//! most one week of trading profits, not the whole account.
//!
//! ## Operator prerequisites
//!
//! Withdrawal is gated on multiple Bybit-side controls that must be
//! configured manually in the Bybit UI **before** enabling this actor:
//!
//! 1. **Whitelist the cold address** under `Account → Withdraw →
//!    Address Management`. Bybit rejects withdrawals to non-whitelisted
//!    addresses (this is by design — the whitelist requires email + 2FA
//!    confirmation to modify).
//! 2. **Create a separate API key** with **only** `Withdraw` permission
//!    enabled (no trading). Use `COLD_WALLET_API_KEY` /
//!    `COLD_WALLET_API_SECRET` env vars (see
//!    `deploy/systemd/secrets.env.example`). Blast-radius hygiene:
//!    a compromised trading key cannot drain the cold wallet, and a
//!    compromised sweeper key cannot trade.
//! 3. **Enable IP whitelist** on the sweeper key for the host IP.
//!
//! ## Bybit REST integration (vendor TODO)
//!
//! Like `position_reconciler.rs`, the actual `/v5/asset/withdraw` call
//! needs a thin Bybit REST helper that signs with the sweeper key. The
//! signing logic lives in `vendor/nautilus-bybit-0.56.0/src/http/`. For
//! the initial iteration this actor:
//!   - Counts down to the sweep interval correctly,
//!   - Logs what it *would* withdraw,
//!   - Publishes a `ColdSweepEvent` with `result="dry_run"` for now.
//! Enabling the real withdraw is a one-line swap once the REST helper
//! lands.

use std::fmt;

use metrics::counter;

use nautilus_common::actor::DataActor;
use nautilus_common::timer::TimeEvent;
use nautilus_model::identifiers::StrategyId;
use tokio::sync::mpsc::UnboundedSender;

use nautilus_trading::{nautilus_strategy, strategy::{Strategy, StrategyConfig, StrategyCore}};

use crate::config::ColdWalletConfig;
use crate::redis_publisher::RedisMsg;

pub struct ColdWalletSweeperActor {
    core: StrategyCore,
    cfg: ColdWalletConfig,
    tx: UnboundedSender<RedisMsg>,
    /// UTC day index of the last sweep attempt (0 = never).
    last_sweep_day: i64,
}

impl fmt::Debug for ColdWalletSweeperActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ColdWalletSweeperActor(enabled={}, cold={}, chain={})",
               self.cfg.enabled, self.cfg.cold_address, self.cfg.chain)
    }
}

nautilus_strategy!(ColdWalletSweeperActor, {
    fn on_time_event(&mut self, event: &TimeEvent) -> anyhow::Result<()> {
        if event.name != "cold-wallet-sweep-check" {
            return Ok(());
        }
        if !self.cfg.enabled {
            return Ok(());
        }
        let now_ns = event.ts_event.as_u64() as i64;
        let ts_ms  = now_ns / 1_000_000;
        let day = now_ns / 86_400_000_000_000_i64;

        // Day-counter gating: a sweep fires once per `sweep_interval_days`,
        // not every check tick.
        let days_since_last = day - self.last_sweep_day;
        if self.last_sweep_day > 0 && days_since_last < self.cfg.sweep_interval_days as i64 {
            return Ok(());
        }

        // Query current BTC balance via Nautilus cache. This is updated
        // from Bybit's account WS subscription by the live exec engine.
        // We iterate venues we care about (currently BYBIT only); the
        // cache exposes `account_for_venue(&venue) -> Option<&AccountAny>`.
        let balance_btc = {
            let cache = self.cache();
            let btc = nautilus_model::types::Currency::BTC();
            let venue = nautilus_model::identifiers::Venue::from("BYBIT");
            match cache.account_for_venue(&venue) {
                Some(account) => account
                    .balance(Some(btc))
                    .map(|b| b.total.as_f64())
                    .unwrap_or(0.0),
                None => 0.0,
            }
        };

        let excess_btc = (balance_btc - self.cfg.working_capital_btc).max(0.0);
        if excess_btc < self.cfg.min_sweep_threshold_btc {
            tracing::info!(
                balance_btc,
                excess_btc,
                threshold = self.cfg.min_sweep_threshold_btc,
                "ColdWalletSweeperActor: nothing to sweep (excess below threshold)"
            );
            self.last_sweep_day = day;
            return Ok(());
        }

        // TODO (vendor): wire to the real Bybit `/v5/asset/withdraw` REST
        // call using `COLD_WALLET_API_KEY` / `COLD_WALLET_API_SECRET` env
        // vars. For now we log + publish a dry-run event so operators
        // can verify scheduling + amounts before flipping the switch.
        let withdraw_btc = excess_btc;   // sweep everything above working capital
        let result = "dry_run: REST call not yet wired".to_string();

        tracing::warn!(
            balance_btc,
            excess_btc,
            withdraw_btc,
            cold_address = %self.cfg.cold_address,
            chain        = %self.cfg.chain,
            "ColdWalletSweeperActor: SWEEP (dry-run) — vendor REST call pending"
        );
        counter!("cold_sweep_attempts_total").increment(1);

        let _ = self.tx.send(RedisMsg::ColdSweepEvent {
            stream_key:    "cold_wallet:sweep".to_string(),
            ts_ms,
            balance_btc,
            excess_btc,
            withdraw_btc,
            cold_address:  self.cfg.cold_address.clone(),
            result,
        });
        self.last_sweep_day = day;
        Ok(())
    }
});

impl ColdWalletSweeperActor {
    pub fn new(
        cfg: &ColdWalletConfig,
        tx: UnboundedSender<RedisMsg>,
    ) -> anyhow::Result<Self> {
        let strategy_cfg = StrategyConfig {
            strategy_id: Some(StrategyId::from("ColdWalletSweeper-005")),
            ..Default::default()
        };
        Ok(Self {
            core: StrategyCore::new(strategy_cfg),
            cfg: cfg.clone(),
            tx,
            last_sweep_day: 0,
        })
    }
}

impl DataActor for ColdWalletSweeperActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        if !self.cfg.enabled {
            tracing::info!("ColdWalletSweeperActor: disabled (enabled=false)");
            return Ok(());
        }
        // Check daily (60s × 60 × 24 = 86,400s). The day-counter inside
        // the handler enforces the actual sweep cadence.
        if let Err(e) = self.clock().set_timer_ns(
            "cold-wallet-sweep-check",
            86_400 * 1_000_000_000u64,
            None, None, None, None, None,
        ) {
            tracing::warn!(error = %e, "ColdWalletSweeperActor: failed to register check timer");
        }
        tracing::info!(
            enabled              = self.cfg.enabled,
            cold_address         = %self.cfg.cold_address,
            chain                = %self.cfg.chain,
            working_capital_btc  = self.cfg.working_capital_btc,
            min_sweep_threshold  = self.cfg.min_sweep_threshold_btc,
            sweep_interval_days  = self.cfg.sweep_interval_days,
            "ColdWalletSweeperActor started"
        );
        Ok(())
    }
}
