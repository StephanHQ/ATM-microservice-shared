// shared/indicators_core/src/untouched_open.rs
//
// "Naked Levels" indicator — single-row architecture.
//
// FIX: Now tracks the OPEN price of each period (matching the Pine Script reference).
// Previously tracked close, which caused levels to be touched almost immediately
// since the close of session N is typically very near the open of session N+1.
//
// Logic per resolution (e.g. "D", "W", "M"):
//   1. Track the higher-timeframe OPEN via bucketing (floor to interval).
//   2. When the bucket rolls (new period), create a level at the old OPEN price.
//   3. Internal memory: remove levels touched by candle range (for dedup/cleanup).
//   4. Touch persistence is handled externally by FirstTouchTracker via upsert
//      on first_touch_ts (a FIELD, not part of the primary key).
//
// pivot_kind is the bare timeframe: "D", "4h", "W", "M", "3M", "Y".
// Touch status is determined solely by first_touch_ts in the DB row.
// This means one row per level — no duplicate "untouched_D" / "touched_D" pairs.

use crate::candle_view::CandleView;
use crate::indicator::{BatchPivotIndicator, PivotEmission, PivotIndicator};
use anyhow::Result;
use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Utc};
use serde_json::Value;
use trading_specs::OutputSpec;

/// Emission struct for the catalog/UI specs (metadata).
#[derive(Clone, Debug, serde::Serialize, schemars::JsonSchema)]
pub struct UntouchedOpenEmission {
    pub ts_ms: i64,
    pub price: f64,
    pub is_high: bool,
    pub pivot_kind: String,
    pub label: String,
}

impl OutputSpec for UntouchedOpenEmission {
    const NAME: &'static str = "untouched_open_emission";
}

// ── Interval bucketing ─────────────────────────────────────────────────

#[derive(Clone, Copy, Debug)]
enum HTFInterval {
    Hours(i64),
    Daily,
    Weekly,
    Monthly,
    Quarterly,
    Yearly,
}

impl HTFInterval {
    fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "2h" | "120" => Some(Self::Hours(2)),
            "4h" | "240" => Some(Self::Hours(4)),
            "8h" | "480" => Some(Self::Hours(8)),
            "1d" | "D"   => Some(Self::Daily),
            "1W" | "W"   => Some(Self::Weekly),
            "1M" | "M"   => Some(Self::Monthly),
            "3M"         => Some(Self::Quarterly),
            "12M" | "1Y" => Some(Self::Yearly),
            _ => None,
        }
    }

    fn floor_ms(&self, ts_ms: i64) -> i64 {
        match self {
            Self::Hours(h) => {
                let secs_per_bucket = h * 3600;
                let epoch_s = ts_ms / 1000;
                ((epoch_s / secs_per_bucket) * secs_per_bucket) * 1000
            }
            Self::Daily => {
                let epoch_s = ts_ms / 1000;
                ((epoch_s / 86400) * 86400) * 1000
            }
            Self::Weekly => {
                let dt = DateTime::<Utc>::from_timestamp_millis(ts_ms).unwrap();
                let days_since_monday = dt.weekday().num_days_from_monday() as i64;
                let monday = dt.date_naive() - chrono::Duration::days(days_since_monday);
                Utc.from_utc_datetime(&monday.and_hms_opt(0, 0, 0).unwrap()).timestamp_millis()
            }
            Self::Monthly => {
                let dt = DateTime::<Utc>::from_timestamp_millis(ts_ms).unwrap();
                let first = NaiveDate::from_ymd_opt(dt.year(), dt.month(), 1).unwrap();
                Utc.from_utc_datetime(&first.and_hms_opt(0, 0, 0).unwrap()).timestamp_millis()
            }
            Self::Quarterly => {
                let dt = DateTime::<Utc>::from_timestamp_millis(ts_ms).unwrap();
                let q_month = (dt.month0() / 3) * 3 + 1;
                let first = NaiveDate::from_ymd_opt(dt.year(), q_month, 1).unwrap();
                Utc.from_utc_datetime(&first.and_hms_opt(0, 0, 0).unwrap()).timestamp_millis()
            }
            Self::Yearly => {
                let dt = DateTime::<Utc>::from_timestamp_millis(ts_ms).unwrap();
                let first = NaiveDate::from_ymd_opt(dt.year(), 1, 1).unwrap();
                Utc.from_utc_datetime(&first.and_hms_opt(0, 0, 0).unwrap()).timestamp_millis()
            }
        }
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Hours(2) => "2h",
            Self::Hours(4) => "4h",
            Self::Hours(8) => "8h",
            Self::Hours(_) => "Xh",
            Self::Daily     => "D",
            Self::Weekly    => "W",
            Self::Monthly   => "M",
            Self::Quarterly => "3M",
            Self::Yearly    => "Y",
        }
    }
}

// ── Per-resolution tracker ─────────────────────────────────────────────

const MAX_LEVELS: usize = 500;

#[derive(Clone, Debug)]
struct TrackedLevel {
    touch_ts_ms: i64,
    price: f64,
    /// When touch_on_close=true, records the ts of the first candle that
    /// touched this level within the current bucket. None = not yet touched
    /// in this bucket. Reset to None on each bucket rollover if the level
    /// survived (was not confirmed).
    pending_touch_ts: Option<i64>,
}

struct ResolutionTracker {
    interval: HTFInterval,
    current_bucket: i64,
    // FIX: Track the OPEN of the bucket (first candle's open), not the close.
    // The Pine Script reference uses: security(syminfo.tickerid, 'D', open)
    bucket_open: f64,
    levels: Vec<Option<TrackedLevel>>,
    touch_on_close: bool,
}

impl ResolutionTracker {
    fn new(interval: HTFInterval, touch_on_close: bool) -> Self {
        Self {
            interval,
            current_bucket: 0,
            bucket_open: 0.0,
            levels: Vec::with_capacity(64),
            touch_on_close,
        }
    }

    fn process(&mut self, c: &CandleView) -> Vec<PivotEmission> {
        let mut out = Vec::new();
        let bucket = self.interval.floor_ms(c.ts_ms);
        let tf = self.interval.label();

        if self.current_bucket == 0 {
            self.current_bucket = bucket;
            // FIX: Capture the open of the very first bucket
            self.bucket_open = c.open;
            return out;
        }

        if bucket != self.current_bucket {
            // ── Confirm pending touches from the completed bucket ──
            // When touch_on_close=true, levels marked as pending-touched during
            // the now-completed bucket are confirmed as touched. Remove them.
            if self.touch_on_close {
                for slot in self.levels.iter_mut() {
                    if let Some(lvl) = slot {
                        if lvl.pending_touch_ts.is_some() {
                            *slot = None;
                        }
                    }
                }
            }

            // FIX: Use the OPEN of the completed bucket, not the close.
            // This matches the Pine Script reference which draws levels at the
            // previous period's open price.
            let old_open = self.bucket_open;

            self.push_level(TrackedLevel {
                touch_ts_ms: self.current_bucket,
                price: old_open,
                pending_touch_ts: None,
            });

            // pivot_kind = bare timeframe ("D", "4h", "W", etc.)
            // Touch status is tracked externally via first_touch_ts field.
            out.push(PivotEmission {
                ts_ms: c.ts_ms,
                price: old_open,
                is_high: false,
                pivot_kind: tf.to_string(),
                cum_volume: 0.0,
                label: format!("{} {:.1}", tf, old_open),
                range_top_ts_ms: None,
                range_top_price: None,
                range_bottom_ts_ms: None,
                range_bottom_price: None,
            });

            self.current_bucket = bucket;
            // FIX: Capture the open of the NEW bucket
            self.bucket_open = c.open;
        }
        // NOTE: We do NOT update bucket_open on subsequent candles within the
        // same bucket. The open is captured once when the bucket starts.

        // ── Touch detection ──
        for slot in self.levels.iter_mut() {
            if let Some(lvl) = slot {
                if c.ts_ms > lvl.touch_ts_ms
                    && c.high >= lvl.price
                    && c.low <= lvl.price
                {
                    if self.touch_on_close {
                        // Mark as pending — don't remove yet.
                        // Only record the FIRST touch within this bucket.
                        if lvl.pending_touch_ts.is_none() {
                            lvl.pending_touch_ts = Some(c.ts_ms);
                        }
                    } else {
                        // Immediate touch — remove from memory now.
                        *slot = None;
                    }
                }
            }
        }

        out
    }

    fn push_level(&mut self, lvl: TrackedLevel) {
        for slot in self.levels.iter_mut() {
            if slot.is_none() {
                *slot = Some(lvl);
                return;
            }
        }
        if self.levels.len() >= MAX_LEVELS {
            if let Some(pos) = self.levels.iter().position(|s| s.is_some()) {
                self.levels[pos] = Some(lvl);
            }
        } else {
            self.levels.push(Some(lvl));
        }
    }
}

// ── Main indicator ─────────────────────────────────────────────────────

pub struct UntouchedOpen {
    trackers: Vec<ResolutionTracker>,
}

impl UntouchedOpen {
    pub fn new(params: &Value) -> Result<Self> {
        let intervals = Self::parse_intervals(params);
        let touch_on_close = params
            .get("touch_on_close")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let trackers = intervals
            .into_iter()
            .map(|iv| ResolutionTracker::new(iv, touch_on_close))
            .collect();
        Ok(Self { trackers })
    }

    fn parse_intervals(params: &Value) -> Vec<HTFInterval> {
        if let Some(arr) = params.get("intervals").and_then(|v| v.as_array()) {
            let parsed: Vec<HTFInterval> = arr
                .iter()
                .filter_map(|v| v.as_str().and_then(HTFInterval::parse))
                .collect();
            if !parsed.is_empty() {
                return parsed;
            }
        }

        let mut result = Vec::new();
        let check = |key: &str, default: bool| -> bool {
            params.get(key).and_then(|v| v.as_bool()).unwrap_or(default)
        };

        if check("show_2h", true)  { result.push(HTFInterval::Hours(2)); }
        if check("show_4h", true)  { result.push(HTFInterval::Hours(4)); }
        if check("show_daily", true)   { result.push(HTFInterval::Daily); }
        if check("show_weekly", true)  { result.push(HTFInterval::Weekly); }
        if check("show_monthly", true) { result.push(HTFInterval::Monthly); }
        if check("show_3m", true)  { result.push(HTFInterval::Quarterly); }
        if check("show_12m", true) { result.push(HTFInterval::Yearly); }

        if result.is_empty() {
            result.push(HTFInterval::Daily);
        }

        result
    }
}

/// Timeframe priority: higher = kept when deduplicating same-price levels.
fn tf_priority(kind: &str) -> u8 {
    match kind {
        "Y"  => 7,
        "3M" => 6,
        "M"  => 5,
        "W"  => 4,
        "D"  => 3,
        "8h" => 2,
        "4h" => 1,
        "2h" => 0,
        _    => 0,
    }
}

fn dedup_emissions(mut emissions: Vec<PivotEmission>) -> Vec<PivotEmission> {
    if emissions.len() <= 1 {
        return emissions;
    }

    // Sort by price, then prefer higher-timeframe when prices overlap
    emissions.sort_by(|a, b| {
        a.price.partial_cmp(&b.price).unwrap()
            .then_with(|| tf_priority(&b.pivot_kind).cmp(&tf_priority(&a.pivot_kind)))
    });

    let mut kept: Vec<PivotEmission> = Vec::with_capacity(emissions.len());
    for e in emissions {
        let dominated = kept.iter().any(|k| (k.price - e.price).abs() < 0.01);
        if !dominated {
            kept.push(e);
        }
    }
    kept
}

impl PivotIndicator for UntouchedOpen {
    fn name(&self) -> &'static str { "untouched_open" }
    fn warmup_bars(&self) -> usize { 1 }

    fn update(&mut self, candle: &CandleView) -> Vec<PivotEmission> {
        let mut all = Vec::new();
        for tracker in &mut self.trackers {
            all.extend(tracker.process(candle));
        }
        dedup_emissions(all)
    }
}

impl BatchPivotIndicator for UntouchedOpen {
    fn update_batch(
        &mut self,
        timestamps: &[i64],
        opens: &[f64],      // FIX: Now actually used (was prefixed with _ and ignored)
        highs: &[f64],
        lows: &[f64],
        closes: &[f64],
        _volumes: &[f64],
    ) -> Vec<PivotEmission> {
        let len = timestamps.len();
        if len == 0 { return vec![]; }

        let mut emissions = Vec::with_capacity(len / 50);

        for i in 0..len {
            let cv = CandleView {
                ts_ms: timestamps[i],
                open: opens[i],      // FIX: Was closes[i] — must use actual opens
                high: highs[i],
                low: lows[i],
                close: closes[i],
                volume: 0.0,
                open_interest: None,
                cvd: None,
                obv: None,
                delta: None,
                buy_volume: None,
                sell_volume: None,
            };

            let mut bar_emissions = Vec::new();
            for tracker in &mut self.trackers {
                bar_emissions.extend(tracker.process(&cv));
            }
            emissions.extend(dedup_emissions(bar_emissions));
        }

        emissions
    }
}

// ── Spec ───────────────────────────────────────────────────────────────

fn default_true() -> bool { true }

/// Level styles for the UI — declared here so the chart renderer reads them
/// from the catalog instead of hardcoding colors/widths/labels.
static UNTOUCHED_OPEN_LEVEL_STYLES: &[trading_specs::LevelStyleDescriptor] = &[
    trading_specs::LevelStyleDescriptor {
        timeframe: "2h",  display: "2-Hour",     short_label: "2H",
        color: "#FFD600",  width: 1.0,  style: "solid",  default_enabled: true,
    },
    trading_specs::LevelStyleDescriptor {
        timeframe: "4h",  display: "4-Hour",     short_label: "4H",
        color: "#FF9800",  width: 1.0,  style: "solid",  default_enabled: true,
    },
    trading_specs::LevelStyleDescriptor {
        timeframe: "8h",  display: "8-Hour",     short_label: "8H",
        color: "#FF7043",  width: 1.5,  style: "solid",  default_enabled: true,
    },
    trading_specs::LevelStyleDescriptor {
        timeframe: "D",   display: "Daily",      short_label: "D",
        color: "#00E676",  width: 1.5,  style: "solid",  default_enabled: true,
    },
    trading_specs::LevelStyleDescriptor {
        timeframe: "W",   display: "Weekly",     short_label: "W",
        color: "#2962FF",  width: 2.0,  style: "solid",  default_enabled: true,
    },
    trading_specs::LevelStyleDescriptor {
        timeframe: "M",   display: "Monthly",    short_label: "M",
        color: "#AA00FF",  width: 2.5,  style: "solid",  default_enabled: true,
    },
    trading_specs::LevelStyleDescriptor {
        timeframe: "3M",  display: "Quarterly",  short_label: "Q",
        color: "#FF1744",  width: 2.5,  style: "solid",  default_enabled: true,
    },
    trading_specs::LevelStyleDescriptor {
        timeframe: "Y",   display: "Yearly",     short_label: "Y",
        color: "#E91E63",  width: 3.0,  style: "solid",  default_enabled: true,
    },
];

static UNTOUCHED_OPEN_LEVEL_RENDER: trading_specs::LevelRenderSpec = trading_specs::LevelRenderSpec {
    level_styles: UNTOUCHED_OPEN_LEVEL_STYLES,
    touched: trading_specs::TouchedStyle {
        color: "#555555",
        style: "dashed",
        width: 1.0,
    },
    // pivot_kind now carries the bare timeframe directly ("D", "4h", "W")
    timeframe_column: "pivot_kind",
    timeframe_extraction: "direct",
};

trading_specs::events_indicator! {
    /// Naked Levels — multi-timeframe untouched OPEN levels.
    name = "untouched_open",
    display = "Naked Levels (Multi-TF)",
    struct UntouchedOpen,
    output UntouchedOpenEmission,
    params UntouchedOpenParams {
        #[serde(default)]
        pub intervals: Option<Vec<String>>,

        #[serde(default = "default_true")]
        pub show_2h: bool,
        #[serde(default = "default_true")]
        pub show_4h: bool,
        #[serde(default = "default_true")]
        pub show_daily: bool,
        #[serde(default = "default_true")]
        pub show_weekly: bool,
        #[serde(default = "default_true")]
        pub show_monthly: bool,
        #[serde(default = "default_true")]
        pub show_3m: bool,
        #[serde(default = "default_true")]
        pub show_12m: bool,

        /// Display touched levels as dashed gray lines (rendering-only, passed to finplot).
        #[serde(default)]
        pub show_touched: bool,

        /// Only confirm a touch when the level's timeframe bucket closes.
        #[serde(default)]
        pub touch_on_close: bool,

        #[serde(default)]
        pub interval: Option<String>,
    },
    role = "events",
    pane = "overlay",
    preserve_on_wipe = false,
    fields [
        ("ts", "i64"),
        ("price", "f64"),
        ("is_high", "bool"),
        ("pivot_kind", "string"),
        ("label", "string")
    ],
    lines = [
        {
            name: "levels",
            line_type: "segment",
            line_style: "solid",
            line_width: 2.0,
            default_visible: true,
            color: "#00E676",
            pivot_kinds: ["2h", "4h", "8h", "D", "W", "M", "3M", "Y"],
        },
    ],
    level_render = &UNTOUCHED_OPEN_LEVEL_RENDER,
}