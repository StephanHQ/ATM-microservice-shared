/// Native Nautilus `Indicator` wrappers around `indicators_core` implementations.
///
/// Each wrapper delegates all computation to the existing `indicators_core` type
/// and exposes the result via a typed `value()` / `take_pivots()` method.
/// The `nautilus_indicators::indicator::Indicator` impl lets strategies register
/// them with `self.add_indicator()` so Nautilus manages lifecycle (init checks,
/// reset on strategy stop).
pub mod series;
pub mod pivot;
