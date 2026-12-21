use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use nautilus_common::actor::DataActor;
use nautilus_model::data::{CustomData, DataType, bar::Bar, prices::MarkPriceUpdate};
use nautilus_model::data::bar::BarType;
use nautilus_common::timer::TimeEvent;
use nautilus_model::enums::{ContingencyType, OrderSide, PositionSide};
use nautilus_model::events::{OrderCanceled, OrderDenied, OrderFilled, OrderRejected};
use nautilus_model::identifiers::{ClientOrderId, InstrumentId, StrategyId};
use nautilus_model::orders::Order;
use nautilus_model::types::{Price, Quantity};
use tokio::sync::mpsc::UnboundedSender;

use nautilus_trading::{nautilus_strategy, strategy::{Strategy, StrategyConfig, StrategyCore, StrategyNative}};

use indicators_core::candle_view::CandleView;
use indicators_core::indicator::{Indicator, PivotIndicator, PivotIndicatorFactory, SeriesIndicatorFactory};
use indicators_core::prelude::PivotEmission;

use strategy_core::context::Context;
use strategy_core::runtime::{DynStrategy, Requirement, ReqKind, StrategyFactory, StrategyInitContext};
use strategy_core::state_store::StrategyStateStore;
use strategy_core::types::{Decision, Side, TraceLog, DecisionExtra};

use nautilus_core::UnixNanos;
use nautilus_serialization::arrow::custom::ensure_custom_data_registered;
use historical_events::{OpenInterestEvent, SfpSweepEvent};
use crate::actors::catalog_sink::CatalogSink;
use super::open_interest::LatestOpenInterest;

/// Every key `RedisMsg::ZoneEvent` actually consumes. Keep in sync with the
/// struct in redis_publisher.rs.
const ZONE_EVENT_KEYS: &[&str] = &[
    "ts_ms", "zone_id", "event", "side", "zone_price", "level_desc", "ts_armed",
    "reaction_extreme", "fib_lo", "fib_hi", "fib_level", "zp_flags", "outcome", "arm",
    "episode_seq", "range_widen_seq", "top_set_ts", "bot_set_ts",
];

/// Warn when a strategy emits a zone-event key nobody reads.
///
/// Zone events cross the strategy_core → nautilus boundary as untyped
/// `serde_json::Value` and are coerced field-by-field by NAME into a fixed
/// struct, with `unwrap_or` defaults. So adding a field to the producer's
/// `json!` and forgetting the struct compiles clean, runs clean, and silently
/// drops the field — a research artifact that looks complete and isn't.
///
/// Detect over-supply, not under-supply: `cctr_zone_fib` legitimately omits keys
/// (`fib_level` on non-fib events), so a required-key check would be all noise.
/// Cheap enough to leave on — zone events are sparse relative to bars.
impl BarOrderStrategy {
    /// Append one sweep to the Parquet census.
    ///
    /// Only `level_desc` "sweep_top"/"sweep_bot" rows are census events —
    /// cctr_zone_fib's advanced/fib/terminated zone rows share this side-channel
    /// and are not sweeps.
    fn push_census_event(
        &mut self,
        ev: &serde_json::Value,
        cv: &CandleView,
    ) -> anyhow::Result<()> {
        let get_f = |k: &str| ev.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0);
        let get_i = |k: &str| ev.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
        let get_s = |k: &str| ev.get(k).and_then(|v| v.as_str()).unwrap_or("");

        let level_desc = get_s("level_desc");
        if level_desc != "sweep_top" && level_desc != "sweep_bot" {
            return Ok(());
        }

        let flags = get_s("zp_flags");
        // Substring matching mirrors the finplot consumer. Safe only because no
        // flag is a substring of another — keep it that way.
        let has = |f: &str| flags.split('+').any(|t| t == f);
        let div_cvd = has("div_cvd");
        let div_oi = has("div_oi");
        let div_obv = has("div_obv");

        let ts_ns = (get_i("ts_ms") as u64).saturating_mul(1_000_000);
        let sweep = SfpSweepEvent {
            instrument_id: self.iid,
            side: get_s("side").to_string(),
            swept_boundary: get_f("zone_price"),
            sweep_extreme: get_f("reaction_extreme"),
            bar_open: cv.open,
            bar_high: cv.high,
            bar_low: cv.low,
            bar_close: cv.close,
            arm: get_s("arm").to_string(),
            div_cvd,
            div_oi,
            div_obv,
            div_any: div_cvd || div_oi || div_obv,
            in_position: has("in_position"),
            exit_bar: has("exit_bar"),
            entered: get_s("outcome") == "entered",
            range_lo: get_f("fib_lo"),
            range_hi: get_f("fib_hi"),
            episode_seq: get_i("episode_seq"),
            range_widen_seq: get_i("range_widen_seq"),
            top_set_ts: get_i("top_set_ts"),
            bot_set_ts: get_i("bot_set_ts"),
            ts_event: UnixNanos::from(ts_ns),
            ts_init: UnixNanos::from(ts_ns),
        };
        self.census_sink
            .push(CustomData::from_arc(std::sync::Arc::new(sweep)), ts_ns as i64)
    }
}

fn warn_unknown_zone_event_keys(ev: &serde_json::Value) {
    let Some(obj) = ev.as_object() else { return };
    for k in obj.keys() {
        if !ZONE_EVENT_KEYS.contains(&k.as_str()) {
            eprintln!(
                "[zone_event] WARNING: key '{k}' is emitted but never read — it is \
                 being silently dropped. Add it to RedisMsg::ZoneEvent (redis_publisher.rs) \
                 and to ZONE_EVENT_KEYS."
            );
        }
    }
}

use crate::actors::indicator::{bar_to_candle_view, make_bar_type};
use crate::actors::tick_accumulator::TickAccumulator;
use crate::actors::tick_fanout::{ParsedTick, parsed_tick_data_type};
use crate::config::BarOrderStrategyConfig;
use crate::redis_publisher::RedisMsg;

/// A native Nautilus `Strategy` that wraps any `strategy_core` strategy and submits
/// live orders via the Nautilus execution engine.
///
/// Covers all OHLCV-bar-based strategies: `ema_cross`, `rsi_reversal`, `pivot_breakout`,
/// `hour_flip`, `divergence_test`, and (with `with_tick_enrichment = true`) `range_trading`.
pub struct BarOrderStrategy {
    core: StrategyCore,
    iid: InstrumentId,
    bar_type: BarType,
    strategy: Box<dyn DynStrategy>,
    requirements: Vec<Requirement>,
    series_inds: Vec<Option<Box<dyn Indicator>>>,
    pivot_inds: Vec<Option<Box<dyn PivotIndicator>>>,
    candle_history: Vec<CandleView>,
    series_history: Vec<Vec<f64>>,
    pivots_buffer: Vec<Vec<PivotEmission>>,
    buffer_capacity: usize,
    trade_size: Quantity,
    stream_key: String,
    /// Redis stream for OHLCV bars (so finplot's `nautilus` candle source has candles).
    bar_stream_key: String,
    /// Redis stream for the strategy's own zigzag pivots + range boundaries (finplot overlay).
    pivot_stream_key: String,
    /// Redis stream for strategy overlay events (SFP / divergence markers) via `drain_zone_events`.
    zone_stream_key: String,
    /// Parquet sink for the sweep census. Engine-side on purpose: the Redis zone
    /// stream is MAXLEN-trimmed and DELed on every `--no-resume` run, so a
    /// Redis-sourced census races its own cleanup. Disabled unless `census_path`
    /// is set. Flushes on Drop.
    census_sink: CatalogSink,
    tx: Option<UnboundedSender<RedisMsg>>,
    tick_acc: Option<TickAccumulator>,
    open_interest: LatestOpenInterest,
    /// When true, entry orders are submitted as bracket order lists (entry + SL + TP).
    use_bracket_orders: bool,
    /// ClientOrderId of the in-flight entry order; prevents double-submission.
    pending_entry_id: Option<ClientOrderId>,
    /// Decimal places used when converting stop_loss/take_profit f64 to Price.
    price_precision: u8,
    /// Side of an open position recovered from NT cache on startup; None = no live position known.
    recovered_side: Option<PositionSide>,
    /// How often (seconds) to run the cache-vs-state divergence check.
    state_check_interval_s: u64,
    /// When false: emit Redis signals only, no order submission. Mirrors StrategyActor behaviour.
    submit_orders: bool,
    /// Watch receiver for L2 BookSnapshot — reserved for future bar-strategy absorption use.
    /// None in backtest or when no [[actors.order_book]] block is configured.
    book_rx: Option<crate::actors::BookSnapshotReceiver>,
    /// Stable strategy id string used as part of the Redis state key.
    strategy_id_str: String,
    /// Optional Redis-backed state store for crash-recovery rehydration.
    state_store: Option<Arc<dyn StrategyStateStore>>,
}

nautilus_strategy!(BarOrderStrategy, {
    fn on_order_rejected(&mut self, event: OrderRejected) {
        tracing::warn!(
            order_id = %event.client_order_id,
            reason   = %event.reason,
            "BarOrderStrategy: order rejected — clearing pending entry"
        );
        self.pending_entry_id = None;
    }

    fn on_order_denied(&mut self, event: OrderDenied) {
        tracing::warn!(
            order_id = %event.client_order_id,
            reason   = %event.reason,
            "BarOrderStrategy: order denied — clearing pending entry"
        );
        self.pending_entry_id = None;
    }

    fn on_time_event(&mut self, event: &TimeEvent) -> anyhow::Result<()> {
        if event.name == "bar-state-persist" {
            self.persist_state_unconditional();
            return Ok(());
        }
        if event.name != "bar-state-check" {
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
                    "BarOrderStrategy state-check: recovered_side set but no open position — resetting"
                );
                self.recovered_side = None;
            }
            (None, _) if has_position => {
                tracing::error!(
                    iid = %self.iid,
                    "BarOrderStrategy state-check: unexpected open position — attempting recovery"
                );
                self.recover_state_from_cache()?;
            }
            _ => {}
        }
        Ok(())
    }
});

impl fmt::Debug for BarOrderStrategy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BarOrderStrategy({})", self.stream_key)
    }
}

/// Convert an f64 price to a NT Price using the given decimal precision.
fn price_from_f64(val: f64, precision: u8) -> anyhow::Result<Price> {
    Price::from_str(&format!("{:.prec$}", val, prec = precision as usize))
        .map_err(|e| anyhow::anyhow!("price parse '{}' prec={}: {}", val, precision, e))
}

impl BarOrderStrategy {
    fn build(
        cfg:     &BarOrderStrategyConfig,
        tx:      Option<UnboundedSender<RedisMsg>>,
        book_rx: Option<crate::actors::BookSnapshotReceiver>,
    ) -> anyhow::Result<Self> {
        let bar_type = make_bar_type(&cfg.instrument_id, cfg.bar_step, &cfg.bar_aggregation)?;
        let bar_key  = format!("{}-{}", cfg.bar_step, cfg.bar_aggregation.to_uppercase());
        let label    = cfg.label.as_deref().unwrap_or(cfg.strategy_id.as_str());

        let init_ctx = StrategyInitContext {
            source:    "ohlcv".to_string(),
            timeframe: bar_key.clone(),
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
                            Err(e)   => anyhow::bail!(
                                "BarOrderStrategy '{}' series req '{}': {}",
                                cfg.strategy_id, req.id, e
                            ),
                        },
                        None => anyhow::bail!(
                            "BarOrderStrategy '{}': unknown series indicator '{}'",
                            cfg.strategy_id, req.id
                        ),
                    }
                }
                ReqKind::Pivots => {
                    match inventory::iter::<PivotIndicatorFactory>
                        .into_iter()
                        .find(|f| f.id == req.id.as_str())
                    {
                        Some(f) => match (f.ctor)(&req.params) {
                            Ok(ind)  => pivot_inds[i] = Some(ind),
                            Err(e)   => anyhow::bail!(
                                "BarOrderStrategy '{}' pivot req '{}': {}",
                                cfg.strategy_id, req.id, e
                            ),
                        },
                        None => anyhow::bail!(
                            "BarOrderStrategy '{}': unknown pivot indicator '{}'",
                            cfg.strategy_id, req.id
                        ),
                    }
                }
            }
        }

        let series_history = vec![Vec::with_capacity(buffer_capacity); req_count];
        let candle_history = Vec::with_capacity(buffer_capacity);
        let pivots_buffer  = vec![Vec::new(); req_count];

        let iid        = InstrumentId::from(cfg.instrument_id.as_str());
        let stream_key = format!("signal:{}:{}:{}", cfg.instrument_id, bar_key, label);
        let bar_stream_key = format!("bar:{}:{}", cfg.instrument_id, bar_key);
        let pivot_stream_key = format!("pivot:{}:{}:{}", cfg.instrument_id, bar_key, label);
        let zone_stream_key  = format!("zone:{}:{}:{}", cfg.instrument_id, bar_key, label);
        let sid        = format!("BarOrderStrategy-{}-{}-{}", cfg.instrument_id, bar_key, label);
        let trade_size = Quantity::from(cfg.trade_size.as_str());
        let tick_acc   = cfg.with_tick_enrichment.unwrap_or(false).then(TickAccumulator::new);

        // Sweep census (Parquet). The arrow schema must be registered before the
        // first write or the encoder cannot serialise the type.
        let census_sink = match cfg.census_path.as_deref().filter(|p| !p.is_empty()) {
            Some(p) => {
                ensure_custom_data_registered::<SfpSweepEvent>();
                let path = std::path::PathBuf::from(p);
                // Loud, because the silent-stale-write failure mode is invisible:
                // write_custom_data_batch returns Ok WITHOUT writing when the target
                // file exists, and says so only at info! — which RUST_LOG=warn drops.
                if path.join("data").exists() {
                    eprintln!(
                        "[census] WARNING: {p} already contains data/. Parquet writes are \
                         SKIPPED for existing files, so this run may silently keep a STALE \
                         census. Use a fresh run-scoped directory."
                    );
                }
                std::fs::create_dir_all(&path).ok();
                eprintln!("[census] writing SfpSweepEvent parquet to {p}");
                CatalogSink::new(Some(path))
            }
            None => CatalogSink::disabled(),
        };

        Ok(Self {
            core: StrategyCore::new(StrategyConfig {
                strategy_id: Some(StrategyId::from(sid.as_str())),
                ..Default::default()
            }),
            iid,
            bar_type,
            strategy,
            requirements,
            series_inds,
            pivot_inds,
            candle_history,
            series_history,
            pivots_buffer,
            buffer_capacity,
            trade_size,
            stream_key,
            bar_stream_key,
            pivot_stream_key,
            zone_stream_key,
            census_sink,
            tx,
            tick_acc,
            open_interest: LatestOpenInterest::new(iid),
            use_bracket_orders: cfg.use_bracket_orders.unwrap_or(false),
            pending_entry_id: None,
            price_precision: cfg.price_precision,
            recovered_side: None,
            state_check_interval_s: cfg.state_check_interval_s,
            submit_orders: cfg.submit_orders,
            book_rx,
            strategy_id_str: sid,
            state_store: None,
        })
    }

    pub fn new_live(
        cfg:         &BarOrderStrategyConfig,
        tx:          UnboundedSender<RedisMsg>,
        book_rx:     Option<crate::actors::BookSnapshotReceiver>,
        state_store: Option<Arc<dyn StrategyStateStore>>,
    ) -> anyhow::Result<Self> {
        let mut s = Self::build(cfg, Some(tx), book_rx)?;
        if cfg.use_bracket_orders.is_none() {
            s.use_bracket_orders = true;
        }
        s.state_store = state_store;
        Ok(s)
    }

    pub fn new_backtest(
        cfg: &BarOrderStrategyConfig,
        tx:  Option<UnboundedSender<RedisMsg>>,
    ) -> anyhow::Result<Self> {
        let mut s = Self::build(cfg, tx, None)?;
        s.use_bracket_orders = false;
        // In backtest, bars are aggregated INTERNALLY by the engine from the
        // trade-tick stream (live uses External bars from a separate feed).
        s.bar_type = crate::actors::indicator::make_bar_type_src(
            &cfg.instrument_id, cfg.bar_step, &cfg.bar_aggregation,
            nautilus_model::enums::AggregationSource::Internal,
        )?;
        Ok(s)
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
                    "BarOrderStrategy: persisted state shows active pos but cache is empty — clearing, falling back to recover_state_from_cache"
                );
                store.delete(&self.strategy_id_str, &self.iid.to_string());
                return Ok(false);
            }
            self.strategy.restore_pos(saved)?;
            tracing::info!(iid = %self.iid, "BarOrderStrategy: rehydrated Pos state from Redis — skipping recover_state_from_cache");
            return Ok(true);
        }
        Ok(false)
    }

    fn process_bar_cv(&mut self, cv: CandleView) -> anyhow::Result<()> {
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

        // Publish the OHLCV bar so finplot's `nautilus` candle source has candles
        // to draw (the engine aggregates these internally; nothing else emits them).
        if let Some(ref tx) = self.tx {
            let _ = tx.send(RedisMsg::Bar {
                stream_key: self.bar_stream_key.clone(),
                ts_ms:      cv.ts_ms,
                open:       cv.open,
                high:       cv.high,
                low:        cv.low,
                close:      cv.close,
                volume:     cv.volume,
            });
        }

        // Publish the strategy's own zigzag pivots + range boundaries to Redis so
        // finplot can render them (zigzag polyline + range_top/range_bottom lines).
        if let Some(ref tx) = self.tx {
            for emissions in &self.pivots_buffer {
                for em in emissions {
                    let _ = tx.send(RedisMsg::Pivot {
                        stream_key: self.pivot_stream_key.clone(),
                        ts_ms:      em.ts_ms,
                        price:      em.price,
                        is_high:    em.is_high,
                        pivot_kind: em.pivot_kind.clone(),
                        cum_volume: em.cum_volume,
                        label_text: em.label.clone(),
                    });
                }
            }
        }

        self.candle_history.push(cv);
        let current_idx = self.candle_history.len() - 1;

        let ctx = Context::new(
            &self.series_history,
            &self.candle_history,
            current_idx,
            &self.pivots_buffer,
            &[],
        );

        let mut trace = TraceLog::new();
        let decision = self.strategy.update(&self.candle_history[current_idx], &ctx, &mut trace);
        self.persist_state();
        if let Some(decision) = decision {
            let ts_ms = decision.ts_override.unwrap_or(self.candle_history[current_idx].ts_ms);
            self.dispatch_decision(decision, ts_ms)?;
        }

        // Drain strategy overlay events (SFP / divergence markers) → Redis zone
        // stream + the Parquet census. ONE drain site only: drain_zone_events is a
        // mem::take, so a second drain would silently get nothing.
        let zone_events = self.strategy.drain_zone_events();
        if !zone_events.is_empty() && self.census_sink.is_enabled() {
            for ev in &zone_events {
                if let Err(e) = self.push_census_event(ev, &cv) {
                    eprintln!("[census] push failed: {e}");
                }
            }
        }
        if !zone_events.is_empty() {
            if let Some(ref tx) = self.tx {
                for ev in zone_events {
                    let get_f = |k: &str| ev.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0);
                    let get_i = |k: &str| ev.get(k).and_then(|v| v.as_i64()).unwrap_or(0);
                    let get_u = |k: &str| ev.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
                    let get_s = |k: &str| ev.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
                    warn_unknown_zone_event_keys(&ev);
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
                        arm:              get_s("arm"),
                        episode_seq:      get_u("episode_seq"),
                        range_widen_seq:  get_u("range_widen_seq"),
                        top_set_ts:       get_i("top_set_ts"),
                        bot_set_ts:       get_i("bot_set_ts"),
                    });
                }
            }
        }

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

    fn dispatch_decision(&mut self, decision: Decision, ts_ms: i64) -> anyhow::Result<()> {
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

        if self.submit_orders {
            match decision.side {
                Side::LongEnter => {
                    if self.pending_entry_id.is_some() {
                        return Ok(());
                    }
                    if self.recovered_side.is_some() {
                        tracing::debug!(iid = %self.iid, "BarOrderStrategy: skipping LongEnter — recovered position still open");
                        return Ok(());
                    }
                    if self.use_bracket_orders
                        && decision.stop_loss.is_some()
                        && decision.take_profit.is_some()
                    {
                        let sl_price = price_from_f64(decision.stop_loss.unwrap(), self.price_precision)?;
                        let tp_price = price_from_f64(decision.take_profit.unwrap(), self.price_precision)?;
                        let orders = self.core.order_factory().bracket()
                            .instrument_id(self.iid)
                            .order_side(OrderSide::Buy)
                            .quantity(self.trade_size)
                            .tp_price(tp_price)
                            .sl_trigger_price(sl_price)
                            .tp_post_only(false)
                            .contingency_type(ContingencyType::Oco)
                            .call();
                        if let Some(entry) = orders.first() {
                            self.pending_entry_id = Some(entry.client_order_id());
                        }
                        self.submit_order_list(orders, None, None, None)?;
                    } else {
                        let order = self.core.order_factory().market(
                            self.iid, OrderSide::Buy, self.trade_size,
                            None, None, None, None, None, None, None,
                        );
                        self.submit_order(order, None, None, None)?;
                    }
                }
                Side::ShortEnter => {
                    if self.pending_entry_id.is_some() {
                        return Ok(());
                    }
                    if self.recovered_side.is_some() {
                        tracing::debug!(iid = %self.iid, "BarOrderStrategy: skipping ShortEnter — recovered position still open");
                        return Ok(());
                    }
                    if self.use_bracket_orders
                        && decision.stop_loss.is_some()
                        && decision.take_profit.is_some()
                    {
                        let sl_price = price_from_f64(decision.stop_loss.unwrap(), self.price_precision)?;
                        let tp_price = price_from_f64(decision.take_profit.unwrap(), self.price_precision)?;
                        let orders = self.core.order_factory().bracket()
                            .instrument_id(self.iid)
                            .order_side(OrderSide::Sell)
                            .quantity(self.trade_size)
                            .tp_price(tp_price)
                            .sl_trigger_price(sl_price)
                            .tp_post_only(false)
                            .contingency_type(ContingencyType::Oco)
                            .call();
                        if let Some(entry) = orders.first() {
                            self.pending_entry_id = Some(entry.client_order_id());
                        }
                        self.submit_order_list(orders, None, None, None)?;
                    } else {
                        let order = self.core.order_factory().market(
                            self.iid, OrderSide::Sell, self.trade_size,
                            None, None, None, None, None, None, None,
                        );
                        self.submit_order(order, None, None, None)?;
                    }
                }
                Side::LongExitTp => {
                    let pct = decision.exit_size_pct.unwrap_or(1.0);
                    if pct < 1.0 {
                        // Partial TP leg — close `pct` of the position, keep the remainder alive.
                        self.submit_partial_close(OrderSide::Sell, PositionSide::Long, pct)?;
                    } else {
                        self.delete_persisted_state();
                        self.close_all_positions(
                            self.iid, Some(PositionSide::Long),
                            None, None, None, None, None,
                        )?;
                    }
                }
                Side::LongExitSl => {
                    self.delete_persisted_state();
                    self.close_all_positions(
                        self.iid, Some(PositionSide::Long),
                        None, None, None, None, None,
                    )?;
                }
                Side::ShortExitTp => {
                    let pct = decision.exit_size_pct.unwrap_or(1.0);
                    if pct < 1.0 {
                        self.submit_partial_close(OrderSide::Buy, PositionSide::Short, pct)?;
                    } else {
                        self.delete_persisted_state();
                        self.close_all_positions(
                            self.iid, Some(PositionSide::Short),
                            None, None, None, None, None,
                        )?;
                    }
                }
                Side::ShortExitSl => {
                    self.delete_persisted_state();
                    self.close_all_positions(
                        self.iid, Some(PositionSide::Short),
                        None, None, None, None, None,
                    )?;
                }
                Side::Exit => {
                    self.delete_persisted_state();
                    self.close_all_positions(
                        self.iid, None, None, None, None, None, None,
                    )?;
                }
                Side::Flat => {}
            }
        }
        Ok(())
    }

    /// Submit a reduce-only market order closing `pct` of the open position on
    /// `position_side`. Used for laddered TP legs so the strategy's runtime-managed
    /// SL on the remainder stays alive. Mirrors `CctrStrategy::submit_partial_close`.
    fn submit_partial_close(
        &mut self,
        side: OrderSide,
        position_side: PositionSide,
        pct: f64,
    ) -> anyhow::Result<()> {
        let strategy_id = StrategyId::from(self.strategy_id_str.as_str());
        let positions: Vec<_> = {
            let cache = self.cache();
            cache.positions_open(None, Some(&self.iid), Some(&strategy_id), None, Some(position_side))
        };
        for position in positions {
            let open_qty = f64::from(&position.quantity);
            let close_qty_i = (open_qty * pct.clamp(0.0, 1.0)).floor() as i64;
            if close_qty_i <= 0 {
                tracing::debug!(pct, open_qty, "submit_partial_close: truncated qty is 0; skipping");
                continue;
            }
            let order = self.core.order_factory().market(
                self.iid, side, Quantity::from(close_qty_i),
                None,        // time_in_force
                Some(true),  // reduce_only
                None,        // quote_quantity
                None, None, None, None,
            );
            // In hedging mode the exchange refuses a reduce-only order that doesn't name its position.
            self.submit_order(order, Some(position.id), None, None)?;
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
                        "BarOrderStrategy: canceling orphaned reduce_only orders on startup"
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
                    "BarOrderStrategy: recovered open position from cache — suppressing new entries"
                );
                self.recovered_side = Some(side);
            }
            n => {
                tracing::error!(
                    count = n,
                    iid   = %self.iid,
                    "BarOrderStrategy: multiple open positions on startup — closing all, staying Flat"
                );
                self.close_all_positions(self.iid, None, None, None, None, None, None)?;
            }
        }
        Ok(())
    }
}

impl DataActor for BarOrderStrategy {
    /// Flush the Parquet census here, NOT on Drop.
    ///
    /// `CatalogSink`'s flush-on-Drop works in the live binary but ABORTS the
    /// process in a backtest: the sink's parquet write calls `execute_async`,
    /// which needs a Tokio handle, and the strategy is dropped at teardown after
    /// the Tokio thread-local is destroyed — "thread local panicked on drop,
    /// aborting" (exit 133), losing the whole census, because a batch under the
    /// 4096 backstop never flushed during the run. `on_stop` runs while the
    /// runtime is still alive.
    fn on_stop(&mut self) -> anyhow::Result<()> {
        if self.census_sink.is_enabled() {
            match self.census_sink.flush() {
                Ok(()) => eprintln!("[census] flushed sweep census to parquet"),
                // Do not propagate: a census write failure must not fail the run,
                // but it must be LOUD — a silent empty census reads as "no sweeps".
                Err(e) => eprintln!("[census] ERROR: final flush failed, census incomplete: {e}"),
            }
        }
        Ok(())
    }

    fn on_start(&mut self) -> anyhow::Result<()> {
        self.subscribe_bars(self.bar_type, None, None);
        // TODO(NT 0.57+): register series_inds via register_indicator_for_bars(bar_type, ...)
        //   once DataActor auto-dispatches bars to registered indicators.
        self.subscribe_mark_prices(self.iid, None, None);
        if self.tick_acc.is_some() {
            self.subscribe_data(parsed_tick_data_type(), None, None);
        }
        self.subscribe_data(DataType::new("OpenInterestEvent", None, None), None, None);

        let rehydrated = self.try_restore_persisted_state()?;
        if !rehydrated {
            self.recover_state_from_cache()?;
        }

        let interval_ns = self.state_check_interval_s * 1_000_000_000;
        if let Err(e) = self.clock().set_timer_ns(
            "bar-state-check", interval_ns, None, None, None, None, None,
        ) {
            tracing::warn!(error = %e, "BarOrderStrategy: failed to register state-check timer");
        }

        if self.state_store.is_some() {
            if let Err(e) = self.clock().set_timer_ns(
                "bar-state-persist", 300_000_000_000u64, None, None, None, None, None,
            ) {
                tracing::warn!(error = %e, "BarOrderStrategy: failed to register state-persist timer");
            }
        }

        Ok(())
    }

    fn on_data(&mut self, data: &CustomData) -> anyhow::Result<()> {
        if let Some(pt) = data.data.as_any().downcast_ref::<ParsedTick>() {
            if let Some(acc) = self.tick_acc.as_mut() {
                acc.process_parsed(pt.buy_vol, pt.sell_vol, pt.delta);
            }
        } else if let Some(ev) = data.data.as_any().downcast_ref::<OpenInterestEvent>() {
            self.open_interest.update(ev);
        }
        Ok(())
    }

    fn on_bar(&mut self, bar: &Bar) -> anyhow::Result<()> {
        let mut cv = bar_to_candle_view(bar);
        cv.open_interest = self.open_interest.at(bar.ts_event.as_u64());
        if let Some(acc) = self.tick_acc.as_mut() {
            let (cum_delta, bar_delta, buy_vol, sell_vol, cum_obv) = acc.snapshot_and_reset(cv.close);
            cv.cvd         = Some(cum_delta);
            cv.delta       = Some(bar_delta);
            cv.buy_volume  = Some(buy_vol);
            cv.sell_volume = Some(sell_vol);
            cv.obv         = Some(cum_obv);
        }
        self.process_bar_cv(cv)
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
            self.pending_entry_id = None;
        }
        if self.recovered_side.is_some() {
            let still_open = {
                let cache = self.cache();
                !cache.positions_open(None, Some(&self.iid), None, None, None).is_empty()
            };
            if !still_open {
                tracing::info!(
                    iid = %self.iid,
                    "BarOrderStrategy: recovered position closed — resuming normal entry logic"
                );
                self.recovered_side = None;
            }
        }
        Ok(())
    }

    fn on_order_canceled(&mut self, event: &OrderCanceled) -> anyhow::Result<()> {
        if self.pending_entry_id == Some(event.client_order_id) {
            tracing::warn!(
                order_id = %event.client_order_id,
                "BarOrderStrategy: entry order canceled — clearing pending entry"
            );
            self.pending_entry_id = None;
        }
        Ok(())
    }
}
