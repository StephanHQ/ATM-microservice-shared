// shared/strategy_core/src/strategies/hour_flip.rs
use crate::prelude::*;
use chrono::{TimeZone, Timelike, Utc};

register_strategy_factory!("hour_flip", HourFlip, HourFlipParams);

pub struct HourFlip {
    last_hour_utc: Option<i32>,
    next_long: bool,
}

trading_specs::strategy! {
    /// Hour Flip — on each UTC hour change, alternate long/short
    name = "hour_flip",
    display = "Hour Flip",
    struct HourFlip,
    output Decision,
    params HourFlipParams { },
    init(|_p| HourFlip { last_hour_utc: None, next_long: true }),
    warmup(|_s| 1),
    update(|s, c, _ctx, _trace| {
        let dt = Utc.timestamp_millis_opt(c.ts_ms).single()?;
        let hour = dt.hour() as i32;

        let changed = match s.last_hour_utc {
            None => { s.last_hour_utc = Some(hour); false }
            Some(h) if h != hour => { s.last_hour_utc = Some(hour); true }
            _ => false,
        };
        if !changed { return None; }

        let side = if s.next_long { Side::LongEnter } else { Side::ShortEnter };
        s.next_long = !s.next_long;

        Some(Decision {
            side,
            entry: c.close,
            take_profit: None,
            stop_loss: None,
            exit_size_pct: None,
            label: None,
            ts_override: None,
            extra: None,
        })
    }),
    role = "strategy",
    pane = "overlay"
}