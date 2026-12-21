// shared/indicators_core/src/mod.rs
//! indicators_core – pure indicator math shared across services.

pub mod candle_view;
pub mod trade_view;
pub mod indicator;
pub mod key_format;

// Auto-discovered indicators (generated at build time).
#[cfg(not(rust_analyzer))]
include!(concat!(env!("OUT_DIR"), "/generated_indicators.rs"));

#[cfg(rust_analyzer)]
mod __generated_indicators_placeholder {}

/// Unified macro: catalog + UI + runtime factory in one declaration.
/// Inside this crate: `crate::define_series! { ... }`
/// From external crates: `crate::define_series! { ... }`
#[macro_export]
macro_rules! define_series {
    (
        $(#[$about:meta])*
        name = $id:literal,
        display = $display:literal,
        struct $Ty:ident,
        params $Params:ident { $($params:tt)* },
        ctor = $ctor:expr,
        $($rest:tt)*
    ) => {
        // 1. Catalog + UI + params struct (delegate to trading_specs)
        trading_specs::series_indicator! {
            $(#[$about])*
            name = $id,
            display = $display,
            struct $Ty,
            params $Params { $($params)* },
            $($rest)*
        }

        // 2. Runtime factory registration
        inventory::submit! {
            $crate::indicator::SeriesIndicatorFactory {
                id: $id,
                ctor: $ctor,
            }
        }
    };
}

/// Convenience re-exports
pub mod prelude {
    pub use super::candle_view::CandleView;
    pub use super::trade_view::TradeView;
    pub use super::indicator::{Indicator, EventIndicator, PivotIndicator, PivotEmission};

    // Concrete types — these resolve via build.rs generated includes.
    // Under rust_analyzer they won't resolve (known limitation of the
    // build.rs include! pattern), but cargo build works fine.
    #[cfg(not(rust_analyzer))]
    pub use super::sma::Sma;
    #[cfg(not(rust_analyzer))]
    pub use super::ema::Ema;
    #[cfg(not(rust_analyzer))]
    pub use super::rsi::Rsi;
    #[cfg(not(rust_analyzer))]
    pub use super::zigzag::{ZigZag, ZigZagEmission};
    #[cfg(not(rust_analyzer))]
    pub use super::zigzag_range::{ZigZagRange, ZigZagRangeEmission};
    #[cfg(not(rust_analyzer))]
    pub use super::volume::Volume;
    #[cfg(not(rust_analyzer))]
    pub use super::open_interest::OpenInterest;
}

// Expose the runtime UI/catalog
pub use trading_specs::descriptors;