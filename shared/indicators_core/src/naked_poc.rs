// shared/indicators_core/src/naked_poc.rs
//!
//! Naked POC indicator — displays Point of Controls from Market Profiles
//! that haven't been tested yet.
//!
//! ═══════════════════════════════════════════════════════════════════════
//! MULTI-TF POC SUPPORT
//!
//! Daily, weekly, and monthly POC prices are computed by
//! `convert_trades_service` and stored in `charting.market_profiles`.
//! The CCTR strategy consumes these as:
//!   - Confluence levels for entry (checked in `near_level_with_tier`)
//!   - TP snap targets
//!   - TP3 runner targets
//!
//! The strategy processor fetches POC prices from `charting.market_profiles`
//! using `fetch_multi_tf_poc_levels()` and injects them into the strategy
//! context as `PocLevel { price, timeframe }` structs.
//!
//! This module provides:
//!   - The existing naked POC pivot indicator (untouched POC detection)
//!   - Constants for multi-TF POC timeframes
//!   - SQL helper for the strategy processor to build its query
//!
//! BUG FIX (2026-04-15): Changed SQL column references from `period`/`poc`
//! to `interval_str`/`poc_price` to match the charting.market_profiles schema.
//! ═══════════════════════════════════════════════════════════════════════

use crate::candle_view::CandleView;
use crate::indicator::{PivotEmission, PivotIndicator, PivotIndicatorFactory};
use serde_json::Value;
use trading_specs::OutputSpec;

/// Emission structure for Naked POCs.
/// This matches the columns expected by the UI to draw "Segment" lines (Horizontal rays).
#[derive(Clone, Debug, serde::Serialize, schemars::JsonSchema)]
pub struct NakedPocEmission {
    pub ts_ms: i64,
    pub price: f64,
    
    /// The timeframe this POC belongs to (e.g., "1d", "1W", "1M")
    pub period: String,
    
    /// If Some(ts), the line stops at this timestamp. 
    /// If None, the line extends to the current time (Infinity).
    /// Named to match the DB column used across all level indicators.
    pub first_touch_ts: Option<i64>,
    
    pub label: String,
}

impl OutputSpec for NakedPocEmission {
    const NAME: &'static str = "naked_poc_emission";
}

pub struct NakedPoc;

impl NakedPoc {
    pub fn new(_params: &Value) -> Self {
        Self
    }
}

impl PivotIndicator for NakedPoc {
    fn name(&self) -> &'static str { "naked_poc" }
    fn warmup_bars(&self) -> usize { 0 }

    // Logic is handled by `convert_trades_service` (pre-calculation).
    // This stub exists to satisfy the trait for the Catalog and UI registry.
    fn update(&mut self, _c: &CandleView) -> Vec<PivotEmission> {
        vec![]
    }
}

// Register the indicator factory
inventory::submit! {
    PivotIndicatorFactory {
        id: "naked_poc",
        ctor: |params| Ok(Box::new(NakedPoc::new(params)))
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Multi-TF POC constants and helpers for strategy processor consumption
// ═══════════════════════════════════════════════════════════════════════

/// Timeframes for which multi-TF POC prices should be fetched
/// from `charting.market_profiles`. Used by the CCTR strategy processor.
pub const MULTI_TF_POC_TIMEFRAMES: &[&str] = &["1d", "1W", "1M"];

/// Build a SQL query to fetch the most recent POC prices for each timeframe.
/// The strategy processor calls this to populate `Context.poc_levels`.
///
/// Returns SQL that produces rows: (interval_str, poc_price)
///
/// BUG FIX (2026-04-15): Changed column references from `period`/`poc`
/// to `interval_str`/`poc_price` to match the charting.market_profiles
/// schema defined in init_tables.sql.
pub fn build_poc_query(symbol: &str, timeframes: &[&str]) -> String {
    if timeframes.is_empty() {
        return String::new();
    }
    
    let periods = timeframes
        .iter()
        .map(|tf| format!("'{}'", tf.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(", ");
    
    let sym_esc = symbol.replace('\'', "''");
    
    // FIX: Use `interval_str` (not `period`) and `poc_price` (not `poc`)
    // to match the charting.market_profiles schema in init_tables.sql.
    format!(
        "SELECT interval_str, poc_price \
         FROM ( \
             SELECT interval_str, poc_price, ROW_NUMBER() OVER (PARTITION BY interval_str ORDER BY ts DESC) AS rn \
             FROM charting.market_profiles \
             WHERE symbol = '{}' AND interval_str IN ({}) AND poc_price > 0 \
         ) sub \
         WHERE rn = 1",
        sym_esc, periods
    )
}

// ── Spec ──────────────────────────────────────────────────────────────

fn default_intervals() -> Vec<String> {
    vec!["1d".to_string()]
}

fn default_false() -> bool { false }

fn default_true() -> bool { true }

/// Level styles for the UI — the chart renderer reads these from the catalog.
static NAKED_POC_LEVEL_STYLES: &[trading_specs::LevelStyleDescriptor] = &[
    trading_specs::LevelStyleDescriptor {
        timeframe: "1d",  display: "Daily",    short_label: "D",
        color: "#00E676",  width: 1.5,  style: "solid",  default_enabled: true,
    },
    trading_specs::LevelStyleDescriptor {
        timeframe: "1W",  display: "Weekly",   short_label: "W",
        color: "#2962FF",  width: 2.0,  style: "solid",  default_enabled: false,
    },
    trading_specs::LevelStyleDescriptor {
        timeframe: "1M",  display: "Monthly",  short_label: "M",
        color: "#AA00FF",  width: 2.5,  style: "solid",  default_enabled: false,
    },
];

static NAKED_POC_LEVEL_RENDER: trading_specs::LevelRenderSpec = trading_specs::LevelRenderSpec {
    level_styles: NAKED_POC_LEVEL_STYLES,
    touched: trading_specs::TouchedStyle {
        color: "#555555",
        style: "dashed",
        width: 1.0,
    },
    // naked_poc uses the "period" column directly (values: "1d", "1W", "1M")
    timeframe_column: "period",
    timeframe_extraction: "direct",
};

trading_specs::events_indicator! {
    /// Naked POC configuration.
    /// Displays Point of Controls from Market Profiles that haven't been tested yet.
    /// Single-row architecture: touch status lives in first_touch_ts (a DB field),
    /// not in pivot_kind. The period column carries the timeframe directly.
    name = "naked_poc",
    display = "Naked POC (nPOC)",
    struct NakedPoc,
    output NakedPocEmission,
    params NakedPocParams {
        /// Explicit interval list (e.g. ["1d", "1W", "1M"]).
        #[serde(default = "default_intervals")]
        pub intervals: Vec<String>,

        /// Show daily nPOC levels (default: true).
        #[serde(default = "default_true")]
        pub show_daily: bool,

        /// Show weekly nPOC levels (default: false).
        #[serde(default = "default_false")]
        pub show_weekly: bool,

        /// Show monthly nPOC levels (default: false).
        #[serde(default = "default_false")]
        pub show_monthly: bool,

        /// If true, keep displaying the level after it has been touched (dashed).
        #[serde(default = "default_false")]
        pub show_touched: bool,
    },
    role = "overlay",
    pane = "overlay",
    is_computational = false, 
    preserve_on_wipe = true,
    fields [
        ("ts_ms", "i64"),
        ("price", "f64"),
        ("period", "string"),
        ("first_touch_ts", "i64"),
        ("label", "string")
    ],
    // Single line spec — actual per-timeframe styling comes from level_render.
    // process_level_rays uses level_render, not these line descriptors.
    lines = [
        {
            name: "levels",
            line_type: "segment", 
            line_style: "solid",
            line_width: 2.0,
            default_visible: true,
            color: "#00E676",
            pivot_kinds: ["1d", "1W", "1M"],
        },
    ],
    level_render = &NAKED_POC_LEVEL_RENDER,
}