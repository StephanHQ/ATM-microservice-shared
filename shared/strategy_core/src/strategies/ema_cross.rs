// shared/strategy_core/src/strategies/ema_cross.rs
use crate::prelude::*;
use trading_specs::strategy;

pub struct EmaCross {
    fast_token: Token<f64>,
    slow_token: Token<f64>,
    position: i8, // -1 short, 0 flat, 1 long
}

strategy! {
    name = "ema_cross",
    display = "EMA Crossover",
    struct EmaCross,
    output crate::types::Decision,
    params EmaCrossParams {
        /// Fast EMA period (bars). Must be less than slow_period.
        #[serde(default = "default_fast_period")]
        pub fast_period: usize,
        /// Slow EMA period (bars). Must be greater than fast_period.
        #[serde(default = "default_slow_period")]
        pub slow_period: usize,
    },
    init(|params, setup| {
        EmaCross {
            fast_token: setup.require_series("ema", serde_json::json!({ "period": params.fast_period })),
            slow_token: setup.require_series("ema", serde_json::json!({ "period": params.slow_period })),
            position: 0,
        }
    }),
    warmup(|s| 100),
    update(|state, candle, ctx, trace| {
        let fast_series = ctx.series(state.fast_token);
        let slow_series = ctx.series(state.slow_token);

        let f0 = fast_series.get(0)?;
        let s0 = slow_series.get(0)?;
        let f1 = fast_series.get(1)?;
        let s1 = slow_series.get(1)?;

        trace.metric("fast", f0);
        trace.metric("slow", s0);
        trace.metric("fast_prev", f1);
        trace.metric("slow_prev", s1);
        trace.metric("position", state.position as f64);

        let mut signal = None;

        if f1 <= s1 && f0 > s0 {
            if state.position <= 0 {
                trace.note("Bullish Cross: Fast crossed above Slow");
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
        else if f1 >= s1 && f0 < s0 {
            if state.position >= 0 {
                trace.note("Bearish Cross: Fast crossed below Slow");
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

fn default_fast_period() -> usize { 12 }
fn default_slow_period() -> usize { 26 }

register_strategy_factory!("ema_cross", EmaCross, EmaCrossParams);