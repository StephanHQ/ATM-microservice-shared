// shared/indicators_core/src/prev_day_levels.rs
//! Previous-period reference levels: pdHigh, pdLow, pdOpen, pdClose, pdEq.
//! Supports daily (D), weekly (W), and monthly (M) periods.
//! Select which level via `field`, which period via `period`.

use crate::candle_view::CandleView;
use crate::indicator::Indicator;
use chrono::{DateTime, Datelike, Utc};
use serde_json::Value as JsonValue;

// ── Period kind ─────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug)]
enum Period {
    Daily,
    Weekly,
    Monthly,
}

impl Period {
    fn parse(s: &str) -> Self {
        match s.to_ascii_uppercase().as_str() {
            "W" | "1W" | "WEEKLY"  => Self::Weekly,
            "M" | "1M" | "MONTHLY" => Self::Monthly,
            _ => Self::Daily,
        }
    }

    /// Return an integer that changes whenever the period rolls over.
    fn bucket_id(self, dt: DateTime<Utc>) -> i64 {
        match self {
            Self::Daily   => dt.ordinal() as i64 + dt.year() as i64 * 400,
            Self::Weekly  => dt.iso_week().week() as i64 + dt.iso_week().year() as i64 * 60,
            Self::Monthly => dt.month() as i64 + dt.year() as i64 * 13,
        }
    }
}

// ── Field selector ──────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug)]
enum Field {
    High, Low, Open, Close, Eq,
}

impl Field {
    fn parse(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "low"   | "pdlow"   => Self::Low,
            "open"  | "pdopen"  => Self::Open,
            "close" | "pdclose" => Self::Close,
            "eq"    | "pdeq" | "equilibrium" => Self::Eq,
            _ => Self::High,
        }
    }
}

// ── Indicator ───────────────────────────────────────────────────────────

pub struct PrevDayLevels {
    field: Field,
    period: Period,

    current_bucket: i64,
    today_open:  f64,
    today_high:  f64,
    today_low:   f64,
    today_close: f64,

    prev_open:  f64,
    prev_high:  f64,
    prev_low:   f64,
    prev_close: f64,

    has_prev: bool,
}

impl PrevDayLevels {
    /// Construct from raw JSON params. Factory calls this.
    pub fn from_params(params: &JsonValue) -> Self {
        let field_str  = params.get("field").and_then(|v| v.as_str()).unwrap_or("high");
        let period_str = params.get("period").and_then(|v| v.as_str()).unwrap_or("D");
        Self {
            field: Field::parse(field_str),
            period: Period::parse(period_str),
            current_bucket: -1,
            today_open: 0.0,
            today_high: f64::NEG_INFINITY,
            today_low:  f64::INFINITY,
            today_close: 0.0,
            prev_open: 0.0,
            prev_high: 0.0,
            prev_low:  0.0,
            prev_close: 0.0,
            has_prev: false,
        }
    }

    /// Backward-compatible positional constructor (daily only).
    pub fn new(field_str: &str) -> Self {
        Self::from_params(&serde_json::json!({"field": field_str}))
    }

    fn output(&self) -> f64 {
        match self.field {
            Field::High  => self.prev_high,
            Field::Low   => self.prev_low,
            Field::Open  => self.prev_open,
            Field::Close => self.prev_close,
            Field::Eq    => (self.prev_high + self.prev_low) / 2.0,
        }
    }
}

impl Indicator for PrevDayLevels {
    fn name(&self) -> &'static str { "prev_day_levels" }
    fn warmup_bars(&self) -> usize { 1 }

    fn update(&mut self, c: &CandleView) -> Option<(i64, f64)> {
        let dt = DateTime::<Utc>::from_timestamp_millis(c.ts_ms)?;
        let bucket = self.period.bucket_id(dt);

        if bucket != self.current_bucket {
            // Period rollover — promote current → previous
            if self.current_bucket >= 0 {
                self.prev_open  = self.today_open;
                self.prev_high  = self.today_high;
                self.prev_low   = self.today_low;
                self.prev_close = self.today_close;
                self.has_prev   = true;
            }

            self.current_bucket = bucket;
            self.today_open  = c.open;
            self.today_high  = c.high;
            self.today_low   = c.low;
        } else {
            self.today_high = self.today_high.max(c.high);
            self.today_low  = self.today_low.min(c.low);
        }
        self.today_close = c.close;

        if !self.has_prev {
            return None;
        }

        let v = self.output();
        if !v.is_finite() || v == 0.0 {
            return None;
        }
        Some((c.ts_ms, v))
    }
}

// ── Spec + Registry ─────────────────────────────────────────────────────

fn def_field()  -> String { "high".into() }
fn def_period() -> String { "D".into() }

crate::define_series! {
    /// Previous-period level (pdHigh / pdLow / pdOpen / pdClose / pdEq)
    name = "prev_day_levels",
    display = "Prev-Period Level",
    struct PrevDayLevels,
    params PrevDayLevelsParams {
        #[serde(default = "def_field")]
        pub field: String,
        #[serde(default = "def_period")]
        pub period: String,
        #[serde(default)]
        pub interval: Option<String>,
    },
    ctor = |p| Ok(Box::new(crate::prev_day_levels::PrevDayLevels::from_params(p))),
    role = "ma",
    pane = "overlay",
    plot = { line_width: 1.5, color: "#FF9800" }
}
