// shared/strategy_core/src/strategies/rsi_reversal.rs
use crate::prelude::*;
use trading_specs::strategy;

pub struct RsiReversal {
    rsi_token: Token<f64>,
    oversold: f64,
    overbought: f64,
    position: i8,
}

strategy! {
    name = "rsi_reversal",
    display = "RSI Reversal",
    struct RsiReversal,
    output crate::types::Decision,
    params RsiReversalParams {
        /// RSI lookback period (bars).
        #[serde(default = "default_period")]
        pub period: usize,
        /// RSI level below which a long signal is generated.
        #[serde(default = "default_oversold")]
        #[schemars(schema_with = "schema_rsi_level")]
        pub oversold: f64,
        /// RSI level above which a short signal is generated.
        #[serde(default = "default_overbought")]
        #[schemars(schema_with = "schema_rsi_level")]
        pub overbought: f64,
    },
    init(|params, setup| {
        RsiReversal {
            rsi_token: setup.require_series("rsi", serde_json::json!({ "period": params.period })),
            oversold: params.oversold,
            overbought: params.overbought,
            position: 0,
        }
    }),
    warmup(|s| 100),
    update(|state, candle, ctx, trace| {
        let rsi_series = ctx.series(state.rsi_token);
        
        let r0 = rsi_series.get(0)?;
        let r1 = rsi_series.get(1)?;

        trace.metric("rsi", r0);
        trace.metric("rsi_prev", r1);
        trace.metric("oversold_level", state.oversold);
        trace.metric("overbought_level", state.overbought);

        let mut signal = None;

        if r1 <= state.oversold && r0 > state.oversold {
            if state.position <= 0 {
                trace.note("Oversold Reversal Triggered");
                signal = Some(Decision {
                    side: Side::LongEnter,
                    entry: candle.close,
                    stop_loss: Some(candle.close * 0.98),
                    take_profit: Some(candle.close * 1.04),
                    exit_size_pct: None,
                    label: None,
                    ts_override: None,
                    extra: None,
                });
                state.position = 1;
            }
        }
        else if r1 >= state.overbought && r0 < state.overbought {
            if state.position >= 0 {
                trace.note("Overbought Reversal Triggered");
                signal = Some(Decision {
                    side: Side::ShortEnter,
                    entry: candle.close,
                    stop_loss: Some(candle.close * 1.02),
                    take_profit: Some(candle.close * 0.96),
                    exit_size_pct: None,
                    label: None,
                    ts_override: None,
                    extra: None,
                });
                state.position = -1;
            }
        }

        signal
    })
}

fn default_period() -> usize { 14 }
fn default_oversold() -> f64 { 30.0 }
fn default_overbought() -> f64 { 70.0 }

fn schema_rsi_level(_: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
    schemars::schema::Schema::Object(schemars::schema::SchemaObject {
        instance_type: Some(schemars::schema::SingleOrVec::Single(Box::new(schemars::schema::InstanceType::Number))),
        number: Some(Box::new(schemars::schema::NumberValidation {
            minimum: Some(0.0),
            maximum: Some(100.0),
            ..Default::default()
        })),
        ..Default::default()
    })
}

register_strategy_factory!("rsi_reversal", RsiReversal, RsiReversalParams);