use std::fmt;

use nautilus_common::actor::data_actor::{DataActor, DataActorConfig, DataActorCore};
use nautilus_common::nautilus_actor;
use nautilus_model::data::bar::{Bar, BarType};
use nautilus_model::identifiers::ActorId;
use tokio::sync::mpsc::UnboundedSender;

use indicators_core::candle_view::CandleView;
use indicators_core::indicator::{Indicator, SeriesIndicatorFactory, PivotIndicator, PivotIndicatorFactory};
use indicators_core::prelude::PivotEmission;

use strategy_core::context::Context;
use strategy_core::runtime::{DynStrategy, Requirement, ReqKind, StrategyFactory, StrategyInitContext};
use strategy_core::types::{TraceLog, DecisionExtra};

use crate::actors::indicator::{bar_to_candle_view, make_bar_type};
use crate::config::StrategyActorConfig;
use crate::redis_publisher::RedisMsg;

pub struct StrategyActor {
    core: DataActorCore,
    bar_type: BarType,
    strategy: Box<dyn DynStrategy>,
    requirements: Vec<Requirement>,
    series_inds: Vec<Option<Box<dyn Indicator>>>,
    pivot_inds: Vec<Option<Box<dyn PivotIndicator>>>,
    candle_history: Vec<CandleView>,
    series_history: Vec<Vec<f64>>,
    pivots_buffer: Vec<Vec<PivotEmission>>,
    buffer_capacity: usize,
    stream_key: String,
    tx: UnboundedSender<RedisMsg>,
}

nautilus_actor!(StrategyActor);

impl fmt::Debug for StrategyActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "StrategyActor({})", self.stream_key)
    }
}

fn format_timeframe(step: u32, aggregation: &str) -> String {
    let suffix = match aggregation.to_uppercase().as_str() {
        "SECOND"      => "s",
        "MINUTE"      => "m",
        "HOUR"        => "h",
        "DAY"         => "d",
        "WEEK"        => "w",
        "MONTH"       => "mo",
        "MILLISECOND" => "ms",
        _             => "?",
    };
    format!("{}{}", step, suffix)
}

impl StrategyActor {
    #[deprecated(
        since = "0.3.0",
        note = "Use [[actors.bar_strategy]] with `submit_orders = false` instead. \
                StrategyActor will be removed once production config is migrated."
    )]
    pub fn new(cfg: &StrategyActorConfig, tx: UnboundedSender<RedisMsg>) -> anyhow::Result<Self> {
        let bar_type = make_bar_type(&cfg.instrument_id, cfg.bar_step, &cfg.bar_aggregation)?;
        let bar_key  = format!("{}-{}", cfg.bar_step, cfg.bar_aggregation.to_uppercase());
        let label    = cfg.label.as_deref().unwrap_or(cfg.strategy_id.as_str());

        let init_ctx = StrategyInitContext {
            source:    "ohlcv".to_string(),
            timeframe: format_timeframe(cfg.bar_step, &cfg.bar_aggregation),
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
                            Err(e)   => anyhow::bail!("Strategy '{}' series req '{}': {}", cfg.strategy_id, req.id, e),
                        },
                        None => anyhow::bail!("Strategy '{}': unknown series indicator '{}'", cfg.strategy_id, req.id),
                    }
                }
                ReqKind::Pivots => {
                    match inventory::iter::<PivotIndicatorFactory>
                        .into_iter()
                        .find(|f| f.id == req.id.as_str())
                    {
                        Some(f) => match (f.ctor)(&req.params) {
                            Ok(ind)  => pivot_inds[i] = Some(ind),
                            Err(e)   => anyhow::bail!("Strategy '{}' pivot req '{}': {}", cfg.strategy_id, req.id, e),
                        },
                        None => anyhow::bail!("Strategy '{}': unknown pivot indicator '{}'", cfg.strategy_id, req.id),
                    }
                }
            }
        }

        let series_history  = vec![Vec::with_capacity(buffer_capacity); req_count];
        let candle_history  = Vec::with_capacity(buffer_capacity);
        let pivots_buffer   = vec![Vec::new(); req_count];

        let stream_key  = format!("signal:{}:{}:{}", cfg.instrument_id, bar_key, label);
        let actor_id    = format!("StrategyActor-{}-{}-{}", cfg.instrument_id, bar_key, label);

        Ok(Self {
            core: DataActorCore::new(DataActorConfig {
                actor_id: Some(ActorId::from(actor_id.as_str())),
                ..Default::default()
            }),
            bar_type,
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
}

impl DataActor for StrategyActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        self.subscribe_bars(self.bar_type, None, None);
        Ok(())
    }

    fn on_bar(&mut self, bar: &Bar) -> anyhow::Result<()> {
        let cv = bar_to_candle_view(bar);

        // Update all series indicators and collect results.
        for (i, ind_opt) in self.series_inds.iter_mut().enumerate() {
            let val = ind_opt.as_mut()
                .and_then(|ind| ind.update(&cv))
                .map(|(_, v)| v)
                .unwrap_or(f64::NAN);
            self.series_history[i].push(val);
        }

        // Update all pivot indicators and set pivots_buffer for this bar.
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
                stream_key:   self.stream_key.clone(),
                ts_ms,
                side:         decision.side.to_string(),
                entry:        decision.entry,
                stop_loss:    decision.stop_loss.unwrap_or(0.0),
                take_profit:  decision.take_profit.unwrap_or(0.0),
                exit_size_pct: decision.exit_size_pct.unwrap_or(0.0),
                label:        decision.label.unwrap_or_default(),
                extra:        decision.extra.map(|e| e.to_json_string()).unwrap_or_default(),
            });
        }

        // Prune history to bound memory once well above warmup.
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
