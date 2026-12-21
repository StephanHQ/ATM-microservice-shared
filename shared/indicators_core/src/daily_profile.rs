// shared/indicators_core/src/daily_profile.rs
//!
//! Daily Volume-Profile indicator — displays the completed-day VAH / VAL / POC
//! and single-print levels (plus a context scorecard rendered by the UI) from
//! `DailyProfileEvent`s pre-computed by the historical aggregator.
//!
//! This module is display-only: the heavy lifting (volume-at-price, value area,
//! single prints, context score) is done in Rust at DAILY session close. The
//! indicator stub exists purely to register the id + the `level_render` spec so
//! finplot's `BatchedLevelRenderer` styles the VAH/VAL/POC/SP rays. The actual
//! row data is loaded by finplot from the catalog (`load_daily_profiles`).

use crate::candle_view::CandleView;
use crate::indicator::{PivotEmission, PivotIndicator, PivotIndicatorFactory};
use serde_json::Value;
use trading_specs::OutputSpec;

/// Emission structure for the daily profile levels.
/// `kind` carries the level type ("poc" | "vah" | "val" | "sp"); the UI reads
/// `level_render.timeframe_column = "kind"` to pick the per-level style.
#[derive(Clone, Debug, serde::Serialize, schemars::JsonSchema)]
pub struct DailyProfileEmission {
    pub ts_ms: i64,
    pub value: f64,
    /// Level type: "poc" | "vah" | "val" | "sp".
    pub kind: String,
    /// If Some(ts) the ray stops there; None extends to current time.
    pub first_touch_ts: Option<i64>,
    pub label: String,
}

impl OutputSpec for DailyProfileEmission {
    const NAME: &'static str = "daily_profile_emission";
}

pub struct DailyProfile;

impl DailyProfile {
    pub fn new(_params: &Value) -> Self {
        Self
    }
}

impl PivotIndicator for DailyProfile {
    fn name(&self) -> &'static str { "daily_profile" }
    fn warmup_bars(&self) -> usize { 0 }

    // Pre-computed by historical_aggregator (DailyProfileEvent). Stub satisfies
    // the trait for the catalog/UI registry.
    fn update(&mut self, _c: &CandleView) -> Vec<PivotEmission> {
        vec![]
    }
}

inventory::submit! {
    PivotIndicatorFactory {
        id: "daily_profile",
        ctor: |params| Ok(Box::new(DailyProfile::new(params)))
    }
}

fn default_true() -> bool { true }
fn default_false() -> bool { false }

// ── Spec ──────────────────────────────────────────────────────────────

/// Per-level styles for the UI — keyed by the `kind` column.
static DAILY_PROFILE_LEVEL_STYLES: &[trading_specs::LevelStyleDescriptor] = &[
    trading_specs::LevelStyleDescriptor {
        timeframe: "poc", display: "Daily POC", short_label: "POC",
        color: "#FFD93D", width: 2.0, style: "solid", default_enabled: true,
    },
    trading_specs::LevelStyleDescriptor {
        timeframe: "vah", display: "Daily VAH", short_label: "VAH",
        color: "#FF6B6B", width: 1.5, style: "dashed", default_enabled: true,
    },
    trading_specs::LevelStyleDescriptor {
        timeframe: "val", display: "Daily VAL", short_label: "VAL",
        color: "#4ECDC4", width: 1.5, style: "dashed", default_enabled: true,
    },
    trading_specs::LevelStyleDescriptor {
        timeframe: "sp", display: "Single Print", short_label: "SP",
        color: "#888888", width: 1.0, style: "dotted", default_enabled: true,
    },
];

static DAILY_PROFILE_LEVEL_RENDER: trading_specs::LevelRenderSpec = trading_specs::LevelRenderSpec {
    level_styles: DAILY_PROFILE_LEVEL_STYLES,
    touched: trading_specs::TouchedStyle {
        color: "#555555",
        style: "dashed",
        width: 1.0,
    },
    timeframe_column: "kind",
    timeframe_extraction: "direct",
};

trading_specs::events_indicator! {
    /// Daily Volume Profile — completed-day VAH/VAL/POC + single prints,
    /// pre-computed by the historical aggregator. Display-only.
    name = "daily_profile",
    display = "Daily Volume Profile",
    struct DailyProfile,
    output DailyProfileEmission,
    params DailyProfileParams {
        /// Show VAH / VAL value-area boundaries (default: true).
        #[serde(default = "default_true")]
        pub show_value_area: bool,

        /// Show single-print levels (default: true).
        #[serde(default = "default_true")]
        pub show_single_prints: bool,

        /// If true, keep displaying a level after it has been touched (dashed).
        #[serde(default = "default_false")]
        pub show_touched: bool,
    },
    role = "overlay",
    pane = "overlay",
    is_computational = false,
    preserve_on_wipe = true,
    fields [
        ("ts_ms", "i64"),
        ("value", "f64"),
        ("kind", "string"),
        ("first_touch_ts", "i64"),
        ("label", "string")
    ],
    lines = [
        {
            name: "levels",
            line_type: "segment",
            line_style: "solid",
            line_width: 1.5,
            default_visible: true,
            color: "#FFD93D",
            pivot_kinds: ["poc", "vah", "val", "sp"],
        },
    ],
    level_render = &DAILY_PROFILE_LEVEL_RENDER,
}
