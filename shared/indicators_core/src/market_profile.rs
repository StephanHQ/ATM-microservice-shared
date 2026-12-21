// shared/indicators_core/src/market_profile.rs
use crate::candle_view::CandleView;
use crate::indicator::{PivotEmission, PivotIndicator};
use trading_specs::OutputSpec;

/// Emission structure for a full Market Profile.
/// This maps to a row in `charting.market_profiles` plus arrays.
#[derive(Clone, Debug, serde::Serialize, schemars::JsonSchema)]
pub struct MarketProfileEmission {
    /// Start time of the profile bucket
    pub ts_ms: i64,
    /// Period/Interval label (e.g., "1d", "4h")
    pub period: String,
    
    // --- Key Levels ---
    pub poc: f64,
    pub vah: f64,
    pub val: f64,
    pub eq: f64, // Equilibrium (midpoint of VA)
    
    // --- Status ---
    /// If the POC was touched in a future session, this holds the timestamp.
    /// Used to color code "Naked" vs "Touched" profiles.
    pub poc_touched_ts_ms: Option<i64>,

    // --- Profile Data (Histograms) ---
    /// JSON array of price levels (sorted)
    pub prices: serde_json::Value,
    /// JSON array of volumes corresponding to `prices`
    pub vols: serde_json::Value,
    
    pub label: String,
}

impl OutputSpec for MarketProfileEmission {
    const NAME: &'static str = "market_profile_emission";
}

pub struct MarketProfile;

impl MarketProfile {
    pub fn new() -> Self { Self }
}

impl PivotIndicator for MarketProfile {
    fn name(&self) -> &'static str { "market_profile" }
    fn warmup_bars(&self) -> usize { 0 }
    
    // Runtime calculation is handled by `convert_trades_service`.
    // This stub exists to satisfy the trait for the Catalog.
    fn update(&mut self, _c: &CandleView) -> Vec<PivotEmission> {
        vec![]
    }
}

// Register the indicator factory
inventory::submit! {
    crate::indicator::PivotIndicatorFactory {
        id: "market_profile",
        ctor: |_| Ok(Box::new(MarketProfile::new()))
    }
}

trading_specs::events_indicator! {
    /// Market Profile configuration
    name = "market_profile",
    display = "Market Profile",
    struct MarketProfile,
    output MarketProfileEmission,
    params MarketProfileParams {
        /// Interval to fetch (e.g., "1d", "4h"). 
        #[serde(default)]
        pub interval: Option<String>,
        
        /// Filter profile type? (e.g. "total", "up", "down"). Default "total".
        #[serde(default)]
        pub kind: Option<String>,
    },
    role = "overlay",
    pane = "overlay",
    fields [
        ("ts_ms", "i64"),
        ("period", "string"),
        ("poc", "f64"),
        ("vah", "f64"),
        ("val", "f64"),
        ("eq", "f64"),
        ("poc_touched_ts_ms", "i64"),
        ("prices", "json"),
        ("vols", "json"),
        ("label", "string")
    ],
    // Corrected Order: default_visible MUST come before color
    lines = [
        {
            name: "poc",
            line_type: "segment",
            line_style: "solid",
            line_width: 2.0,
            default_visible: true,
            color: "#FF00FF", 
        },
        {
            name: "vah",
            line_type: "step",
            line_style: "dashed",
            line_width: 1.0,
            default_visible: false,
            color: "#00FF00",
        },
        {
            name: "val",
            line_type: "step",
            line_style: "dashed",
            line_width: 1.0,
            default_visible: false,
            color: "#00FF00",
        }
    ]
}