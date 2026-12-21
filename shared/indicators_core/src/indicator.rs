// shared/indicators_core/src/indicator.rs
use crate::candle_view::CandleView;
use serde_json::Value as JsonValue;

/// Series-style indicator (one numeric value per finished bar).
/// Must be Send to support async runtimes (tokio).
pub trait Indicator: Send {
    fn name(&self) -> &'static str;
    fn warmup_bars(&self) -> usize;
    fn update(&mut self, c: &CandleView) -> Option<(i64, f64)>;
}

/// Event-style indicator (emits only on discrete events), e.g., ZigZag pivots.
pub trait EventIndicator<E> {
    fn name(&self) -> &'static str;
    fn warmup_bars(&self) -> usize { 0 }
    fn update(&mut self, c: &CandleView) -> Option<E>;
}

/// Common pivot emission that maps to PivotRow
#[derive(Clone, Debug)]
pub struct PivotEmission {
    pub ts_ms: i64,
    pub price: f64,
    pub is_high: bool,
    pub pivot_kind: String,
    pub cum_volume: f64,
    pub label: String,
    pub range_top_ts_ms: Option<i64>,
    pub range_top_price: Option<f64>,
    pub range_bottom_ts_ms: Option<i64>,
    pub range_bottom_price: Option<f64>,
}

/// Trait for indicators that emit pivot events (zigzag, zigzag_range, etc.)
pub trait PivotIndicator: Send {
    fn name(&self) -> &'static str;
    fn warmup_bars(&self) -> usize { 0 }
    fn update(&mut self, c: &CandleView) -> Vec<PivotEmission>;
}

/// Optional: vectorized processing for pivot indicators.
pub trait BatchPivotIndicator: PivotIndicator {
    fn update_batch(
        &mut self,
        timestamps: &[i64],
        opens: &[f64],
        highs: &[f64],
        lows: &[f64],
        closes: &[f64],
        volumes: &[f64],
    ) -> Vec<PivotEmission>;

    /// Enable/disable backfill mode. When true, transient tentative pivot
    /// emissions are suppressed to reduce allocations during historical backfill.
    /// Default: no-op. Override in indicators that support this optimization.
    fn set_backfill_mode(&mut self, _on: bool) {}
}

// ═══════════════════════════════════════════════════════════════════════
// Factory registries — collected via inventory.
// Each indicator file registers itself. The analytics factory just
// iterates the registry. No central match statement needed.
// ═══════════════════════════════════════════════════════════════════════

/// Factory for series indicators (collected via inventory).
/// Each indicator source file does `inventory::submit! { SeriesIndicatorFactory { ... } }`.
pub struct SeriesIndicatorFactory {
    pub id: &'static str,
    pub ctor: fn(&JsonValue) -> anyhow::Result<Box<dyn Indicator>>,
}

inventory::collect!(SeriesIndicatorFactory);

/// Factory for pivot indicators (collected via inventory).
pub struct PivotIndicatorFactory {
    pub id: &'static str,
    pub ctor: fn(&JsonValue) -> anyhow::Result<Box<dyn PivotIndicator>>,
}

inventory::collect!(PivotIndicatorFactory);