use std::fmt;

use nautilus_common::actor::data_actor::{DataActor, DataActorConfig, DataActorCore};
use nautilus_common::nautilus_actor;
use nautilus_model::data::CustomData;
use nautilus_model::identifiers::{ActorId, InstrumentId};
use tokio::sync::mpsc::UnboundedSender;

use indicators_core::candle_view::CandleView;
use indicators_core::indicator::{Indicator, PivotIndicator, PivotIndicatorFactory, SeriesIndicatorFactory};
use indicators_core::prelude::PivotEmission;

use strategy_core::context::Context;
use strategy_core::runtime::{DynStrategy, Requirement, ReqKind, StrategyFactory, StrategyInitContext};
use strategy_core::types::{TraceLog, DecisionExtra};

use crate::actors::fsm::trend_reversal::{TrendReversalBar, TrendReversalFsm};
use crate::actors::tick_fanout::{ParsedTick, parsed_tick_data_type};
use crate::config::TrStrategyActorConfig;
use crate::redis_publisher::RedisMsg;

pub struct TrStrategyActor {
    core: DataActorCore,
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
    stream_key:      String,
    tx:              UnboundedSender<RedisMsg>,
}

nautilus_actor!(TrStrategyActor);

impl fmt::Debug for TrStrategyActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TrStrategyActor({})", self.stream_key)
    }
}

fn tr_bar_to_candle_view(bar: &TrendReversalBar) -> CandleView {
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
        open_interest: None,
    }
}

impl TrStrategyActor {
    #[deprecated(
        since = "0.3.0",
        note = "Use [[strategies.cctr_tr]] with `submit_orders = false` instead. \
                TrStrategyActor will be removed once production config is migrated."
    )]
    pub fn new(
        cfg: &TrStrategyActorConfig,
        tx:  UnboundedSender<RedisMsg>,
    ) -> anyhow::Result<Self> {
        let label = cfg.label.as_deref().unwrap_or(cfg.strategy_id.as_str());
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
                            Err(e)   => anyhow::bail!("TrStrategy '{}' series req '{}': {}", cfg.strategy_id, req.id, e),
                        },
                        None => anyhow::bail!("TrStrategy '{}': unknown series indicator '{}'", cfg.strategy_id, req.id),
                    }
                }
                ReqKind::Pivots => {
                    match inventory::iter::<PivotIndicatorFactory>
                        .into_iter()
                        .find(|f| f.id == req.id.as_str())
                    {
                        Some(f) => match (f.ctor)(&req.params) {
                            Ok(ind)  => pivot_inds[i] = Some(ind),
                            Err(e)   => anyhow::bail!("TrStrategy '{}' pivot req '{}': {}", cfg.strategy_id, req.id, e),
                        },
                        None => anyhow::bail!("TrStrategy '{}': unknown pivot indicator '{}'", cfg.strategy_id, req.id),
                    }
                }
            }
        }

        let series_history = vec![Vec::with_capacity(buffer_capacity); req_count];
        let candle_history = Vec::with_capacity(buffer_capacity);
        let pivots_buffer  = vec![Vec::new(); req_count];

        let stream_key = format!("signal:{}:{}:{}", cfg.instrument_id, tr_label, label);
        let actor_id   = format!("TrStrategyActor-{}-{}-{}", cfg.instrument_id, tr_label, label);

        Ok(Self {
            core: DataActorCore::new(DataActorConfig {
                actor_id: Some(ActorId::from(actor_id.as_str())),
                ..Default::default()
            }),
            iid: InstrumentId::from(cfg.instrument_id.as_str()),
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
            stream_key,
            tx,
        })
    }

    fn process_bar(&mut self, bar: TrendReversalBar) -> anyhow::Result<()> {
        let cv = tr_bar_to_candle_view(&bar);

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

        let ctx = Context::new(
            &self.series_history,
            &self.candle_history,
            current_idx,
            &self.pivots_buffer,
            &[],
        );

        let mut trace = TraceLog::new();
        if let Some(decision) = self.strategy.update(&cv, &ctx, &mut trace) {
            let ts_ms = decision.ts_override.unwrap_or(cv.ts_ms);
            let _ = self.tx.send(RedisMsg::Signal {
                stream_key:    self.stream_key.clone(),
                ts_ms,
                side:          decision.side.to_string(),
                entry:         decision.entry,
                stop_loss:     decision.stop_loss.unwrap_or(0.0),
                take_profit:   decision.take_profit.unwrap_or(0.0),
                exit_size_pct: decision.exit_size_pct.unwrap_or(0.0),
                label:         decision.label.unwrap_or_default(),
                extra:         decision.extra.map(|e| e.to_json_string()).unwrap_or_default(),
            });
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
}

impl DataActor for TrStrategyActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        self.subscribe_data(parsed_tick_data_type(), None, None);
        Ok(())
    }

    fn on_data(&mut self, data: &CustomData) -> anyhow::Result<()> {
        let pt = match data.data.as_any().downcast_ref::<ParsedTick>() {
            Some(pt) => pt,
            None => return Ok(()),
        };
        let ts_ns = pt.ts_event.as_u64() as i64;
        let side  = match pt.side {
            nautilus_model::enums::AggressorSide::Buyer  => "B",
            nautilus_model::enums::AggressorSide::Seller => "S",
            _                                             => "N",
        };

        if self.fsm.is_none() {
            self.fsm = Some(TrendReversalFsm::new(self.tick_trend, self.tick_reversal, pt.price, ts_ns, 1.0));
            return Ok(());
        }

        for bar in self.fsm.as_mut().unwrap().process_tick(ts_ns, pt.price, pt.size, side) {
            self.process_bar(bar)?;
        }

        Ok(())
    }
}
