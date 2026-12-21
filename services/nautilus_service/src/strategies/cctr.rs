use std::fmt;
use std::num::NonZeroUsize;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

use metrics::{counter, histogram};

use nautilus_common::actor::DataActor;
use nautilus_model::data::{CustomData, DataType, bar::Bar, prices::MarkPriceUpdate};
use nautilus_model::data::bar::{BarSpecification, BarType};
use nautilus_common::timer::TimeEvent;
use nautilus_model::enums::{
    AggregationSource, BarAggregation, ContingencyType, OrderSide, PositionSide, PriceType,
};
use nautilus_model::events::{OrderCanceled, OrderDenied, OrderFilled, OrderRejected};
use nautilus_model::identifiers::{ClientOrderId, InstrumentId, StrategyId};
use nautilus_model::orders::Order;
use nautilus_model::types::{Price, Quantity};
use nautilus_serialization::arrow::custom::ensure_custom_data_registered;
use tokio::sync::mpsc::UnboundedSender;

use historical_events::{
    MarketProfileSnapshot, NakedPocEvent, NakedPocInvalidatedEvent, OpenInterestEvent,
    SinglePrintEvent, SinglePrintInvalidatedEvent, UntouchedOpenEvent,
    UntouchedOpenInvalidatedEvent,
};

use nautilus_trading::{nautilus_strategy, strategy::{Strategy, StrategyConfig, StrategyCore, StrategyNative}};

use indicators_core::candle_view::CandleView;
use indicators_core::indicator::{Indicator, PivotIndicator, PivotIndicatorFactory, SeriesIndicatorFactory};
use indicators_core::prelude::{PivotEmission, TradeView};

use strategy_core::context::{Context, SessionTemplate, SinglePrintLevel, UntouchedLevel};
use strategy_core::runtime::{DynStrategy, Requirement, ReqKind, StrategyFactory, StrategyInitContext};
use strategy_core::types::{Decision, Side, TraceLog, DecisionExtra};

use strategy_core::state_store::StrategyStateStore;

use crate::actors::fsm::trend_reversal::{TrendReversalBar, TrendReversalFsm};
use crate::actors::session_template::{SessionSnapshot, session_snapshot_data_type};
use crate::actors::tick_fanout::{ParsedTick, parsed_tick_data_type};
use crate::config::{CctrStrategyConfig, ExecutionConfig};
use crate::redis_publisher::RedisMsg;
use super::open_interest::LatestOpenInterest;

struct TwapPending {
    side:             OrderSide,
    slice_qty:        Quantity,
    slices_remaining: u32,
}

/// # Restart-safety scenario (Bybit testnet)
///
/// 1. Start nautilus_service; wait for a bracket order to be filled (position open).
/// 2. `docker compose stop nautilus_service` (or `kill -9` the container).
/// 3. `docker compose up nautilus_service`.
/// 4. Expected startup logs:
///    - `exec_engine configured reconciliation=true lookback_mins=Some(1440)`
///    - `CctrStrategy: recovered open position from cache — suppressing new entries`
/// 5. Verify: Bybit account shows exactly ONE open position; no duplicate entry order.
/// 6. Let the original SL/TP bracket orders resolve normally.
/// 7. Expected: `CctrStrategy: recovered position closed — resuming normal entry logic`
///
/// # NT cache persistence (RedisCacheDatabase)
///
/// `RedisCacheDatabase` (wired in main.rs via `node.set_cache_database`) persists
/// orders, positions, and accounts to Redis under `{trader_id}:orders/positions/accounts`.
/// On startup NT calls `load_all()` before any actor starts, so `recover_state_from_cache()`
/// already finds live state without waiting for a reconciliation WS round-trip.
///
/// `try_restore_persisted_state()` (custom JSON via `RedisStateStore`) remains as a
/// belt-and-suspenders fallback for strategy-level fields (Pos state, zigzag state)
/// that are orthogonal to NT's order/position cache schema.
pub struct CctrStrategy {
    core: StrategyCore,
    iid: InstrumentId,
    fsm: Option<TrendReversalFsm>,
    tick_trend: f64,
    tick_reversal: f64,
    strategy: Box<dyn DynStrategy>,
    requirements: Vec<Requirement>,
    series_inds: Vec<Option<Box<dyn Indicator>>>,
    pivot_inds: Vec<Option<Box<dyn PivotIndicator>>>,
    candle_history: Vec<CandleView>,
    series_history: Vec<Vec<f64>>,
    pivots_buffer: Vec<Vec<PivotEmission>>,
    buffer_capacity: usize,
    bar_type_daily: BarType,
    prev_day_high: f64,
    prev_day_low: f64,
    prev_day_close: f64,
    trade_size: Quantity,
    risk_pct: f64,
    stream_key: String,
    /// Redis stream key for `RedisMsg::ZoneEvent` (cctr_zone_fib variant only).
    /// Same suffix as `stream_key` but prefixed with `zone:` instead of `signal:`.
    zone_stream_key: String,
    /// Redis stream key for `RedisMsg::TrendReversal` so the finplot chart can
    /// render TR-bar candles for backtest periods (mirrors what the live
    /// TrendReversalActor emits — but here the strategy publishes the bars
    /// it's already consuming, so a backtest replay also populates the stream).
    tr_bar_stream_key: String,
    tx: Option<UnboundedSender<RedisMsg>>,
    /// Active levels keyed by `(price_quantized_i64, formed_ts_u64)` —
    /// BTreeMap sorted by price first so `range(price_lo..=price_hi)` slices
    /// the CONTEXT_WINDOW in O(log N + K) instead of O(N) full-scan. The
    /// composite key (price + ts) keeps multiple same-price levels at
    /// different timestamps distinct.
    ///
    /// Switched away from `Vec<Event>` after profiling showed `retain` +
    /// SipHash on a `HashSet<(ts,price)>` consumed ~50% of total wall time at
    /// 100k+ active_sps; with BTreeMap the invalidation path is O(P log N)
    /// (one `remove` per pending entry) and the window slice has zero
    /// allocation on the index side.
    active_npocs: std::collections::BTreeMap<(i64, u64), NakedPocEvent>,
    active_uos:   std::collections::BTreeMap<(i64, u64), UntouchedOpenEvent>,
    active_sps:   std::collections::BTreeMap<(i64, u64), SinglePrintEvent>,
    /// Buffered invalidation events that arrived since the last bar close.
    /// We delay applying them until AFTER the strategy step at bar close, so
    /// the strategy can still see a level that was touched within the bar
    /// (the touch is exactly what creates the CCTR fade-confluence signal —
    /// invalidating before bar close kills the very confluence we want to
    /// detect). Each entry is (formed_ts, price_quantized) — `AHashSet`
    /// because SipHash was the dominant cost on the prior std `HashSet`.
    pending_npoc_invalidations: ahash::AHashSet<(u64, i64)>,
    pending_uo_invalidations:   ahash::AHashSet<(u64, i64)>,
    pending_sp_invalidations:   ahash::AHashSet<(u64, i64)>,
    /// DIAG: bar counter for throttled active-level census logging.
    diag_bar_count: u64,
    /// Latest snapshot published by `SessionTemplateActor`. None until the
    /// actor's first emission. Forwarded into the execution `Context` so
    /// the strategy reads finished aggregation results instead of re-bucketing.
    session_template: Option<SessionSnapshot>,
    open_interest: LatestOpenInterest,
    /// When true, entry orders are submitted as bracket order lists (entry + SL + TP).
    /// Set to true by new_live, false by new_backtest / when use_bracket_orders=Some(false).
    use_bracket_orders: bool,
    /// The entry order until it is filled or gone. No second entry is sent meanwhile.
    pending_entry_id: Option<ClientOrderId>,
    /// The trade ended before that order was filled, so the order is being taken back.
    entry_withdrawn: bool,
    /// Decimal places used when converting stop_loss/take_profit f64 to Price.
    price_precision: u8,
    /// Decimal places for order/position quantities. Must match the catalog's size_prec.
    size_precision: u8,
    /// Side of an open position recovered from NT cache on startup; None = no live position known.
    recovered_side: Option<PositionSide>,
    /// How often (seconds) to run the cache-vs-state divergence check.
    state_check_interval_s: u64,
    /// When false: emit Redis signals only, no order submission. Mirrors TrStrategyActor behaviour.
    submit_orders: bool,
    /// Watch receiver carrying the latest L2 BookSnapshot from OrderBookSnapshotActor.
    /// None in backtest or when no [[actors.order_book]] block is configured.
    book_rx: Option<crate::actors::BookSnapshotReceiver>,
    /// Stable strategy id string used as part of the Redis state key.
    strategy_id_str: String,
    /// Optional Redis-backed state store for crash-recovery rehydration.
    state_store: Option<Arc<dyn StrategyStateStore>>,
    /// Shared counter for backtest stats — incremented each time a mark-price-triggered SL fires.
    mark_exit_counter: Option<Arc<AtomicU64>>,
    /// Execution algorithm config (market vs twap).
    exec_cfg: ExecutionConfig,
    /// In-progress TWAP slice state; Some when a TWAP sequence is running.
    twap_pending: Option<TwapPending>,
    /// (ts_ms, label) of the last exit signal emitted; guards against duplicate exit signals
    /// fired during fill latency (50ms window between submission and confirmation).
    last_exit_signal: Option<(i64, String)>,
    /// Replay-mode gate: when `Some(t)`, signals with ts_ms <= t are processed for engine
    /// state but NOT published to Redis. Set by the backtest runner when resuming from a
    /// checkpoint to avoid duplicating signals already in the prior run's stream.
    replay_until_ts_ms: Option<i64>,
    /// Circuit-breaker kill switch. The strategy self-trips this when any
    /// configured threshold (consecutive losses, daily USD loss, max trades
    /// per day) is breached in `on_order_filled`. While set, no new entry
    /// signals are emitted. Reset on UTC day rollover. Always allocated so
    /// external systems (e.g. live ops) can also flip it via `set_kill_switch`.
    kill_switch: Option<Arc<AtomicBool>>,
    /// Optional shared portfolio snapshot from `RiskGuardActor`. When
    /// present, the strategy enforces B3 (position-size cap) and B4
    /// (gross-exposure cap) pre-submission. Without it the strategy runs
    /// unconstrained (back-compatible default for tests/smoke configs).
    portfolio_state: Option<crate::actors::risk_guard::PortfolioState>,
    /// B3: max single-position notional as a fraction of account equity.
    /// 0 disables. Strategy clamps `effective_qty` down so notional ≤ cap.
    max_position_pct_of_equity: f64,
    /// B4: max sum of gross notional (across all instruments) as a
    /// fraction of equity. 0 disables. Strategy skips new entries when
    /// `current_gross + this_trade_notional > equity × cap`.
    max_gross_exposure_pct: f64,
    /// Product type for `effective_qty` sizing math. "inverse" or "linear".
    /// Propagated from `[instrument]` section. See `effective_qty` doc.
    product_type: String,
    /// Snapshot of configured circuit-breaker thresholds. `None` disables.
    cb_config: Option<crate::config::CircuitBreakerConfig>,
    /// In-strategy circuit-breaker counters, reset on UTC day rollover.
    cb_daily_pnl_usd: f64,
    cb_consecutive_losses: u32,
    cb_daily_trade_count: u32,
    cb_current_day: i64,

    /// Tick-level stop-loss / take-profit guard for the currently open position.
    /// Set on entry signal emission, cleared on any exit emission OR on
    /// `on_position_closed`. While `Some`, every incoming `ParsedTick` is
    /// compared against the SL/TP levels and an immediate exit decision is
    /// emitted the moment a level is crossed — without waiting for the next
    /// 44×26 tick-reversal bar to close.
    ///
    /// Motivation: post-2025-07-22 the catalog switched to granular per-bucket
    /// tick data. Wicks that go 5%+ past the designed SL (0.06%) are now
    /// visible in the tick stream but the strategy used to react only on
    /// bar-close. Result: 13,327 trades with MAE > 5% costing $26M over the
    /// 6.5-year run. With this guard the wick-out is bounded to ~1 tick of
    /// adverse excursion (the tick that crossed the level + latency).
    tick_sl_guard: Option<TickSlGuard>,
}

#[derive(Debug, Clone)]
struct TickSlGuard {
    is_long: bool,
    /// Current SL price. On entry this is the strategy's designed stop; after
    /// a partial exit (TP1) it's moved to `entry_price` (break-even) so the
    /// remaining position cannot lose.
    sl_price: f64,
    /// Optional take-profit level. Held for the remaining-after-TP1 portion.
    tp_price: Option<f64>,
    /// Entry price recorded at signal time — target for the break-even SL
    /// move on partial exit.
    entry_price: f64,
    /// True once a partial exit (TP1) has fired and `sl_price` has been
    /// moved to `entry_price`. Prevents repeated break-even moves.
    moved_to_breakeven: bool,
}

nautilus_strategy!(CctrStrategy, {
    fn on_order_rejected(&mut self, event: OrderRejected) {
        let is_pending_entry = self.pending_entry_id == Some(event.client_order_id);
        tracing::warn!(
            order_id          = %event.client_order_id,
            reason            = %event.reason,
            clears_entry_lock = is_pending_entry,
            "CctrStrategy: order rejected"
        );
        metrics::counter!(
            crate::metrics::ORDERS_REJECTED,
            "strategy" => self.strategy_id_str.clone(),
            "reason"   => event.reason.to_string()
        ).increment(1);
        if is_pending_entry {
            self.pending_entry_id = None;
            self.strategy.on_entry_missed();
        }
    }

    fn on_order_denied(&mut self, event: OrderDenied) {
        let is_pending_entry = self.pending_entry_id == Some(event.client_order_id);
        tracing::warn!(
            order_id          = %event.client_order_id,
            reason            = %event.reason,
            clears_entry_lock = is_pending_entry,
            "CctrStrategy: order denied"
        );
        metrics::counter!(
            crate::metrics::ORDERS_REJECTED,
            "strategy" => self.strategy_id_str.clone(),
            "reason"   => event.reason.to_string()
        ).increment(1);
        if is_pending_entry {
            self.pending_entry_id = None;
            self.strategy.on_entry_missed();
        }
    }

    fn on_time_event(&mut self, event: &TimeEvent) -> anyhow::Result<()> {
        if event.name == "cctr-state-persist" {
            self.persist_state_unconditional();
            return Ok(());
        }
        if event.name == "cctr-twap" {
            return self.fire_twap_slice();
        }
        if event.name != "cctr-state-check" {
            return Ok(());
        }
        let (has_position, no_position) = {
            let cache = self.cache();
            let open  = cache.positions_open(None, Some(&self.iid), None, None, None);
            (!open.is_empty(), open.is_empty())
        };
        match (self.recovered_side, has_position) {
            (Some(side), _) if no_position => {
                tracing::error!(
                    side = ?side,
                    iid  = %self.iid,
                    "CctrStrategy state-check: recovered_side set but no open position — resetting"
                );
                self.recovered_side = None;
            }
            (None, _) if has_position => {
                tracing::error!(
                    iid = %self.iid,
                    "CctrStrategy state-check: unexpected open position — attempting recovery"
                );
                self.recover_state_from_cache()?;
            }
            _ => {}
        }
        Ok(())
    }
});

impl fmt::Debug for CctrStrategy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CctrStrategy({})", self.stream_key)
    }
}

fn tr_bar_to_candle_view(bar: &TrendReversalBar, open_interest: Option<f64>) -> CandleView {
    CandleView {
        ts_ms:        bar.ts_close_ns / 1_000_000,
        open:         bar.open,
        high:         bar.high,
        low:          bar.low,
        close:        bar.close,
        volume:       bar.volume,
        cvd:          Some(bar.cum_delta),
        delta:        Some(bar.delta),
        buy_volume:   Some(bar.buy_vol),
        sell_volume:  Some(bar.sell_vol),
        obv:          Some(bar.obv),
        open_interest,
    }
}

/// Convert an f64 price to a NT Price using the given decimal precision.
fn price_from_f64(val: f64, precision: u8) -> anyhow::Result<Price> {
    Price::from_str(&format!("{:.prec$}", val, prec = precision as usize))
        .map_err(|e| anyhow::anyhow!("price parse '{}' prec={}: {}", val, precision, e))
}

impl CctrStrategy {
    fn build(
        cfg:     &CctrStrategyConfig,
        tx:      Option<UnboundedSender<RedisMsg>>,
        book_rx: Option<crate::actors::BookSnapshotReceiver>,
    ) -> anyhow::Result<Self> {
        let label    = cfg.label.as_deref().unwrap_or(cfg.strategy_id.as_str());
        let tr_label = format!("{:.0}x{:.0}", cfg.tick_trend, cfg.tick_reversal);

        let init_ctx = StrategyInitContext {
            source:           "trendreversal".to_string(),
            timeframe:        String::new(),
            tr_tick_trend:    Some(cfg.tick_trend),
            tr_tick_reversal: Some(cfg.tick_reversal),
            ..Default::default()
        };

        let factory = inventory::iter::<StrategyFactory>
            .into_iter()
            .find(|f| f.id == cfg.strategy_id.as_str())
            .ok_or_else(|| anyhow::anyhow!("Unknown strategy '{}'", cfg.strategy_id))?;

        let (strategy, requirements) = (factory.ctor)(&cfg.params, &init_ctx)?;

        let req_count       = requirements.len();
        let buffer_capacity = strategy.warmup_bars().max(10_000);

        let mut series_inds: Vec<Option<Box<dyn Indicator>>>      = (0..req_count).map(|_| None).collect();
        let mut pivot_inds:  Vec<Option<Box<dyn PivotIndicator>>> = (0..req_count).map(|_| None).collect();

        for (i, req) in requirements.iter().enumerate() {
            match req.kind {
                ReqKind::Series => {
                    match inventory::iter::<SeriesIndicatorFactory>
                        .into_iter()
                        .find(|f| f.id == req.id.as_str())
                    {
                        Some(f) => match (f.ctor)(&req.params) {
                            Ok(ind)  => series_inds[i] = Some(ind),
                            Err(e)   => anyhow::bail!("CctrStrategy series req '{}': {}", req.id, e),
                        },
                        None => anyhow::bail!("CctrStrategy: unknown series indicator '{}'", req.id),
                    }
                }
                ReqKind::Pivots => {
                    match inventory::iter::<PivotIndicatorFactory>
                        .into_iter()
                        .find(|f| f.id == req.id.as_str())
                    {
                        Some(f) => match (f.ctor)(&req.params) {
                            Ok(ind)  => pivot_inds[i] = Some(ind),
                            Err(e)   => anyhow::bail!("CctrStrategy pivot req '{}': {}", req.id, e),
                        },
                        None => anyhow::bail!("CctrStrategy: unknown pivot indicator '{}'", req.id),
                    }
                }
            }
        }

        let series_history = vec![Vec::with_capacity(buffer_capacity); req_count];
        let candle_history = Vec::with_capacity(buffer_capacity);
        let pivots_buffer  = vec![Vec::new(); req_count];

        let iid        = InstrumentId::from(cfg.instrument_id.as_str());
        let stream_key        = format!("signal:{}:{}:{}",      cfg.instrument_id, tr_label, label);
        let zone_stream_key   = format!("zone:{}:{}:{}",        cfg.instrument_id, tr_label, label);
        let tr_bar_stream_key = format!("trendreversal:{}:{}",  cfg.instrument_id, tr_label);
        let sid        = format!("CctrStrategy-{}-{}-{}", cfg.instrument_id, tr_label, label);

        let step = NonZeroUsize::new(1).unwrap();
        let spec = BarSpecification { step, aggregation: BarAggregation::Day, price_type: PriceType::Last };
        let bar_type_daily = BarType::new(iid, spec, AggregationSource::External);

        let trade_size = Quantity::from(cfg.trade_size.as_str());

        Ok(Self {
            core: StrategyCore::new(StrategyConfig {
                strategy_id: Some(StrategyId::from(sid.as_str())),
                ..Default::default()
            }),
            iid,
            fsm: None,
            tick_trend: cfg.tick_trend,
            tick_reversal: cfg.tick_reversal,
            strategy,
            requirements,
            series_inds,
            pivot_inds,
            candle_history,
            series_history,
            pivots_buffer,
            buffer_capacity,
            bar_type_daily,
            prev_day_high: 0.0,
            prev_day_low: 0.0,
            prev_day_close: 0.0,
            trade_size,
            risk_pct: cfg.risk_pct,
            stream_key,
            zone_stream_key,
            tr_bar_stream_key,
            tx,
            active_npocs: std::collections::BTreeMap::new(),
            pending_npoc_invalidations: ahash::AHashSet::new(),
            pending_uo_invalidations:   ahash::AHashSet::new(),
            pending_sp_invalidations:   ahash::AHashSet::new(),
            diag_bar_count: 0,
            active_uos: std::collections::BTreeMap::new(),
            active_sps: std::collections::BTreeMap::new(),
            session_template: None,
            open_interest: LatestOpenInterest::new(iid),
            use_bracket_orders: cfg.use_bracket_orders.unwrap_or(false),
            pending_entry_id: None,
            entry_withdrawn: false,
            price_precision: cfg.price_precision,
            size_precision: cfg.size_precision,
            recovered_side: None,
            state_check_interval_s: cfg.state_check_interval_s,
            submit_orders: cfg.submit_orders,
            book_rx,
            strategy_id_str: sid,
            state_store: None,
            mark_exit_counter: None,
            exec_cfg: cfg.execution.clone(),
            twap_pending: None,
            last_exit_signal: None,
            replay_until_ts_ms: None,
            tick_sl_guard: None,
            // Self-allocate so the strategy can trip itself in
            // `on_order_filled`. External setter still works for live mode.
            kill_switch: Some(Arc::new(AtomicBool::new(false))),
            cb_config: cfg.circuit_breaker.clone(),
            cb_daily_pnl_usd: 0.0,
            cb_consecutive_losses: 0,
            cb_daily_trade_count: 0,
            cb_current_day: -1,
            portfolio_state: None,
            max_position_pct_of_equity: 0.0,
            max_gross_exposure_pct: 0.0,
            product_type: cfg.product_type.clone(),
        })
    }

    /// Install the shared kill-switch handle from `RiskGuardActor`. When the
    /// actor trips the flag, `dispatch_decision` short-circuits on entry
    /// signals (no new positions opened).
    pub fn set_kill_switch(&mut self, ks: Arc<AtomicBool>) {
        self.kill_switch = Some(ks);
    }

    /// Install the shared portfolio snapshot + cap fractions from
    /// `RiskGuardActor`. Enables B3 (position-size cap) and B4 (gross-
    /// exposure cap) pre-submission. Pass `0.0` for either cap to disable.
    pub fn set_portfolio_limits(
        &mut self,
        portfolio: crate::actors::risk_guard::PortfolioState,
        max_position_pct_of_equity: f64,
        max_gross_exposure_pct: f64,
    ) {
        self.portfolio_state = Some(portfolio);
        self.max_position_pct_of_equity = max_position_pct_of_equity;
        self.max_gross_exposure_pct = max_gross_exposure_pct;
    }

    pub fn new_live(
        cfg:         &CctrStrategyConfig,
        tx:          UnboundedSender<RedisMsg>,
        book_rx:     Option<crate::actors::BookSnapshotReceiver>,
        state_store: Option<Arc<dyn StrategyStateStore>>,
    ) -> anyhow::Result<Self> {
        let mut s = Self::build(cfg, Some(tx), book_rx)?;
        // Default to bracket orders in live unless explicitly overridden in config.
        if cfg.use_bracket_orders.is_none() {
            s.use_bracket_orders = !s.strategy.trades_on_ticks();
        }
        s.state_store = state_store;
        Ok(s)
    }

    pub fn new_backtest(cfg: &CctrStrategyConfig) -> anyhow::Result<Self> {
        let mut s = Self::build(cfg, None, None)?;
        s.use_bracket_orders = false;
        Ok(s)
    }

    pub fn needs_catalog_levels(&self) -> bool {
        self.strategy.needs_catalog_levels()
    }

    pub fn set_mark_exit_counter(&mut self, counter: Arc<AtomicU64>) {
        self.mark_exit_counter = Some(counter);
    }

    /// Suppress Redis signal publishes for events with `ts_ms <= until_ts_ms`.
    /// Used by the backtest runner when resuming from a checkpoint: those days were
    /// already published in the prior run, so re-publishing would duplicate the stream.
    pub fn set_replay_until_ts_ms(&mut self, until_ts_ms: i64) {
        self.replay_until_ts_ms = Some(until_ts_ms);
    }

    fn persist_state(&mut self) {
        if let Some(ref store) = self.state_store {
            if self.strategy.is_pos_dirty() {
                if let Some(state) = self.strategy.pos_as_json() {
                    store.save(&self.strategy_id_str, &self.iid.to_string(), &state);
                }
                self.strategy.clear_pos_dirty();
            }
        }
    }

    fn persist_state_unconditional(&mut self) {
        if let (Some(store), Some(state)) = (&self.state_store, self.strategy.pos_as_json()) {
            store.save(&self.strategy_id_str, &self.iid.to_string(), &state);
            self.strategy.clear_pos_dirty();
        }
    }

    fn delete_persisted_state(&mut self) {
        if let Some(ref store) = self.state_store {
            store.delete(&self.strategy_id_str, &self.iid.to_string());
        }
    }

    fn try_restore_persisted_state(&mut self) -> anyhow::Result<bool> {
        let store = match self.state_store.clone() {
            Some(s) => s,
            None    => return Ok(false),
        };
        let saved = match store.load(&self.strategy_id_str, &self.iid.to_string()) {
            Some(v) => v,
            None    => return Ok(false),
        };

        // Serde externally-tagged enum: Flat → "Flat" (string), Long/Short/Wait → object.
        let pos_is_active = saved.is_object();

        if pos_is_active {
            let cache_has_position = {
                let cache = self.cache();
                !cache.positions_open(None, Some(&self.iid), None, None, None).is_empty()
            };
            if !cache_has_position {
                tracing::error!(
                    iid         = %self.iid,
                    saved_state = %saved,
                    "CctrStrategy: persisted state shows active pos but cache is empty — clearing, falling back to recover_state_from_cache"
                );
                store.delete(&self.strategy_id_str, &self.iid.to_string());
                return Ok(false);
            }
            self.strategy.restore_pos(saved)?;
            tracing::info!(iid = %self.iid, "CctrStrategy: rehydrated Pos state from Redis — skipping recover_state_from_cache");
            return Ok(true);
        }
        Ok(false)
    }

    fn process_tr_bar(&mut self, cv: CandleView) -> anyhow::Result<()> {
        for (i, ind_opt) in self.series_inds.iter_mut().enumerate() {
            let val = ind_opt.as_mut()
                .and_then(|ind| ind.update(&cv))
                .map(|(_, v)| v)
                .unwrap_or(f64::NAN);
            self.series_history[i].push(val);
        }

        for (i, ind_opt) in self.pivot_inds.iter_mut().enumerate() {
            self.pivots_buffer[i] = ind_opt.as_mut()
                .map(|ind| ind.update(&cv))
                .unwrap_or_default();
        }

        self.candle_history.push(cv.clone());
        let current_idx = self.candle_history.len() - 1;

        // Slice the active BTreeMaps to a window around the current close.
        // Without this, every bar would clone & pass 100k+ accumulated single
        // prints / 20k+ POCs / 20k+ UOs into the Context. The strategy's
        // near_level_with_tier (level_tol ≈ 50 USD) and TP-snap (tp_snap_tol)
        // need only levels within a few k USD of price; 2000 USD covers
        // ~5×ACR which is wider than any realistic confluence/runner reach.
        //
        // BTreeMap range is O(log N + K) where K = items in window (~50–200);
        // before the migration this was O(N) full-scan + Vec alloc per bar
        // and consumed ~17% of total wall time at large N.
        const CONTEXT_WINDOW: f64 = 2000.0;
        let close = cv.close;
        let lo_q: i64 = ((close - CONTEXT_WINDOW) * 1000.0).round() as i64;
        let hi_q: i64 = ((close + CONTEXT_WINDOW) * 1000.0).round() as i64;
        let lo_key = (lo_q, 0u64);
        let hi_key = (hi_q, u64::MAX);
        let npoc_prices: Vec<f64> = self.active_npocs
            .range(lo_key..=hi_key)
            .map(|(_, e)| e.poc_price)
            .collect();
        let uo_levels: Vec<UntouchedLevel> = self.active_uos
            .range(lo_key..=hi_key)
            .map(|(_, e)| UntouchedLevel { price: e.open_price, timeframe: e.session_kind.clone() })
            .collect();
        let sp_levels: Vec<SinglePrintLevel> = self.active_sps
            .range(lo_key..=hi_key)
            .map(|(_, e)| SinglePrintLevel {
                price: e.price,
                session_kind: e.session_kind.clone(),
                bracket_ms: e.bracket_ms,
            })
            .collect();

        let session_view = self.session_template.as_ref().map(|s| SessionTemplate {
            ts_ms: s.ts_event.as_u64() as i64 / 1_000_000,
            acr_5m: s.acr_5m,
            acr_10m: s.acr_10m,
            session_open: s.session_open,
            session_high: s.session_high,
            session_low: s.session_low,
            session_start_ms: s.session_start_ms,
            session_length_ms: s.session_length_ms,
        });

        let mut ctx = Context::with_all_data(
            &self.series_history,
            &self.candle_history,
            current_idx,
            &self.pivots_buffer,
            &npoc_prices,
            &[],
            &[],
            &uo_levels,
        )
        .with_single_prints(&sp_levels);
        if let Some(ref st) = session_view {
            ctx = ctx.with_session_template(st);
        }

        let mut trace = TraceLog::new();
        let t0 = Instant::now();
        let decision = self.strategy.update(&cv, &ctx, &mut trace);
        let latency_us = t0.elapsed().as_micros() as f64;
        let strat_label = self.strategy_id_str.clone();
        histogram!(crate::metrics::DECISION_LATENCY_US, "strategy" => strat_label.clone())
            .record(latency_us);

        // Count suppression reasons emitted by strategy_core via trace.note("SKIP — ...")
        for (key, val) in trace.entries() {
            if key == "note" {
                let reason = if val.contains("vol_spike") {
                    "vol_spike_only"
                } else if val.contains("cooldown") {
                    "sl_cooldown"
                } else if val.contains("bare level") {
                    "bare_level"
                } else {
                    continue;
                };
                counter!(crate::metrics::SIGNAL_SUPPRESSIONS, "strategy" => strat_label.clone(), "reason" => reason)
                    .increment(1);
            }
        }

        self.persist_state();
        if let Some(decision) = decision {
            let ts_ms = decision.ts_override.unwrap_or(cv.ts_ms);
            self.dispatch_decision(decision, ts_ms)?;
        }

        // Drain zone-machine events for the finplot overlay (cctr_zone_fib only;
        // other strategies use the default-empty trait impl).
        let zone_events = self.strategy.drain_zone_events();
        if !zone_events.is_empty() {
            if let Some(ref tx) = self.tx {
                let in_replay = matches!(
                    self.replay_until_ts_ms,
                    Some(until) if cv.ts_ms <= until
                );
                if !in_replay {
                    for ev in zone_events {
                        let get_f = |k: &str| ev.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let get_i = |k: &str| ev.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
                        let get_u = |k: &str| ev.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
                        let get_s = |k: &str| ev.get(k).and_then(|v| v.as_str())
                            .unwrap_or("").to_string();
                        let _ = tx.send(RedisMsg::ZoneEvent {
                            stream_key:       self.zone_stream_key.clone(),
                            ts_ms:            get_i("ts_ms"),
                            zone_id:          get_u("zone_id"),
                            event:            get_s("event"),
                            side:             get_s("side"),
                            zone_price:       get_f("zone_price"),
                            level_desc:       get_s("level_desc"),
                            ts_armed:         get_i("ts_armed"),
                            reaction_extreme: get_f("reaction_extreme"),
                            fib_lo:           get_f("fib_lo"),
                            fib_hi:           get_f("fib_hi"),
                            fib_level:        get_s("fib_level"),
                            zp_flags:         get_s("zp_flags"),
                            outcome:          get_s("outcome"),
                            // Sweep arms and range-episode identity are range_trading
                            // concepts; cctr_zone_fib zones have neither a
                            // poke/reclaim partition nor a ratcheting range.
                            arm:              String::new(),
                            episode_seq:      0,
                            range_widen_seq:  0,
                            top_set_ts:       0,
                            bot_set_ts:       0,
                        });
                    }
                }
            }
        }

        // Apply invalidations that were buffered since the last bar. Done AFTER
        // the strategy step + decision dispatch so the strategy could see the
        // level as confluence for the bar that touched it. Subsequent bars
        // will no longer see it.
        self.apply_pending_invalidations();

        if self.candle_history.len() > self.buffer_capacity + 100 {
            let remove = self.candle_history.len() - self.buffer_capacity;
            self.candle_history.drain(0..remove);
            for hist in &mut self.series_history {
                if hist.len() > remove {
                    hist.drain(0..remove);
                }
            }
        }

        Ok(())
    }

    /// Returns the order quantity for an entry: dynamic (`risk_pct`-based
    /// sizing) when `risk_pct > 0`, otherwise the fixed `trade_size`.
    ///
    /// Per-product formulas:
    ///   - INVERSE (BTCUSD-INVERSE, ETHUSD-INVERSE):
    ///       N = floor(balance_BTC × risk_pct × entry² / |entry − sl|)
    ///     (contracts are 1 USD face; P&L in BTC). Matches the legacy
    ///     pre-multi-asset formula exactly.
    ///   - LINEAR (BTCUSDT, ETHUSDT, SOLUSDT, ...):
    ///       N = floor(balance_USDT × risk_pct / |entry − sl|)
    ///     (contracts are 1 BASE face; P&L in USDT). Both balance and
    ///     loss-per-tick are in the same currency so entry² cancels.
    fn effective_qty(&self, entry: f64, sl: f64) -> Quantity {
        if self.risk_pct <= 0.0 || entry <= 0.0 {
            return self.trade_size;
        }
        let sl_dist = (entry - sl).abs();
        if sl_dist < 1e-8 {
            return self.trade_size;
        }
        let venue = self.iid.venue;
        let is_inverse = !self.product_type.eq_ignore_ascii_case("linear");
        let cache = self.cache();
        let account = match cache.account_for_venue(&venue) {
            Some(a) => a,
            None => return self.trade_size,
        };
        let balance = if is_inverse {
            // Inverse perps settle in BTC.
            account
                .balance(Some(nautilus_model::types::Currency::BTC()))
                .map(|b| b.total.as_f64())
                .unwrap_or(0.0)
        } else {
            // Linear perps settle in USDT.
            account
                .balance(Some(nautilus_model::types::Currency::USDT()))
                .map(|b| b.total.as_f64())
                .unwrap_or(0.0)
        };
        if balance <= 0.0 {
            return self.trade_size;
        }
        let n = if is_inverse {
            (balance * self.risk_pct * entry * entry / sl_dist)
                .floor()
                .max(1.0) as u64
        } else {
            (balance * self.risk_pct / sl_dist)
                .floor()
                .max(1.0) as u64
        };
        Quantity::new(n as f64, self.size_precision)
    }

    /// Apply portfolio kill rules B3 (max single-position notional) and
    /// B4 (max gross exposure across all instruments) to a candidate
    /// quantity. Returns:
    ///   - `Some(qty)` to proceed with `qty` (may be clamped by B3),
    ///   - `None`      to skip this entry entirely (B4 cap exceeded).
    ///
    /// Notional model: assumes BTCUSD-INVERSE where 1 contract = 1 USD
    /// face → notional_btc ≈ qty / entry. The linear-product variant
    /// (qty × entry / btc_spot) will branch on `product_type` once
    /// the multi-asset rollout lands.
    fn apply_portfolio_caps(&self, qty: Quantity, entry: f64) -> Option<Quantity> {
        let portfolio = match self.portfolio_state.as_ref() {
            Some(p) => p,
            None => return Some(qty),    // no actor wired up — back-compat
        };
        let equity_btc = portfolio.equity();
        if equity_btc <= 0.0 || entry <= 0.0 {
            return Some(qty);             // nothing to enforce against
        }
        let n = qty.as_f64();
        if n <= 0.0 {
            return None;
        }
        let new_notional_btc = n / entry;

        // B4 first — if gross-exposure cap is already at/over the limit,
        // skip the entire entry. Cheap to check, avoids partial-fill.
        if self.max_gross_exposure_pct > 0.0 {
            let cap = equity_btc * self.max_gross_exposure_pct;
            if portfolio.gross() + new_notional_btc > cap {
                counter!(
                    crate::metrics::SIGNAL_SUPPRESSIONS,
                    "strategy" => self.strategy_id_str.clone(),
                    "reason"   => "portfolio_b4_gross_cap"
                ).increment(1);
                tracing::warn!(
                    iid = %self.iid,
                    current_gross_btc = portfolio.gross(),
                    new_notional_btc,
                    cap_btc = cap,
                    "CctrStrategy: B4 gross-exposure cap hit; skipping entry"
                );
                return None;
            }
        }

        // B3 next — clamp position size so notional ≤ equity × cap.
        if self.max_position_pct_of_equity > 0.0 {
            let pos_cap_btc = equity_btc * self.max_position_pct_of_equity;
            if new_notional_btc > pos_cap_btc {
                // qty_clamped = pos_cap_btc × entry (inverse formula).
                let clamped = (pos_cap_btc * entry).floor().max(1.0) as u64;
                counter!(
                    crate::metrics::SIGNAL_SUPPRESSIONS,
                    "strategy" => self.strategy_id_str.clone(),
                    "reason"   => "portfolio_b3_pos_cap_clamp"
                ).increment(1);
                tracing::info!(
                    iid = %self.iid,
                    original_qty = n,
                    clamped_qty = clamped,
                    notional_btc = new_notional_btc,
                    cap_btc = pos_cap_btc,
                    "CctrStrategy: B3 position-size cap clamping qty"
                );
                return Some(Quantity::new(clamped as f64, self.size_precision));
            }
        }

        Some(qty)
    }

    fn dispatch_decision(&mut self, decision: Decision, ts_ms: i64) -> anyhow::Result<()> {
        // Track mark-triggered exits for backtest diagnostics.
        if let (Some(counter), Some(DecisionExtra::CctrExit(f))) =
            (&self.mark_exit_counter, &decision.extra)
        {
            if f.triggered_by_mark {
                counter.fetch_add(1, Ordering::Relaxed);
            }
        }

        // Gate entry signals: skip if the same guards that block order submission are active.
        // Gate exit signals: skip if same (ts_ms, label) was already emitted this fill window.
        let is_entry = matches!(decision.side, Side::LongEnter | Side::ShortEnter);
        let is_exit  = matches!(decision.side,
            Side::LongExitTp | Side::LongExitSl |
            Side::ShortExitTp | Side::ShortExitSl | Side::Exit);

        // Circuit-breaker daily-rollover check: when the breaker is tripped
        // it stops new entries, which means no closing fills, which means
        // the `on_order_filled` rollover path never fires. Without this
        // check the breaker stays stuck for the rest of the run. Instead,
        // re-check the UTC day on every decision dispatch — costs a couple
        // of integer ops and keeps the breaker self-resetting.
        if self.cb_config.is_some() {
            let day = (ts_ms * 1_000_000) / 86_400_000_000_000_i64;
            if day != self.cb_current_day && self.cb_current_day >= 0 {
                tracing::info!(
                    day,
                    "CctrStrategy: circuit-breaker counters + kill switch reset on UTC day rollover (decision-side)"
                );
                self.cb_current_day = day;
                self.cb_daily_pnl_usd = 0.0;
                self.cb_consecutive_losses = 0;
                self.cb_daily_trade_count = 0;
                if let Some(ks) = &self.kill_switch {
                    ks.store(false, Ordering::SeqCst);
                }
            } else if self.cb_current_day < 0 {
                // First decision ever — seed the day index without resetting.
                self.cb_current_day = day;
            }
        }
        let kill_switch_active = self
            .kill_switch
            .as_ref()
            .is_some_and(|ks| ks.load(Ordering::Acquire));
        let entry_blocked = is_entry && self.submit_orders
            && (kill_switch_active
                || self.pending_entry_id.is_some()
                || self.twap_pending.is_some()
                || self.recovered_side.is_some());
        if kill_switch_active && is_entry {
            counter!(
                crate::metrics::SIGNAL_SUPPRESSIONS,
                "strategy" => self.strategy_id_str.clone(),
                "reason"   => "kill_switch"
            ).increment(1);
        }

        let exit_blocked = is_exit && self.submit_orders && {
            let key = (ts_ms, decision.label.clone().unwrap_or_default());
            if self.last_exit_signal.as_ref() == Some(&key) {
                true
            } else {
                self.last_exit_signal = Some(key);
                false
            }
        };

        // Tick-level SL/TP guard maintenance:
        //   - Arm on accepted entry with the designed SL + TP.
        //   - On accepted partial exit (e.g. TP1 with exit_size_pct=0.5):
        //     move SL to entry price (break-even) and keep the guard armed
        //     so the remaining position is protected at zero downside.
        //   - On accepted full exit (exit_size_pct >= 1.0 or None / SL hit):
        //     clear the guard.
        //
        // Strategies that trade on ticks watch their own levels and get no guard.
        if !entry_blocked && is_entry && !self.strategy.trades_on_ticks() {
            if let Some(sl) = decision.stop_loss {
                self.tick_sl_guard = Some(TickSlGuard {
                    is_long: matches!(decision.side, Side::LongEnter),
                    sl_price: sl,
                    // The guard closes everything. With a runner the strategy takes its
                    // part off at this target itself, when the bar closes.
                    tp_price: decision.take_profit.filter(|_| !self.strategy.keeps_runner()),
                    entry_price: decision.entry,
                    moved_to_breakeven: false,
                });
            }
        }
        if !exit_blocked && is_exit {
            let is_partial = decision
                .exit_size_pct
                .is_some_and(|p| p > 0.0 && p < 1.0);
            let is_full_close = matches!(decision.side, Side::Exit)
                || matches!(decision.side, Side::LongExitSl | Side::ShortExitSl);
            if is_partial && !is_full_close {
                // Partial TP — move SL to break-even, keep TP for the
                // remaining-position-target, keep the guard armed.
                if let Some(g) = self.tick_sl_guard.as_mut()
                    && !g.moved_to_breakeven
                {
                    g.sl_price = g.entry_price;
                    g.moved_to_breakeven = true;
                }
            } else {
                self.tick_sl_guard = None;
            }
            // Stop or target reached while the entry order still waits: without this it would
            // be filled later, for a trade that is already over.
            if self.pending_entry_id.is_some() && !self.use_bracket_orders {
                self.entry_withdrawn = true;
                let nothing_open = self
                    .cache()
                    .positions_open(None, Some(&self.iid), None, None, None)
                    .is_empty();
                if nothing_open {
                    self.tick_sl_guard = None;
                }
            }
        }

        if !entry_blocked && !exit_blocked {
            // Replay-mode gate: during checkpoint resume, signals for already-processed days
            // are still produced by the engine (so positions/state are correct) but not
            // republished to Redis — the prior run's stream already contains them.
            let in_replay = matches!(self.replay_until_ts_ms, Some(until) if ts_ms <= until);
            if !in_replay {
                if let Some(ref tx) = self.tx {
                    let _ = tx.send(RedisMsg::Signal {
                        stream_key:    self.stream_key.clone(),
                        ts_ms,
                        side:          decision.side.to_string(),
                        entry:         decision.entry,
                        stop_loss:     decision.stop_loss.unwrap_or(0.0),
                        take_profit:   decision.take_profit.unwrap_or(0.0),
                        exit_size_pct: decision.exit_size_pct.unwrap_or(0.0),
                        label:         decision.label.clone().unwrap_or_default(),
                        extra:         decision.extra.as_ref().map(|e| e.to_json_string()).unwrap_or_default(),
                    });
                }
            }
            counter!(
                crate::metrics::SIGNAL_EMISSIONS,
                "strategy" => self.strategy_id_str.clone(),
                "kind"      => decision.side.to_string()
            ).increment(1);
        }

        if self.submit_orders {
            match decision.side {
                Side::LongEnter | Side::ShortEnter => {
                    if entry_blocked || !self.submit_entry(&decision)? {
                        self.strategy.on_entry_missed();
                    }
                }
                Side::LongExitTp | Side::LongExitSl => {
                    self.twap_pending = None;
                    self.delete_persisted_state();
                    if !self.use_bracket_orders {
                        let is_sl = matches!(decision.side, Side::LongExitSl);
                        let pct   = decision.exit_size_pct.unwrap_or(1.0);
                        // SL exits and final TP exits (pct >= 0.999) close the full
                        // remaining position. Partials (e.g. TP1 at 0.5) submit a
                        // reduce-only market order sized to the requested fraction
                        // of the *currently open* quantity, leaving the rest alive
                        // with the strategy's runtime-managed SL/trail.
                        if is_sl || pct >= 0.999 || pct <= 0.0 {
                            self.close_all_positions(
                                self.iid, Some(PositionSide::Long),
                                None, None, None, None, None,
                            )?;
                        } else {
                            self.submit_partial_close(OrderSide::Sell, PositionSide::Long, pct, None)?;
                        }
                    }
                }
                Side::ShortExitTp | Side::ShortExitSl => {
                    self.twap_pending = None;
                    self.delete_persisted_state();
                    if !self.use_bracket_orders {
                        let is_sl = matches!(decision.side, Side::ShortExitSl);
                        let pct   = decision.exit_size_pct.unwrap_or(1.0);
                        if is_sl || pct >= 0.999 || pct <= 0.0 {
                            self.close_all_positions(
                                self.iid, Some(PositionSide::Short),
                                None, None, None, None, None,
                            )?;
                        } else {
                            self.submit_partial_close(OrderSide::Buy, PositionSide::Short, pct, None)?;
                        }
                    }
                }
                Side::Exit => {
                    self.twap_pending = None;
                    self.delete_persisted_state();
                    // Side::Exit is an unconditional flatten (used for strategy stop,
                    // risk circuit breaker, etc.) — always honored regardless of
                    // bracket-order mode. With brackets, this is the manual override
                    // path that overrides OrderManager.
                    self.close_all_positions(
                        self.iid, None, None, None, None, None, None,
                    )?;
                }
                Side::Flat => {}
            }
        } else if is_entry {
            self.strategy.on_entry_filled(decision.entry);
        }
        Ok(())
    }

    /// Sends the order for an entry decision. False when a portfolio cap leaves nothing to send.
    fn submit_entry(&mut self, decision: &Decision) -> anyhow::Result<bool> {
        let (side, side_name) = match decision.side {
            Side::LongEnter => (OrderSide::Buy, "long"),
            _               => (OrderSide::Sell, "short"),
        };
        counter!(
            crate::metrics::ORDERS_SUBMITTED,
            "strategy"   => self.strategy_id_str.clone(),
            "side"       => side_name,
            "instrument" => self.iid.to_string()
        ).increment(1);
        let qty = self.effective_qty(decision.entry, decision.stop_loss.unwrap_or(0.0));
        // B3/B4 portfolio caps: clamp position size and skip if gross-exposure cap exceeded.
        let Some(qty) = self.apply_portfolio_caps(qty, decision.entry) else {
            return Ok(false);
        };

        let on_ticks = self.strategy.trades_on_ticks();
        if self.exec_cfg.algorithm == "twap" && !on_ticks {
            let sl = decision.stop_loss.map(|v| price_from_f64(v, self.price_precision)).transpose()?;
            let tp = decision.take_profit.map(|v| price_from_f64(v, self.price_precision)).transpose()?;
            self.start_twap(side, qty, sl, tp)?;
        } else if let (true, Some(sl), Some(tp)) =
            (self.use_bracket_orders, decision.stop_loss, decision.take_profit)
        {
            let orders = self.core.order_factory().bracket()
                .instrument_id(self.iid)
                .order_side(side)
                .quantity(qty)
                .tp_price(price_from_f64(tp, self.price_precision)?)
                .sl_trigger_price(price_from_f64(sl, self.price_precision)?)
                .tp_post_only(false)
                .contingency_type(ContingencyType::Oco)
                .call();
            if let Some(entry) = orders.first() {
                self.pending_entry_id = Some(entry.client_order_id());
            }
            self.submit_order_list(orders, None, None, None)?;
        } else {
            let order = if on_ticks {
                self.core.order_factory().market(
                    self.iid, side, qty, None, None, None, None, None, None, None,
                )
            } else {
                let price = price_from_f64(decision.entry, self.price_precision)?;
                self.core.order_factory().limit(
                    self.iid, side, qty, price,
                    None, None, Some(true), None, None, None, None, None, None, None, None, None,
                )
            };
            self.pending_entry_id = Some(order.client_order_id());
            self.submit_order(order, None, None, None)?;
        }
        Ok(true)
    }

    /// Cancels an entry order whose trade is already over. Runs on every trade until the order
    /// is gone, because a cancel that overtakes the order on its way to the exchange is refused.
    fn withdraw_entry(&mut self) -> anyhow::Result<()> {
        let Some(id) = self.pending_entry_id else {
            self.entry_withdrawn = false;
            return Ok(());
        };
        let working = self
            .cache()
            .order(&id)
            .is_some_and(|order| !order.is_closed() && !order.is_pending_cancel());
        if working {
            self.cancel_order(id, None, None)?;
        }
        Ok(())
    }

    fn recover_state_from_cache(&mut self) -> anyhow::Result<()> {
        let (positions, orphan_orders): (Vec<_>, Vec<_>) = {
            let cache = self.cache();
            let positions = cache
                .positions_open(None, Some(&self.iid), None, None, None)
                .into_iter()
                .map(|p| (p.side, p.avg_px_open))
                .collect();
            let orphan_orders = cache
                .orders_open(None, Some(&self.iid), None, None, None)
                .into_iter()
                .filter(|o| o.is_reduce_only())
                .map(|o| o.clone())
                .collect();
            (positions, orphan_orders)
        }; // cache Ref dropped here

        match positions.len() {
            0 => {
                if !orphan_orders.is_empty() {
                    tracing::warn!(
                        count = orphan_orders.len(),
                        iid   = %self.iid,
                        "CctrStrategy: canceling orphaned reduce_only orders on startup"
                    );
                    for order in orphan_orders {
                        self.cancel_order(order.client_order_id(), None, None)?;
                    }
                }
            }
            1 => {
                let (side, avg_px_open) = positions[0];
                tracing::info!(
                    side        = ?side,
                    avg_px_open = avg_px_open,
                    iid         = %self.iid,
                    "CctrStrategy: recovered open position from cache — suppressing new entries"
                );
                self.recovered_side = Some(side);
            }
            n => {
                tracing::error!(
                    count = n,
                    iid   = %self.iid,
                    "CctrStrategy: multiple open positions on startup — closing all, staying Flat"
                );
                self.close_all_positions(self.iid, None, None, None, None, None, None)?;
            }
        }
        Ok(())
    }

    /// Drain buffered invalidation events (from the catalog) into the
    /// `active_*` lists. Called at bar close AFTER the strategy step so
    /// touched levels remain visible as confluence for the bar that touched
    /// them — invalidating before would kill exactly the confluence we want
    /// to match against. Match by `(formed_ts, price)` because that is the
    /// stable key the aggregator uses when emitting the original event.
    fn apply_pending_invalidations(&mut self) {
        // O(P log N) — one BTreeMap remove per pending entry. Replaces the
        // prior `Vec::retain` + `HashSet::contains` path that walked all
        // N active levels and SipHash-hashed each one, consuming ~50% of
        // total wall time at N=100k.
        if !self.pending_npoc_invalidations.is_empty() {
            let pending = std::mem::take(&mut self.pending_npoc_invalidations);
            for (ts, price_q) in pending {
                self.active_npocs.remove(&(price_q, ts));
            }
        }
        if !self.pending_uo_invalidations.is_empty() {
            let pending = std::mem::take(&mut self.pending_uo_invalidations);
            for (ts, price_q) in pending {
                self.active_uos.remove(&(price_q, ts));
            }
        }
        if !self.pending_sp_invalidations.is_empty() {
            let pending = std::mem::take(&mut self.pending_sp_invalidations);
            for (ts, price_q) in pending {
                self.active_sps.remove(&(price_q, ts));
            }
        }
    }

    /// Submit a reduce-only market order that closes `pct` of the currently
    /// open position on the requested side. Called from partial-TP exit
    /// decisions (e.g. CCTR's TP1 at 0.5) so the strategy's runtime-managed
    /// SL/trail logic on the remainder stays alive.
    ///
    /// Quantization: the position quantity is multiplied by `pct` and then
    /// floored to the instrument's size precision. With `price_precision` 0
    /// (BTCUSD inverse contracts == integer faces) a 0.5 split on an odd qty
    /// rounds down (e.g. 7 → 3). Net effect: very small positions may be
    /// fully closed by an SL on the next bar even if the partial truncated to
    /// zero. We bail early when the truncated qty would be zero.
    /// Submit a close order for `pct` of the open position.
    /// When `limit_price` is Some, submits a passive limit order (maker fee).
    /// When None, submits a market order (taker fee — used for SL exits).
    fn submit_partial_close(
        &mut self,
        side: OrderSide,
        position_side: PositionSide,
        pct: f64,
        limit_price: Option<Price>,
    ) -> anyhow::Result<()> {
        let strategy_id = StrategyId::from(self.strategy_id_str.as_str());
        let positions: Vec<_> = {
            let cache = self.cache();
            cache.positions_open(
                None,
                Some(&self.iid),
                Some(&strategy_id),
                None,
                Some(position_side),
            )
        };
        let pct = pct.clamp(0.0, 1.0);
        for position in positions {
            let open_qty = f64::from(&position.quantity);
            let close_qty_f = open_qty * pct;
            // BTCUSD inverse uses integer contracts (price_precision is for prices;
            // we don't have a separate size precision but treat qty as integer
            // for inverse — Quantity::from(i64)). For linear (e.g. ETHUSDT) this
            // floors fractional contracts which is the conservative choice.
            let close_qty_i = close_qty_f.floor() as i64;
            if close_qty_i <= 0 {
                tracing::debug!(
                    pct, open_qty, close_qty_f,
                    "submit_partial_close: truncated qty is 0; skipping (next SL closes rest)"
                );
                continue;
            }
            let qty = Quantity::from(close_qty_i);
            if let Some(px) = limit_price {
                let order = self.core.order_factory().limit(
                    self.iid, side, qty, px,
                    None,        // time_in_force
                    None,        // expire_time
                    None,        // post_only
                    Some(true),  // reduce_only
                    None,        // quote_quantity
                    None,        // display_qty
                    None, None, None, None, None, None,
                );
                self.submit_order(order, Some(position.id), None, None)?;
            } else {
                let order = self.core.order_factory().market(
                    self.iid, side, qty,
                    None,        // time_in_force
                    Some(true),  // reduce_only
                    None,        // quote_quantity
                    None, None, None, None,
                );
                self.submit_order(order, Some(position.id), None, None)?;
            }
        }
        Ok(())
    }

    fn start_twap(&mut self, side: OrderSide, total_qty: Quantity, sl_price: Option<Price>, tp_price: Option<Price>) -> anyhow::Result<()> {
        let slices = self.exec_cfg.twap_slices.max(1);
        let total_qty = f64::from(total_qty);
        let slice_qty_f64 = (total_qty / slices as f64).floor();
        let slice_qty = Quantity::new(slice_qty_f64, self.size_precision);

        // Submit the first slice immediately.
        if self.use_bracket_orders && sl_price.is_some() && tp_price.is_some() {
            let orders = self.core.order_factory().bracket()
                .instrument_id(self.iid)
                .order_side(side)
                .quantity(slice_qty)
                .tp_price(tp_price.unwrap())
                .sl_trigger_price(sl_price.unwrap())
                .tp_post_only(false)
                .contingency_type(ContingencyType::Oco)
                .call();
            if let Some(entry) = orders.first() {
                self.pending_entry_id = Some(entry.client_order_id());
            }
            self.submit_order_list(orders, None, None, None)?;
        } else {
            let o = self.core.order_factory().market(
                self.iid, side, slice_qty,
                None, None, None, None, None, None, None,
            );
            self.submit_order(o, None, None, None)?;
        }

        let remaining = slices - 1;
        if remaining > 0 {
            self.twap_pending = Some(TwapPending { side, slice_qty, slices_remaining: remaining });
            let interval_ns = self.exec_cfg.twap_interval_secs * 1_000_000_000;
            let timer_result = self.clock().set_timer_ns(
                "cctr-twap", interval_ns, None, None, None, None, None,
            );
            if let Err(e) = timer_result {
                tracing::warn!(error = %e, "CctrStrategy: failed to start TWAP timer");
                self.twap_pending = None;
            }
        }
        Ok(())
    }

    fn fire_twap_slice(&mut self) -> anyhow::Result<()> {
        let (side, slice_qty, remaining) = match self.twap_pending.as_ref() {
            Some(p) => (p.side, p.slice_qty, p.slices_remaining),
            None    => return Ok(()),
        };

        let order = self.core.order_factory().market(
            self.iid, side, slice_qty,
            None, None, None, None, None, None, None,
        );
        self.submit_order(order, None, None, None)?;

        let new_remaining = remaining - 1;
        if new_remaining == 0 {
            self.twap_pending = None;
        } else {
            self.twap_pending.as_mut().unwrap().slices_remaining = new_remaining;
            let interval_ns = self.exec_cfg.twap_interval_secs * 1_000_000_000;
            let timer_result = self.clock().set_timer_ns(
                "cctr-twap", interval_ns, None, None, None, None, None,
            );
            if let Err(e) = timer_result {
                tracing::warn!(error = %e, "CctrStrategy: failed to reschedule TWAP timer");
                self.twap_pending = None;
            }
        }
        Ok(())
    }
}

impl DataActor for CctrStrategy {
    fn on_start(&mut self) -> anyhow::Result<()> {
        ensure_custom_data_registered::<NakedPocEvent>();
        ensure_custom_data_registered::<NakedPocInvalidatedEvent>();
        ensure_custom_data_registered::<UntouchedOpenEvent>();
        ensure_custom_data_registered::<UntouchedOpenInvalidatedEvent>();
        ensure_custom_data_registered::<SinglePrintEvent>();
        ensure_custom_data_registered::<SinglePrintInvalidatedEvent>();
        ensure_custom_data_registered::<MarketProfileSnapshot>();
        ensure_custom_data_registered::<OpenInterestEvent>();

        self.subscribe_data(parsed_tick_data_type(), None, None);
        self.subscribe_mark_prices(self.iid, None, None);
        self.subscribe_bars(self.bar_type_daily, None, None);
        // TODO(NT 0.57+): register series_inds via register_indicator_for_bars(bar_type_daily, ...)
        //   once DataActor auto-dispatches bars to registered indicators.
        self.subscribe_data(DataType::new("NakedPocEvent", None, None), None, None);
        self.subscribe_data(DataType::new("NakedPocInvalidatedEvent", None, None), None, None);
        self.subscribe_data(DataType::new("UntouchedOpenEvent", None, None), None, None);
        self.subscribe_data(DataType::new("UntouchedOpenInvalidatedEvent", None, None), None, None);
        self.subscribe_data(DataType::new("SinglePrintEvent", None, None), None, None);
        self.subscribe_data(DataType::new("SinglePrintInvalidatedEvent", None, None), None, None);
        self.subscribe_data(DataType::new("MarketProfileSnapshot", None, None), None, None);
        self.subscribe_data(DataType::new("OpenInterestEvent", None, None), None, None);
        self.subscribe_data(session_snapshot_data_type(), None, None);

        let rehydrated = self.try_restore_persisted_state()?;
        if !rehydrated {
            self.recover_state_from_cache()?;
        }

        let interval_ns = self.state_check_interval_s * 1_000_000_000;
        if let Err(e) = self.clock().set_timer_ns(
            "cctr-state-check", interval_ns, None, None, None, None, None,
        ) {
            tracing::warn!(error = %e, "CctrStrategy: failed to register state-check timer");
        }

        if self.state_store.is_some() {
            if let Err(e) = self.clock().set_timer_ns(
                "cctr-state-persist", 300_000_000_000u64, None, None, None, None, None,
            ) {
                tracing::warn!(error = %e, "CctrStrategy: failed to register state-persist timer");
            }
        }

        Ok(())
    }

    fn on_data(&mut self, data: &CustomData) -> anyhow::Result<()> {
        match data.data_type.type_name() {
            "NakedPocEvent" => {
                if let Some(ev) = data.data.as_any().downcast_ref::<NakedPocEvent>() {
                    let key = ((ev.poc_price * 1000.0).round() as i64, ev.ts_event.as_u64());
                    self.active_npocs.insert(key, ev.clone());
                }
            }
            // Invalidation: buffer the removal; apply at next bar close so the
            // strategy can still see this level as confluence for the bar that
            // touched it. See `apply_pending_invalidations`.
            "NakedPocInvalidatedEvent" => {
                if let Some(ev) =
                    data.data.as_any().downcast_ref::<NakedPocInvalidatedEvent>()
                {
                    self.pending_npoc_invalidations
                        .insert((ev.formed_ts.as_u64(), (ev.poc_price * 1000.0).round() as i64));
                }
            }
            "UntouchedOpenEvent" => {
                if let Some(ev) = data.data.as_any().downcast_ref::<UntouchedOpenEvent>() {
                    let key = ((ev.open_price * 1000.0).round() as i64, ev.ts_event.as_u64());
                    self.active_uos.insert(key, ev.clone());
                }
            }
            "UntouchedOpenInvalidatedEvent" => {
                if let Some(ev) =
                    data.data.as_any().downcast_ref::<UntouchedOpenInvalidatedEvent>()
                {
                    self.pending_uo_invalidations
                        .insert((ev.formed_ts.as_u64(), (ev.open_price * 1000.0).round() as i64));
                }
            }
            "SinglePrintEvent" => {
                if let Some(ev) = data.data.as_any().downcast_ref::<SinglePrintEvent>() {
                    let key = ((ev.price * 1000.0).round() as i64, ev.ts_event.as_u64());
                    self.active_sps.insert(key, ev.clone());
                }
            }
            "SinglePrintInvalidatedEvent" => {
                if let Some(ev) =
                    data.data.as_any().downcast_ref::<SinglePrintInvalidatedEvent>()
                {
                    self.pending_sp_invalidations
                        .insert((ev.formed_ts.as_u64(), (ev.price * 1000.0).round() as i64));
                }
            }
            "OpenInterestEvent" => {
                if let Some(ev) = data.data.as_any().downcast_ref::<OpenInterestEvent>() {
                    self.open_interest.update(ev);
                }
            }
            "SessionSnapshot" => {
                if let Some(snap) = data.data.as_any().downcast_ref::<SessionSnapshot>() {
                    self.session_template = Some(snap.clone());
                }
            }
            "ParsedTick" => {
                if let Some(pt) = data.data.as_any().downcast_ref::<ParsedTick>() {
                    let ts_ns = pt.ts_event.as_u64() as i64;
                    let price = pt.price;

                    // Circuit-breaker rollover check (also from the tick
                    // side, since when the breaker is tripped there are
                    // no decisions / no fills to drive `on_order_filled`'s
                    // rollover path — without this, the breaker stays
                    // stuck forever past the trip day).
                    if self.cb_config.is_some() {
                        let day = ts_ns / 86_400_000_000_000_i64;
                        if day != self.cb_current_day && self.cb_current_day >= 0 {
                            tracing::info!(
                                day,
                                "CctrStrategy: circuit-breaker counters + kill switch reset on UTC day rollover (tick-side)"
                            );
                            self.cb_current_day = day;
                            self.cb_daily_pnl_usd = 0.0;
                            self.cb_consecutive_losses = 0;
                            self.cb_daily_trade_count = 0;
                            if let Some(ks) = &self.kill_switch {
                                ks.store(false, Ordering::SeqCst);
                            }
                        }
                    }
                    if self.entry_withdrawn {
                        self.withdraw_entry()?;
                    }
                    let size  = pt.size;
                    let side  = match pt.side {
                        nautilus_model::enums::AggressorSide::Buyer  => "B",
                        nautilus_model::enums::AggressorSide::Seller => "S",
                        _                                             => "N",
                    };

                    // Tick-level SL/TP guard. Fires the moment a level is crossed
                    // by an individual trade tick, instead of waiting for the
                    // next 44×26 tick-reversal bar to close. Eliminates the
                    // MAE>5% wick-out bucket from the 6.5-year analysis.
                    // Guard is set on accepted entry in `dispatch_decision`
                    // and cleared there on any accepted exit, so each open
                    // position has exactly one armed guard at a time.
                    if let Some(g) = self.tick_sl_guard.clone() {
                        let sl_hit = if g.is_long {
                            price <= g.sl_price
                        } else {
                            price >= g.sl_price
                        };
                        let tp_hit = g.tp_price.is_some_and(|tp| {
                            if g.is_long { price >= tp } else { price <= tp }
                        });
                        if sl_hit || tp_hit {
                            let exit_side = match (g.is_long, sl_hit) {
                                (true,  true)  => Side::LongExitSl,
                                (true,  false) => Side::LongExitTp,
                                (false, true)  => Side::ShortExitSl,
                                (false, false) => Side::ShortExitTp,
                            };
                            // Label distinguishes the four cases so the
                            // trade-exits CSV writer can classify properly:
                            //   tick_sl           — original SL hit, real loss
                            //   tick_sl_be        — break-even SL after TP1
                            //   tick_tp2          — full TP target (after a TP1)
                            //   tick_tp           — first TP hit (no prior TP1)
                            let label_str = if sl_hit {
                                if g.moved_to_breakeven { "tick_sl_be" } else { "tick_sl" }
                            } else if g.moved_to_breakeven {
                                "tick_tp2"
                            } else {
                                "tick_tp"
                            };
                            let exit_decision = Decision {
                                side: exit_side,
                                entry: price,
                                stop_loss: None,
                                take_profit: None,
                                exit_size_pct: Some(1.0),
                                label: Some(label_str.to_string()),
                                ts_override: None,
                                extra: None,
                            };
                            let ts_ms = ts_ns / 1_000_000;
                            // dispatch_decision will clear `tick_sl_guard` via
                            // the `is_exit` branch in its body.
                            self.dispatch_decision(exit_decision, ts_ms)?;
                        }
                    }

                    if self.strategy.trades_on_ticks() {
                        let trade = TradeView {
                            ts_ms: ts_ns / 1_000_000,
                            price,
                            size,
                            side_is_sell: side == "S",
                        };
                        let ctx = Context::new(
                            &self.series_history,
                            &self.candle_history,
                            self.candle_history.len().saturating_sub(1),
                            &self.pivots_buffer,
                            &[],
                        );
                        let mut trace = TraceLog::new();
                        if let Some(decision) = self.strategy.update_trade(&trade, &ctx, &mut trace) {
                            self.dispatch_decision(decision, trade.ts_ms)?;
                        }
                    }

                    if let Some(ref rx) = self.book_rx {
                        let guard = rx.borrow();
                        if let Some(ref snap) = *guard {
                            self.strategy.push_book_snapshot(snap);
                        }
                    }

                    // NOTE: inline tick-level invalidation removed (was killing levels
                    // exactly when they were needed for confluence matching at bar close).
                    // The historical aggregator emits NakedPoc/UO/SinglePrintInvalidatedEvent
                    // at every touch, and the on_data handlers above already retain-out the
                    // matching entries. Catalog events fire in time-sorted replay, so the
                    // active_* lists stay consistent without per-tick retain spam.

                    if self.fsm.is_none() {
                        let price_tick = 10f64.powi(-(self.price_precision as i32));
                        self.fsm = Some(TrendReversalFsm::new(self.tick_trend, self.tick_reversal, price, ts_ns, price_tick));
                    } else {
                        for bar in self.fsm.as_mut().unwrap().process_tick(ts_ns, price, size, side) {
                            // Publish to Redis so the finplot chart can render TR-bar candles
                            // for the backtest period (Live mode also publishes via TrendReversalActor;
                            // this duplicate emission in backtest mode is what populates the historical
                            // stream the finplot UI needs).
                            if let Some(ref tx) = self.tx {
                                let in_replay = matches!(
                                    self.replay_until_ts_ms,
                                    Some(until) if bar.ts_close_ns / 1_000_000 <= until
                                );
                                if !in_replay {
                                    let _ = tx.send(RedisMsg::TrendReversal {
                                        stream_key: self.tr_bar_stream_key.clone(),
                                        bar:        bar.clone(),
                                    });
                                }
                            }
                            let open_interest = self.open_interest.at(bar.ts_close_ns as u64);
                            let cv = tr_bar_to_candle_view(&bar, open_interest);
                            self.process_tr_bar(cv)?;
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn on_bar(&mut self, bar: &Bar) -> anyhow::Result<()> {
        if bar.bar_type == self.bar_type_daily {
            self.prev_day_high  = f64::from(bar.high);
            self.prev_day_low   = f64::from(bar.low);
            self.prev_day_close = f64::from(bar.close);
        }
        Ok(())
    }

    fn on_mark_price(&mut self, mark_price: &MarkPriceUpdate) -> anyhow::Result<()> {
        if mark_price.instrument_id != self.iid { return Ok(()); }
        let price = mark_price.value.as_f64();
        let ts_ms = (mark_price.ts_event.as_u64() / 1_000_000) as i64;
        let ctx = Context::new(
            &self.series_history,
            &self.candle_history,
            self.candle_history.len().saturating_sub(1),
            &self.pivots_buffer,
            &[],
        );
        let mut trace = TraceLog::new();
        if let Some(decision) = self.strategy.update_mark_price(price, &ctx, &mut trace) {
            self.dispatch_decision(decision, ts_ms)?;
        }
        Ok(())
    }

    fn on_order_filled(&mut self, event: &OrderFilled) -> anyhow::Result<()> {
        if self.pending_entry_id == Some(event.client_order_id) {
            let (complete, average) = {
                let cache = self.cache();
                let order = cache.order(&event.client_order_id);
                let complete = order.as_ref().is_none_or(|order| order.is_closed());
                (complete, order.and_then(|order| order.avg_px()))
            };
            if complete {
                self.pending_entry_id = None;
            }
            self.strategy.on_entry_filled(average.unwrap_or(event.last_px.as_f64()));
            if self.entry_withdrawn && self.tick_sl_guard.is_none() {
                // Filled before the cancel arrived. This stop is always hit, so the guard
                // closes the position at once.
                let is_long = event.order_side == OrderSide::Buy;
                self.tick_sl_guard = Some(TickSlGuard {
                    is_long,
                    sl_price: if is_long { f64::INFINITY } else { f64::NEG_INFINITY },
                    tp_price: None,
                    entry_price: event.last_px.as_f64(),
                    moved_to_breakeven: false,
                });
            }
        }
        let still_open = {
            let cache = self.cache();
            !cache.positions_open(None, Some(&self.iid), None, None, None).is_empty()
        };
        if !still_open {
            // Position fully closed — reset exit dedup guard so the next trade can emit exits.
            self.last_exit_signal = None;
            if self.recovered_side.is_some() {
                tracing::info!(
                    iid = %self.iid,
                    "CctrStrategy: recovered position closed — resuming normal entry logic"
                );
                self.recovered_side = None;
            }

            // Circuit breaker: when a closing fill arrives and breaker config
            // is present, look up the just-closed position's realised PnL,
            // update day counters, and trip the kill switch on any threshold
            // breach. Day rollover (UTC) resets counters + kill switch.
            if let Some(cb) = self.cb_config.clone() {
                // `cache.position(pos_id)` was returning None during the
                // fill-event dispatch (event arrives before the position
                // update lands in `cache.positions`). Walk `positions_closed`
                // and pick the most recently closed one for this instrument
                // — that's the one that just closed. Works reliably because
                // we only enter this branch when `still_open == false`.
                let (pnl_usd, ts_ns, debug_state) = {
                    let cache = self.cache();
                    let closed = cache.positions_closed(None, Some(&self.iid), None, None, None);
                    if let Some(pos) = closed
                        .into_iter()
                        .filter(|p| {
                            p.is_closed()
                                && p.realized_pnl.is_some()
                                && p.avg_px_close.is_some_and(|x| x > 0.0)
                        })
                        .max_by_key(|p| p.ts_closed.map(|t| t.as_u64()).unwrap_or(0))
                    {
                        let pnl_btc = pos.realized_pnl.unwrap().as_f64();
                        let close_px = pos.avg_px_close.unwrap();
                        (pnl_btc * close_px, event.ts_event.as_u64() as i64, "ok")
                    } else {
                        (f64::NAN, 0, "no_closed_positions")
                    }
                };
                tracing::debug!(pnl_usd, debug_state, "cb: closing fill seen");

                if !pnl_usd.is_nan() {
                        // Daily rollover: 86_400_000_000_000 ns/day.
                        let day = ts_ns / 86_400_000_000_000_i64;
                        if day != self.cb_current_day {
                            if self.cb_current_day >= 0 {
                                tracing::info!(
                                    day,
                                    "CctrStrategy: circuit-breaker counters + kill switch reset on UTC day rollover"
                                );
                            }
                            self.cb_current_day = day;
                            self.cb_daily_pnl_usd = 0.0;
                            self.cb_consecutive_losses = 0;
                            self.cb_daily_trade_count = 0;
                            if let Some(ks) = &self.kill_switch {
                                ks.store(false, Ordering::SeqCst);
                            }
                        }

                        self.cb_daily_pnl_usd += pnl_usd;
                        self.cb_daily_trade_count += 1;
                        if pnl_usd < 0.0 {
                            self.cb_consecutive_losses += 1;
                        } else if pnl_usd > 0.0 {
                            self.cb_consecutive_losses = 0;
                        }

                        let reason: Option<String> =
                            if self.cb_consecutive_losses > cb.max_consecutive_losses {
                                Some(format!(
                                    "consecutive_losses={} > max={}",
                                    self.cb_consecutive_losses, cb.max_consecutive_losses
                                ))
                            } else if -self.cb_daily_pnl_usd > cb.max_daily_loss_usd {
                                Some(format!(
                                    "daily_loss_usd={:.0} > max={:.0}",
                                    -self.cb_daily_pnl_usd, cb.max_daily_loss_usd
                                ))
                            } else if self.cb_daily_trade_count > cb.max_trades_per_day {
                                Some(format!(
                                    "daily_trades={} > max={}",
                                    self.cb_daily_trade_count, cb.max_trades_per_day
                                ))
                            } else {
                                None
                            };

                    if let Some(reason) = reason {
                        if let Some(ks) = &self.kill_switch {
                            let was_tripped = ks.swap(true, Ordering::SeqCst);
                            if !was_tripped {
                                tracing::warn!(
                                    reason,
                                    daily_pnl_usd = self.cb_daily_pnl_usd,
                                    consecutive_losses = self.cb_consecutive_losses,
                                    daily_trades = self.cb_daily_trade_count,
                                    "CctrStrategy: CIRCUIT BREAKER TRIPPED (entry signals paused until UTC day rollover)"
                                );
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn on_order_canceled(&mut self, event: &OrderCanceled) -> anyhow::Result<()> {
        if self.pending_entry_id == Some(event.client_order_id) {
            if !self.entry_withdrawn {
                tracing::warn!(
                    order_id = %event.client_order_id,
                    "CctrStrategy: entry order canceled — clearing pending entry"
                );
            }
            self.pending_entry_id = None;
            self.strategy.on_entry_missed();
        }
        Ok(())
    }
}
