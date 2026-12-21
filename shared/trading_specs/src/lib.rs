//! trading_specs — traits, descriptors, and helper macros for indicators & strategies.

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use schemars::{schema::RootSchema, JsonSchema};

mod macros;

/// Marker/placeholder output for series-valued indicators (one value per bar).
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct SeriesPoint {
    pub ts_ms: i64,
    pub value: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct OutputField {
    pub name: &'static str,
    pub typ: &'static str,
}

fn default_true() -> bool { true }

// ═══════════════════════════════════════════════════════════════════════════
// Level Rendering — shared style descriptors for horizontal-ray indicators
// (untouched_open, naked_poc, and any future level-type indicators)
// ═══════════════════════════════════════════════════════════════════════════

/// Describes how a "level" (horizontal ray) should be rendered for one timeframe.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct LevelStyleDescriptor {
    /// Timeframe key this style applies to (e.g. "2h", "4h", "D", "1d", "1W")
    pub timeframe: &'static str,
    /// Human-readable display name (e.g. "Daily", "Weekly")
    pub display: &'static str,
    /// Short label shown at the right end of each ray (e.g. "D", "W", "M")
    pub short_label: &'static str,
    /// Hex color for untouched levels (e.g. "#00E676")
    pub color: &'static str,
    /// Line width in pixels
    pub width: f64,
    /// Line style: "solid", "dashed", "dotted"
    pub style: &'static str,
    /// Whether this timeframe is enabled by default
    pub default_enabled: bool,
}

/// Color/style used for levels that have been touched (applies to all timeframes).
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct TouchedStyle {
    pub color: &'static str,
    pub style: &'static str,
    pub width: f64,
}

/// Complete level rendering specification for an indicator.
/// Attached to `OutputDescriptor` so the UI can read it generically
/// without hardcoding per-indicator rendering logic.
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct LevelRenderSpec {
    /// Per-timeframe styles for untouched levels.
    pub level_styles: &'static [LevelStyleDescriptor],
    /// How touched levels look (overrides the per-TF color/style).
    pub touched: TouchedStyle,
    /// Which DataFrame column holds the timeframe/period identifier.
    ///   - untouched_open: "pivot_kind" (values like "untouched_D", "touched_4h")
    ///   - naked_poc: "period" (values like "1d", "1W", "1M")
    pub timeframe_column: &'static str,
    /// How to extract the timeframe from the column value.
    ///   - "prefix_strip": strip "untouched_"/"touched_" prefix from pivot_kind
    ///   - "direct": use the column value as-is (e.g. period="1d")
    pub timeframe_extraction: &'static str,
}

// ═══════════════════════════════════════════════════════════════════════════
// Line Descriptors (existing)
// ═══════════════════════════════════════════════════════════════════════════

/// Describes how a line/series should be rendered in the UI
#[derive(Clone, Debug, Serialize, JsonSchema)]
pub struct LineDescriptor {
    pub name: &'static str,
    pub line_type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_style: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_mode: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_width: Option<f64>,
    #[serde(default = "default_true")]
    pub default_visible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pivot_kinds: Option<&'static [&'static str]>,
}

impl LineDescriptor {
    pub const fn default_series_line(name: &'static str) -> Self {
        Self {
            name,
            line_type: "line",
            line_style: Some("solid"),
            step_mode: None,
            line_width: Some(2.0),
            default_visible: true,
            color: None,
            pivot_kinds: None,
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Output Descriptor
// ═══════════════════════════════════════════════════════════════════════════

#[derive(Clone, Debug, Serialize)]
pub struct OutputDescriptor {
    pub kind: &'static str,
    pub series_role: &'static str,
    pub preferred_pane: &'static str,
    pub domain_min: Option<f64>,
    pub domain_max: Option<f64>,
    pub fields: &'static [OutputField],
    #[serde(default = "default_true")]
    pub is_computational: bool,
    pub lines: &'static [LineDescriptor],
    #[serde(default)]
    pub preserve_on_wipe: bool,
    /// Optional level rendering spec for horizontal-ray indicators.
    /// When present, the UI uses this to render levels generically.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level_render: Option<&'static LevelRenderSpec>,
}

pub trait OutputSpec {
    const NAME: &'static str;
}
impl OutputSpec for SeriesPoint {
    const NAME: &'static str = "series_point";
}

pub trait IndicatorSpec: 'static + Send + Sync {
    type Params: 'static + Send + Sync;
    type Output: 'static + OutputSpec + Send + Sync;
    const ID: &'static str;
}

/// Marker trait for strategy descriptor generation.
pub trait StrategySpec: 'static + Send + Sync {
    type Params: 'static + Send + Sync + Clone + for<'de> Deserialize<'de> + JsonSchema;
    type Output: 'static + OutputSpec + Send + Sync;
    const ID: &'static str;
}

pub trait IndicatorUi {
    fn display_name() -> &'static str;
    fn output_descriptor() -> OutputDescriptor;
}

pub trait StrategyUi {
    fn display_name() -> &'static str;
    fn output_descriptor() -> OutputDescriptor;
}

pub trait ParamsUi {
    fn schema_json() -> JsonValue;
}
impl<T> ParamsUi for T
where
    T: JsonSchema,
{
    fn schema_json() -> JsonValue {
        let root: RootSchema = schemars::schema_for!(T);
        serde_json::to_value(root).unwrap_or_else(|_| JsonValue::Null)
    }
}

pub struct Registry(pub fn() -> IndicatorDescriptor);
pub struct StrategyRegistry(pub fn() -> StrategyDescriptor);

#[derive(Clone, Debug, Serialize)]
pub struct IndicatorDescriptor {
    pub id: &'static str,
    pub display_name: &'static str,
    pub params_schema: JsonValue,
    pub output: OutputDescriptor,
}

#[derive(Clone, Debug, Serialize)]
pub struct StrategyDescriptor {
    pub id: &'static str,
    pub display_name: &'static str,
    pub params_schema: JsonValue,
    pub output: OutputDescriptor,
}

pub fn make_indicator_descriptor<T>() -> IndicatorDescriptor
where
    T: IndicatorSpec + IndicatorUi,
    T::Params: ParamsUi,
    T::Output: OutputSpec,
{
    IndicatorDescriptor {
        id: T::ID,
        display_name: T::display_name(),
        params_schema: <T::Params as ParamsUi>::schema_json(),
        output: T::output_descriptor(),
    }
}

pub fn make_strategy_descriptor<T>() -> StrategyDescriptor
where
    T: StrategySpec + StrategyUi,
    T::Params: ParamsUi,
    T::Output: OutputSpec,
{
    StrategyDescriptor {
        id: T::ID,
        display_name: T::display_name(),
        params_schema: <T::Params as ParamsUi>::schema_json(),
        output: T::output_descriptor(),
    }
}

inventory::collect!(Registry);
inventory::collect!(StrategyRegistry);

pub fn descriptors() -> Vec<IndicatorDescriptor> {
    inventory::iter::<Registry>
        .into_iter()
        .map(|e| (e.0)())
        .collect()
}

pub fn strategy_descriptors() -> Vec<StrategyDescriptor> {
    inventory::iter::<StrategyRegistry>
        .into_iter()
        .map(|e| (e.0)())
        .collect()
}

/// Return the list of indicator IDs whose data must survive a wipe_on_start.
pub fn preserved_indicator_ids() -> Vec<&'static str> {
    inventory::iter::<Registry>
        .into_iter()
        .map(|e| (e.0)())
        .filter(|d| d.output.preserve_on_wipe)
        .map(|d| d.id)
        .collect()
}