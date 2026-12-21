// shared/strategy_core/src/types.rs
//
// Core types for strategy decisions and trace logging.
// Backtester V2: Side keeps ALL original variants. Decision has NO trade_profile
// field (backtester infers from label). TraceLog has metric() and note() helpers.

use serde::{Serialize, Deserialize};
use trading_specs::OutputSpec;

// ── Typed extra payloads ──────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CctrEntryFeatures {
    pub direction:               String,
    pub label:                   String,
    pub tier:                    String,
    pub level_count:             u16,
    pub top_level_name:          String,
    pub has_sfp:                 bool,
    pub sfp_depth:               u16,
    pub div_cvd_fine:            bool,
    pub div_obv_fine:            bool,
    pub div_oi_fine:             bool,
    pub div_cvd_med:             bool,
    pub div_obv_med:             bool,
    pub div_oi_med:              bool,
    pub tent_cvd_fine:           bool,
    pub tent_obv_fine:           bool,
    pub tent_oi_fine:            bool,
    pub div_confirmed_count:     u8,
    pub div_tentative_count:     u8,
    pub absorption_ratio:        f64,
    pub trap_oi_change_pct:      f64,
    pub vol_ratio:               f64,
    pub wick_ratio:              f64,
    pub body_pct:                f64,
    pub near_prev_sl:            bool,
    pub session:                 bool,
    pub hour_utc:                u8,
    pub entry_ts_ms:             i64,
    pub retest_count:            u8,
    pub acr_5m:                  f64,
    pub acr_10m:                 f64,
    pub sl_dist_pct:             f64,
    pub sl_dist_acr:             f64,
    pub tp1_dist_acr:            f64,
    pub tp2_dist_acr:            f64,
    pub raw_tp1_dist:            f64,
    pub eff_tp1_dist:            f64,
    pub fee_gate:                bool,
    pub vwap_dist_pct:           f64,
    pub vwap_slope_5m:           f64,
    pub price_vs_vwap:           String,
    pub vwap_distance_acr:       f64,
    pub bars_since_color_change: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CctrExitFeatures {
    pub mae:               f64,
    pub mfe:               f64,
    pub mae_bars:          u16,
    pub mfe_bars:          u16,
    pub bar_count:         u16,
    #[serde(default)]
    pub triggered_by_mark: bool,
}

/// Typed side-channel payload for `Decision.extra`.
/// Uses `#[serde(untagged)]` so each variant serialises as its inner struct
/// directly (no discriminator wrapper), keeping the over-the-wire JSON format
/// identical to the previous `serde_json::json!({}).to_string()` approach.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DecisionExtra {
    CctrEntry(CctrEntryFeatures),
    CctrExit(CctrExitFeatures),
    Generic(serde_json::Value),
}

impl DecisionExtra {
    pub fn to_json_string(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    LongEnter,
    ShortEnter,
    LongExitTp,
    LongExitSl,
    ShortExitTp,
    ShortExitSl,
    Flat,
    Exit,
}

impl std::fmt::Display for Side {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Side::LongEnter   => write!(f, "long_enter"),
            Side::ShortEnter  => write!(f, "short_enter"),
            Side::LongExitTp  => write!(f, "long_exit_tp"),
            Side::LongExitSl  => write!(f, "long_exit_sl"),
            Side::ShortExitTp => write!(f, "short_exit_tp"),
            Side::ShortExitSl => write!(f, "short_exit_sl"),
            Side::Flat        => write!(f, "flat"),
            Side::Exit        => write!(f, "exit"),
        }
    }
}

/// Strategy output: entry, exit, or adjustment signal.
/// NO trade_profile field — backtester infers profile from signal_label.
#[derive(Debug, Clone)]
pub struct Decision {
    pub side: Side,
    pub entry: f64,
    pub stop_loss: Option<f64>,
    pub take_profit: Option<f64>,
    /// Fraction of position to exit (0.0 = entry, 0.5 = half close, 1.0 = full close)
    pub exit_size_pct: Option<f64>,
    /// Human-readable label explaining WHY this signal fired.
    pub label: Option<String>,
    /// Override the candle's timestamp for signal placement (e.g. place at pivot bar, not confirmation bar).
    pub ts_override: Option<i64>,
    /// Typed side-channel for strategy-specific per-trade feature data (entry or exit).
    /// Serialised to JSON only at the Redis publish boundary; None for all other strategies.
    pub extra: Option<DecisionExtra>,
}

impl OutputSpec for Decision {
    const NAME: &'static str = "decision";
}

/// Per-bar trace log for strategy debugging.
/// Each entry is a key=value pair logged to CSV.
///
/// API contract (must match strategy call sites):
///   trace.metric("key", f64_value)  — 2 args
///   trace.note("message")           — 1 arg
#[derive(Debug, Clone, Serialize)]
pub struct TraceLog {
    entries: Vec<(String, String)>,
}

impl TraceLog {
    pub fn new() -> Self {
        Self { entries: Vec::new() }
    }

    /// Log a numeric metric (key, value). Called as trace.metric("name", 42.0).
    pub fn metric(&mut self, key: &str, value: f64) {
        self.entries.push((key.to_string(), value.to_string()));
    }

    /// Log a text note. Called as trace.note("some message").
    pub fn note(&mut self, message: &str) {
        self.entries.push(("note".to_string(), message.to_string()));
    }

    /// Generic log (kept for backward compat).
    pub fn log(&mut self, key: &str, value: impl std::fmt::Display) {
        self.entries.push((key.to_string(), value.to_string()));
    }

    pub fn log_bool(&mut self, key: &str, value: bool) {
        self.entries.push((key.to_string(), if value { "1" } else { "0" }.to_string()));
    }

    pub fn entries(&self) -> &[(String, String)] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Format as CSV header row (call once at start).
    pub fn header(&self) -> String {
        self.entries.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(",")
    }

    /// Format as CSV data row.
    pub fn row(&self) -> String {
        self.entries.iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>().join(",")
    }
}

impl Default for TraceLog {
    fn default() -> Self { Self::new() }
}