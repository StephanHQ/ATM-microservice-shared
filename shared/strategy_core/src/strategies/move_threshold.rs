// shared/strategy_core/src/strategies/move_threshold.rs
use crate::prelude::*;
use trading_specs::strategy;

pub struct PivotBreakout {
    lookback: usize,
    position: i8,
}

strategy! {
    name = "pivot_breakout",
    display = "Pivot Breakout",
    struct PivotBreakout,
    output crate::types::Decision,
    params PivotBreakoutParams {
        /// Number of bars to look back when identifying high/low pivots.
        #[serde(default = "default_lookback")]
        pub lookback: usize,
    },
    init(|params, _setup| {
        PivotBreakout {
            lookback: params.lookback,
            position: 0,
        }
    }),
    warmup(|s| s.lookback + 1),
    update(|state, candle, ctx, trace| {
        let mut highest_high = f64::NEG_INFINITY;
        let mut lowest_low = f64::INFINITY;
        
        for i in 1..=state.lookback {
            if let Some(past) = ctx.candles().get(i) {
                if past.high > highest_high { highest_high = past.high; }
                if past.low < lowest_low { lowest_low = past.low; }
            } else {
                return None;
            }
        }

        trace.metric("channel_high", highest_high);
        trace.metric("channel_low", lowest_low);

        let mut signal = None;
        
        if candle.close > highest_high {
            if state.position <= 0 {
                trace.note("Breakout High");
                signal = Some(Decision {
                    side: Side::LongEnter,
                    entry: candle.close,
                    stop_loss: Some(lowest_low),
                    take_profit: Some(candle.close + (highest_high - lowest_low) * 2.0),
                    exit_size_pct: None,
                    label: None,
                    ts_override: None,
                    extra: None,
                });
                state.position = 1;
            }
        }
        else if candle.close < lowest_low {
            if state.position >= 0 {
                trace.note("Breakdown Low");
                signal = Some(Decision {
                    side: Side::ShortEnter,
                    entry: candle.close,
                    stop_loss: Some(highest_high),
                    take_profit: Some(candle.close - (highest_high - lowest_low) * 2.0),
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

fn default_lookback() -> usize { 10 }

register_strategy_factory!("pivot_breakout", PivotBreakout, PivotBreakoutParams);