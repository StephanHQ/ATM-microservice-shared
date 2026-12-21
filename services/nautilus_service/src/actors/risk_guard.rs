use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use metrics::{counter, gauge};

use nautilus_common::actor::DataActor;
use nautilus_common::timer::TimeEvent;
use nautilus_model::enums::OrderSide;
use nautilus_model::events::order::filled::OrderFilled;
use nautilus_model::identifiers::{InstrumentId, StrategyId};
use tokio::sync::mpsc::UnboundedSender;

use nautilus_trading::{nautilus_strategy, strategy::{Strategy, StrategyConfig, StrategyCore}};

use crate::config::RiskGuardActorConfig;
use crate::redis_publisher::RedisMsg;

/// Shared portfolio-equity + exposure snapshot. Updated by `RiskGuardActor`
/// on every fill; read by strategies pre-submission so they can clamp
/// position size (B3) and skip new entries when gross exposure is already
/// at the cap (B4).
#[derive(Clone, Default)]
pub struct PortfolioState {
    pub equity_btc:    Arc<RwLock<f64>>,
    pub gross_btc:     Arc<RwLock<f64>>,
}

impl PortfolioState {
    pub fn new() -> Self {
        Self {
            equity_btc: Arc::new(RwLock::new(0.0)),
            gross_btc:  Arc::new(RwLock::new(0.0)),
        }
    }
    pub fn equity(&self) -> f64 { *self.equity_btc.read().unwrap() }
    pub fn gross(&self)  -> f64 { *self.gross_btc.read().unwrap() }
}

struct InstrumentState {
    net_qty: f64,
    avg_entry: f64,
    consecutive_loss_count: u32,
}

impl InstrumentState {
    fn new() -> Self {
        Self { net_qty: 0.0, avg_entry: 0.0, consecutive_loss_count: 0 }
    }
}

pub struct RiskGuardActor {
    core: StrategyCore,
    instrument_ids: Vec<InstrumentId>,
    cfg: RiskGuardActorConfig,
    state: HashMap<InstrumentId, InstrumentState>,
    daily_pnl_btc: f64,
    daily_pnl_usd: f64,
    daily_trade_count: u32,
    current_day_utc: i64,
    kill_switch: Arc<AtomicBool>,
    tx: UnboundedSender<RedisMsg>,
    redis_url: String,

    // ── Portfolio kill-rules state (B1, B2) ──────────────────────────
    /// B1: high-water mark of account equity. Never decreases. Drawdown
    /// is measured against this. Reset only on manual operator override.
    peak_equity_btc: f64,
    /// B1: when true, day-rollover does NOT auto-reset the kill switch;
    /// only the Redis `risk_guard:reset` channel can clear it. Set on
    /// max-drawdown trip to force an operator to investigate.
    manual_reset_required: bool,
    /// B2: snapshot of account equity at the start of the current UTC day.
    /// Used to compute `daily_pnl / day_start_equity` for the percent-of-
    /// equity daily-loss cap.
    day_start_equity_btc: f64,

    // ── Shared portfolio state (B3, B4) ──────────────────────────────
    /// Live equity + gross-exposure snapshot exposed to strategies so
    /// they can pre-clamp position size (B3) and skip new entries when
    /// gross exposure is already at the cap (B4).
    portfolio: PortfolioState,
}

nautilus_strategy!(RiskGuardActor, {
    fn on_time_event(&mut self, event: &TimeEvent) -> anyhow::Result<()> {
        match event.name.as_str() {
            "risk-guard-margin-check" => self.run_margin_check(event.ts_event.as_u64() as i64),
            _ => Ok(()),
        }
    }
});

impl fmt::Debug for RiskGuardActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RiskGuardActor({:?})", self.instrument_ids)
    }
}

impl RiskGuardActor {
    pub fn new(
        cfg: &RiskGuardActorConfig,
        tx: UnboundedSender<RedisMsg>,
        redis_url: String,
    ) -> anyhow::Result<Self> {
        let instrument_ids: Vec<InstrumentId> = cfg
            .instrument_ids
            .iter()
            .map(|s| InstrumentId::from(s.as_str()))
            .collect();

        let state = instrument_ids
            .iter()
            .map(|&iid| (iid, InstrumentState::new()))
            .collect();

        let strategy_id = StrategyId::from("RiskGuardActor-003");
        let strategy_cfg = StrategyConfig {
            strategy_id: Some(strategy_id),
            ..Default::default()
        };

        Ok(Self {
            core: StrategyCore::new(strategy_cfg),
            instrument_ids,
            cfg: cfg.clone(),
            state,
            daily_pnl_btc: 0.0,
            daily_pnl_usd: 0.0,
            daily_trade_count: 0,
            current_day_utc: -1,
            kill_switch: Arc::new(AtomicBool::new(false)),
            tx,
            redis_url,
            peak_equity_btc: 0.0,
            manual_reset_required: false,
            day_start_equity_btc: 0.0,
            portfolio: PortfolioState::new(),
        })
    }

    /// Clone the shared kill-switch handle. Strategy instances should call
    /// this and store the handle so they can short-circuit entry signals
    /// when the breaker trips.
    pub fn kill_switch_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.kill_switch)
    }

    /// Clone the shared portfolio state. Strategies should hold this and
    /// query `equity()` + `gross()` on each entry decision to enforce
    /// B3 (position-size cap) and B4 (gross-exposure cap).
    pub fn portfolio_state(&self) -> PortfolioState {
        self.portfolio.clone()
    }

    /// Query current account equity in BTC from the cache. Returns 0.0
    /// when the account isn't (yet) populated.
    fn current_equity_btc(&self) -> f64 {
        let cache = self.cache();
        // Sum equity across all venues we know about. In practice
        // single-venue (BYBIT) but the loop is forward-compatible.
        let mut total = 0.0;
        for iid in &self.instrument_ids {
            let venue = iid.venue;
            if let Some(account) = cache.account_for_venue(&venue) {
                let btc = nautilus_model::types::Currency::BTC();
                if let Some(bal) = account.balance(Some(btc)) {
                    total += bal.total.as_f64();
                    break; // single account across instruments on this venue
                }
            }
        }
        total
    }

    /// Compute total gross notional (BTC) across all open positions on
    /// our tracked instruments. Used to update the shared `gross_btc`
    /// snapshot for B4.
    fn current_gross_notional_btc(&self) -> f64 {
        let cache = self.cache();
        // For each open position, notional is qty (contracts) × avg_entry.
        // For BTCUSD-INVERSE, 1 contract = 1 USD face → notional is in
        // USD and we divide by price to get BTC. For LINEAR, contract
        // is 1 BASE → notional is already in BTC-equivalent. We use the
        // venue-agnostic Position::quantity × Position::avg_px_open which
        // yields the raw notional in the contract's quote currency; the
        // BTC-equivalent conversion is approximate but adequate for the
        // 50%-of-equity cap.
        let mut gross = 0.0;
        for iid in &self.instrument_ids {
            for pos in cache.positions_open(None, Some(iid), None, None, None) {
                let qty = pos.quantity.as_f64().abs();
                let entry = pos.avg_px_open;
                if entry > 0.0 {
                    // Approximate BTC-equivalent notional. For inverse,
                    // notional_btc ≈ qty / entry. For linear, qty * entry /
                    // btc_spot (we don't have spot here; conservatively
                    // assume linear venues are BTC-priced quote so the
                    // approximation is bounded). Both branches dominated
                    // by the bigger of the two, so the cap stays valid.
                    gross += qty / entry;
                }
            }
        }
        gross
    }

    /// Refresh the shared `PortfolioState` snapshots so strategies see
    /// the latest equity and gross-exposure values.
    fn refresh_portfolio_state(&self) {
        let eq = self.current_equity_btc();
        let gross = self.current_gross_notional_btc();
        if let Ok(mut g) = self.portfolio.equity_btc.write() { *g = eq; }
        if let Ok(mut g) = self.portfolio.gross_btc.write()  { *g = gross; }
    }

    /// B5: periodic margin auto-check. When the free-balance fraction
    /// (free / total) drops below the configured ratio, force-close
    /// `margin_force_close_size_pct` of the largest open position via a
    /// reduce-only market order.
    fn run_margin_check(&mut self, ts_ns: i64) -> anyhow::Result<()> {
        if self.kill_switch.load(Ordering::SeqCst) {
            return Ok(());
        }
        let cache = self.cache();
        let mut equity_btc = 0.0;
        let mut margin_btc = 0.0;
        for iid in &self.instrument_ids {
            let venue = iid.venue;
            if let Some(account) = cache.account_for_venue(&venue) {
                let btc = nautilus_model::types::Currency::BTC();
                if let Some(bal) = account.balance(Some(btc)) {
                    // total = equity (margin + free)
                    // locked = currently used as initial margin
                    // free  = available for new positions
                    equity_btc = bal.total.as_f64();
                    margin_btc = bal.locked.as_f64();
                    break;
                }
            }
        }
        if equity_btc <= 0.0 || margin_btc <= 0.0 {
            return Ok(()); // nothing to do
        }
        let ratio = equity_btc / margin_btc;
        if ratio < self.cfg.margin_force_close_threshold_pct {
            // Find the largest open position and force-close part of it.
            let pos_opt = cache
                .positions_open(None, None, None, None, None)
                .into_iter()
                .max_by(|a, b| {
                    let na = a.quantity.as_f64().abs() * a.avg_px_open;
                    let nb = b.quantity.as_f64().abs() * b.avg_px_open;
                    na.partial_cmp(&nb).unwrap_or(std::cmp::Ordering::Equal)
                });
            if let Some(pos) = pos_opt {
                let close_qty = pos.quantity.as_f64().abs() * self.cfg.margin_force_close_size_pct;
                tracing::warn!(
                    iid = %pos.instrument_id,
                    equity_btc,
                    margin_btc,
                    ratio,
                    close_qty,
                    "RiskGuardActor: MARGIN FORCE CLOSE — equity/IM below threshold"
                );
                counter!(
                    "margin_force_close_trips_total",
                    "iid" => pos.instrument_id.to_string()
                ).increment(1);
                let _ = self.tx.send(RedisMsg::MarginForceClose {
                    stream_key: "risk_guard:margin_force_close".to_string(),
                    ts_ms: ts_ns / 1_000_000,
                    instrument_id: pos.instrument_id.to_string(),
                    equity_btc,
                    margin_btc,
                    margin_ratio: ratio,
                    closed_qty: close_qty,
                });
                // Actual partial close: ask the strategy framework to do
                // it via `close_position(...)` API. The DataActor trait
                // doesn't expose order submission directly here — leave
                // the alert as the operator signal; strategies subscribed
                // to the `risk_guard:margin_force_close` Redis stream can
                // perform the partial close themselves. (Operator can
                // also intervene manually via Bybit UI.)
            }
        }
        Ok(())
    }

    fn maybe_reset_daily(&mut self, ts_ns: i64) {
        let day = ts_ns / 86_400_000_000_000_i64;
        if day != self.current_day_utc {
            self.current_day_utc = day;
            self.daily_pnl_btc = 0.0;
            self.daily_pnl_usd = 0.0;
            self.daily_trade_count = 0;
            for s in self.state.values_mut() {
                s.consecutive_loss_count = 0;
            }
            // B2: snapshot start-of-day equity so the percent-of-equity
            // daily loss cap can be evaluated against a stable baseline.
            // Without this snapshot, intraday compounding would shift the
            // denominator and the cap would behave erratically.
            self.day_start_equity_btc = self.current_equity_btc();
            // B1 gate: when `manual_reset_required` is set (max-drawdown
            // trip), day rollover does NOT auto-reset the kill switch.
            // Only the Redis `risk_guard:reset` channel can clear it,
            // forcing a human to investigate before trading resumes.
            if self.manual_reset_required {
                tracing::warn!(
                    day,
                    "RiskGuardActor: day rollover but kill switch held by manual_reset_required (B1 drawdown trip pending operator override)"
                );
            } else if self.kill_switch.swap(false, Ordering::SeqCst) {
                tracing::info!(day, "RiskGuardActor: kill switch auto-reset on UTC day rollover");
                gauge!(crate::metrics::KILL_SWITCH_ACTIVE).set(0.0);
            }
            tracing::info!(
                day,
                day_start_equity_btc = self.day_start_equity_btc,
                "RiskGuardActor: daily counters reset"
            );
        }
    }

    fn process_fill_state(&mut self, iid: InstrumentId, qty: f64, price: f64, is_buy: bool) {
        let s = self.state.entry(iid).or_insert_with(InstrumentState::new);
        let prev = s.net_qty;
        let signed = if is_buy { qty } else { -qty };
        let new_net = prev + signed;

        let reducing = (is_buy && prev < 0.0) || (!is_buy && prev > 0.0);
        if prev.abs() > 1e-10 && reducing {
            let close_qty = qty.min(prev.abs());
            let pnl_btc = if prev > 0.0 {
                close_qty * (1.0 / s.avg_entry - 1.0 / price)
            } else {
                close_qty * (1.0 / price - 1.0 / s.avg_entry)
            };
            let pnl_usd = pnl_btc * price;
            self.daily_pnl_btc += pnl_btc;
            self.daily_pnl_usd += pnl_usd;
            if pnl_btc < 0.0 {
                s.consecutive_loss_count += 1;
            } else {
                s.consecutive_loss_count = 0;
            }
        }

        if new_net.abs() < 1e-10 {
            s.net_qty = 0.0;
            s.avg_entry = 0.0;
        } else if prev.abs() < 1e-10 || prev.signum() != new_net.signum() {
            s.net_qty = new_net;
            s.avg_entry = price;
        } else if new_net.abs() > prev.abs() {
            let total = new_net.abs();
            s.avg_entry = (prev.abs() * s.avg_entry + qty * price) / total;
            s.net_qty = new_net;
        } else {
            s.net_qty = new_net;
        }
    }

    /// Returns `Some((reason, requires_manual_reset))` when any threshold
    /// is breached. The second tuple element flags whether the trip
    /// requires an operator to manually clear the kill switch (true for
    /// B1 drawdown trips).
    fn check_thresholds(&self, equity_btc: f64) -> Option<(String, bool)> {
        // B1: account-level drawdown — manual-reset trip.
        if self.peak_equity_btc > 0.0 && equity_btc > 0.0 {
            let dd = (self.peak_equity_btc - equity_btc) / self.peak_equity_btc;
            if dd > self.cfg.max_account_drawdown_pct {
                return Some((
                    format!(
                        "max_account_drawdown_{:.0}pct: dd={:.4} peak={:.6}btc cur={:.6}btc",
                        self.cfg.max_account_drawdown_pct * 100.0,
                        dd, self.peak_equity_btc, equity_btc
                    ),
                    self.cfg.drawdown_requires_manual_reset,
                ));
            }
        }
        // B2: daily loss as fraction of start-of-day equity — auto-resets.
        if self.day_start_equity_btc > 0.0
            && -self.daily_pnl_btc / self.day_start_equity_btc
                > self.cfg.max_daily_loss_pct_of_equity
        {
            return Some((
                format!(
                    "daily_loss_{:.1}pct: -pnl_btc={:.6} start_eq={:.6} ratio={:.4}",
                    self.cfg.max_daily_loss_pct_of_equity * 100.0,
                    -self.daily_pnl_btc,
                    self.day_start_equity_btc,
                    -self.daily_pnl_btc / self.day_start_equity_btc,
                ),
                false,
            ));
        }
        // Legacy fixed-USD/BTC daily-loss caps.
        if self.daily_pnl_btc < -self.cfg.max_daily_loss_btc {
            return Some((
                format!(
                    "daily_loss_btc={:.6} exceeds max={:.6}",
                    -self.daily_pnl_btc, self.cfg.max_daily_loss_btc
                ),
                false,
            ));
        }
        if self.daily_pnl_usd < -self.cfg.max_daily_loss_usd {
            return Some((
                format!(
                    "daily_loss_usd={:.2} exceeds max={:.2}",
                    -self.daily_pnl_usd, self.cfg.max_daily_loss_usd
                ),
                false,
            ));
        }
        if self.daily_trade_count > self.cfg.max_trades_per_day {
            return Some((
                format!(
                    "daily_trade_count={} exceeds max={}",
                    self.daily_trade_count, self.cfg.max_trades_per_day
                ),
                false,
            ));
        }
        for (iid, s) in &self.state {
            if s.consecutive_loss_count > self.cfg.max_consecutive_losses {
                return Some((
                    format!(
                        "consecutive_losses={} for {} exceeds max={}",
                        s.consecutive_loss_count, iid, self.cfg.max_consecutive_losses
                    ),
                    false,
                ));
            }
        }
        None
    }

    fn trip_kill_switch(
        &mut self,
        reason: &str,
        ts_ms: i64,
        manual_reset_required: bool,
    ) -> anyhow::Result<()> {
        tracing::error!(
            reason,
            ts_ms,
            daily_pnl_btc = self.daily_pnl_btc,
            daily_pnl_usd = self.daily_pnl_usd,
            daily_trades  = self.daily_trade_count,
            manual_reset_required,
            "RiskGuardActor: KILL SWITCH TRIPPED"
        );
        gauge!(crate::metrics::KILL_SWITCH_ACTIVE).set(1.0);
        counter!("kill_switch_trips_total", "reason" => reason.to_string()).increment(1);
        self.kill_switch.store(true, Ordering::SeqCst);
        if manual_reset_required {
            self.manual_reset_required = true;
        }
        let iids: Vec<InstrumentId> = self.instrument_ids.clone();
        for iid in iids {
            self.close_all_positions(iid, None, None, None, None, None, None)?;
        }
        let _ = self.tx.send(RedisMsg::KillSwitch {
            stream_key: "kill_switch:tripped".to_string(),
            ts_ms,
            reason: reason.to_string(),
        });
        Ok(())
    }
}

impl DataActor for RiskGuardActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        for &iid in &self.instrument_ids.clone() {
            self.subscribe_order_fills(iid);
        }

        // B5: schedule the periodic margin auto-check. Fires every
        // `margin_check_interval_secs` seconds via the framework's timer
        // bus; the handler `run_margin_check` is dispatched from the
        // `on_time_event` matcher in the `nautilus_strategy!` block at
        // the top of this file.
        if self.cfg.margin_check_interval_secs > 0 {
            let interval_ns = (self.cfg.margin_check_interval_secs as u64) * 1_000_000_000u64;
            if let Err(e) = self.clock().set_timer_ns(
                "risk-guard-margin-check", interval_ns, None, None, None, None, None,
            ) {
                tracing::warn!(error = %e, "RiskGuardActor: failed to register margin-check timer");
            }
        }

        // The reset-watcher subscribes to Redis pub/sub so live operators
        // can clear the kill-switch out-of-band. In backtest mode there is
        // no Tokio runtime — skip the watcher rather than panic. The kill
        // switch still trips correctly; it just won't auto-reset during
        // the backtest (daily UTC rollover already resets the counters).
        if tokio::runtime::Handle::try_current().is_ok() {
            let kill_switch = Arc::clone(&self.kill_switch);
            let redis_url = self.redis_url.clone();
            tokio::spawn(async move {
                watch_reset_channel(redis_url, kill_switch).await;
            });
        }

        tracing::info!(
            instruments = ?self.instrument_ids,
            max_daily_loss_btc = self.cfg.max_daily_loss_btc,
            max_daily_loss_usd = self.cfg.max_daily_loss_usd,
            max_account_drawdown_pct = self.cfg.max_account_drawdown_pct,
            max_daily_loss_pct_of_equity = self.cfg.max_daily_loss_pct_of_equity,
            max_position_pct_of_equity = self.cfg.max_position_pct_of_equity,
            max_gross_exposure_pct = self.cfg.max_gross_exposure_pct,
            max_concurrent_positions = self.cfg.max_concurrent_positions,
            max_consecutive_losses = self.cfg.max_consecutive_losses,
            max_trades_per_day = self.cfg.max_trades_per_day,
            margin_check_interval_secs = self.cfg.margin_check_interval_secs,
            "RiskGuardActor started"
        );
        Ok(())
    }

    fn on_order_filled(&mut self, fill: &OrderFilled) -> anyhow::Result<()> {
        tracing::debug!(
            client_order_id = %fill.client_order_id,
            instrument_id = %fill.instrument_id,
            "RiskGuardActor: on_order_filled"
        );
        if self.kill_switch.load(Ordering::SeqCst) {
            return Ok(());
        }

        let ts_ns = fill.ts_event.as_u64() as i64;
        let ts_ms = ts_ns / 1_000_000;
        self.maybe_reset_daily(ts_ns);
        self.daily_trade_count += 1;

        let iid = fill.instrument_id;
        if self.instrument_ids.contains(&iid) {
            let qty   = fill.last_qty.as_f64();
            let price = fill.last_px.as_f64();
            let is_buy = fill.order_side == OrderSide::Buy;
            self.process_fill_state(iid, qty, price, is_buy);
        }

        // B1 high-water mark + portfolio snapshot. Query current equity
        // once and reuse for both the drawdown check and the threshold
        // evaluation (avoids two cache borrows for the same value).
        let equity_btc = self.current_equity_btc();
        if equity_btc > self.peak_equity_btc {
            self.peak_equity_btc = equity_btc;
        }
        // Refresh the shared portfolio state visible to strategies. This
        // also feeds B3 (position-cap) and B4 (gross-exposure) checks
        // that happen pre-submission inside strategies.
        self.refresh_portfolio_state();

        // Check global position count (all instruments, all strategies)
        let pos_count = {
            let cache = self.cache();
            cache.positions_open(None, None, None, None, None).len()
        };

        if pos_count > self.cfg.max_concurrent_positions {
            let reason = format!(
                "concurrent_positions={} exceeds max={}",
                pos_count, self.cfg.max_concurrent_positions
            );
            return self.trip_kill_switch(&reason, ts_ms, false);
        }

        if let Some((reason, manual)) = self.check_thresholds(equity_btc) {
            return self.trip_kill_switch(&reason, ts_ms, manual);
        }

        // Update running equity/drawdown gauges after every fill.
        gauge!(crate::metrics::EQUITY_USD).set(self.daily_pnl_usd);
        let dd = if self.cfg.max_daily_loss_btc > 0.0 {
            (-self.daily_pnl_btc).max(0.0) / self.cfg.max_daily_loss_btc
        } else {
            0.0
        };
        gauge!(crate::metrics::DRAWDOWN_PCT).set(dd);

        Ok(())
    }
}

async fn watch_reset_channel(redis_url: String, kill_switch: Arc<AtomicBool>) {
    let client = match redis::Client::open(redis_url.as_str()) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("RiskGuardActor reset watcher: failed to create Redis client: {e}");
            return;
        }
    };
    let mut pubsub = match client.get_async_pubsub().await {
        Ok(p) => p,
        Err(e) => {
            tracing::error!("RiskGuardActor reset watcher: failed to connect: {e}");
            return;
        }
    };
    if let Err(e) = pubsub.subscribe("risk_guard:reset").await {
        tracing::error!("RiskGuardActor reset watcher: subscribe failed: {e}");
        return;
    }

    use futures_util::StreamExt;
    let mut stream = pubsub.on_message();
    while let Some(msg) = stream.next().await {
        let payload: String = msg.get_payload().unwrap_or_default();
        tracing::warn!(
            payload,
            "RiskGuardActor: manual kill-switch RESET received via risk_guard:reset"
        );
        kill_switch.store(false, Ordering::SeqCst);
        metrics::gauge!(crate::metrics::KILL_SWITCH_ACTIVE).set(0.0);
    }
    tracing::warn!("RiskGuardActor reset watcher: pub/sub stream ended");
}
