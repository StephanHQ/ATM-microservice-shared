use std::fmt;
use std::num::NonZeroUsize;

use nautilus_common::actor::data_actor::{DataActor, DataActorConfig, DataActorCore};
use nautilus_common::nautilus_actor;
use nautilus_model::data::bar::{Bar, BarSpecification, BarType};
use nautilus_model::enums::{AggregationSource, BarAggregation, PriceType};
use nautilus_model::identifiers::{ActorId, InstrumentId};
use tokio::sync::mpsc::UnboundedSender;

use indicators_core::candle_view::CandleView;
use indicators_core::indicator::{Indicator, SeriesIndicatorFactory};

use crate::config::IndicatorActorConfig;
use crate::redis_publisher::RedisMsg;

pub struct IndicatorActor {
    core: DataActorCore,
    bar_type: BarType,
    indicators: Vec<(String, Box<dyn Indicator>)>,
    tx: UnboundedSender<RedisMsg>,
}

nautilus_actor!(IndicatorActor);

impl fmt::Debug for IndicatorActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "IndicatorActor({} x{})", self.bar_type, self.indicators.len())
    }
}

pub fn parse_bar_aggregation(s: &str) -> anyhow::Result<BarAggregation> {
    match s.to_uppercase().as_str() {
        "SECOND"      => Ok(BarAggregation::Second),
        "MINUTE"      => Ok(BarAggregation::Minute),
        "HOUR"        => Ok(BarAggregation::Hour),
        "DAY"         => Ok(BarAggregation::Day),
        "WEEK"        => Ok(BarAggregation::Week),
        "MONTH"       => Ok(BarAggregation::Month),
        "MILLISECOND" => Ok(BarAggregation::Millisecond),
        other         => anyhow::bail!("Unknown bar aggregation: {other}"),
    }
}

pub fn make_bar_type(
    instrument_id: &str,
    bar_step: u32,
    bar_aggregation: &str,
) -> anyhow::Result<BarType> {
    make_bar_type_src(
        instrument_id,
        bar_step,
        bar_aggregation,
        AggregationSource::External,
    )
}

/// Like [`make_bar_type`] but with an explicit aggregation source. Backtests use
/// `AggregationSource::Internal` so the engine aggregates OHLCV bars from the
/// trade-tick stream; live uses `External` (bars arrive from a separate feed).
pub fn make_bar_type_src(
    instrument_id: &str,
    bar_step: u32,
    bar_aggregation: &str,
    source: AggregationSource,
) -> anyhow::Result<BarType> {
    let iid  = InstrumentId::from(instrument_id);
    let agg  = parse_bar_aggregation(bar_aggregation)?;
    let step = NonZeroUsize::new(bar_step as usize)
        .ok_or_else(|| anyhow::anyhow!("bar_step must be > 0"))?;
    let spec = BarSpecification { step, aggregation: agg, price_type: PriceType::Last };
    Ok(BarType::new(iid, spec, source))
}

impl IndicatorActor {
    pub fn new(cfg: &IndicatorActorConfig, tx: UnboundedSender<RedisMsg>) -> anyhow::Result<Self> {
        let bar_type = make_bar_type(&cfg.instrument_id, cfg.bar_step, &cfg.bar_aggregation)?;
        let bar_key  = format!("{}-{}", cfg.bar_step, cfg.bar_aggregation.to_uppercase());
        let actor_id = format!("IndicatorActor-{}-{}", cfg.instrument_id, bar_key);

        let mut indicators: Vec<(String, Box<dyn Indicator>)> = Vec::new();
        for spec in &cfg.indicators {
            let factory = inventory::iter::<SeriesIndicatorFactory>
                .into_iter()
                .find(|f| f.id == spec.name.as_str())
                .ok_or_else(|| anyhow::anyhow!("Unknown series indicator '{}'", spec.name))?;
            let indicator = (factory.ctor)(&spec.params)?;
            let label = spec.label.as_deref().unwrap_or(spec.name.as_str());
            let stream_key = format!("indicator:{}:{}:{}", cfg.instrument_id, bar_key, label);
            indicators.push((stream_key, indicator));
        }

        Ok(Self {
            core: DataActorCore::new(DataActorConfig {
                actor_id: Some(ActorId::from(actor_id.as_str())),
                ..Default::default()
            }),
            bar_type,
            indicators,
            tx,
        })
    }
}

pub fn bar_to_candle_view(bar: &Bar) -> CandleView {
    CandleView {
        ts_ms:  bar.ts_event.as_u64() as i64 / 1_000_000,
        open:   f64::from(bar.open),
        high:   f64::from(bar.high),
        low:    f64::from(bar.low),
        close:  f64::from(bar.close),
        volume: f64::from(bar.volume),
        open_interest: None,
        cvd:        None,
        obv:        None,
        delta:      None,
        buy_volume: None,
        sell_volume: None,
    }
}

impl DataActor for IndicatorActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        self.subscribe_bars(self.bar_type, None, None);
        Ok(())
    }

    fn on_bar(&mut self, bar: &Bar) -> anyhow::Result<()> {
        let cv = bar_to_candle_view(bar);
        for (stream_key, indicator) in &mut self.indicators {
            if let Some((ts_ms, value)) = indicator.update(&cv) {
                let _ = self.tx.send(RedisMsg::Indicator {
                    stream_key: stream_key.clone(),
                    ts_ms,
                    value,
                });
            }
        }
        Ok(())
    }
}
