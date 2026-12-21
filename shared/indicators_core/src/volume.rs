// shared/indicators_core/src/volume.rs
use crate::candle_view::CandleView;
use crate::indicator::Indicator;

pub struct Volume;

impl Volume {
    pub fn new() -> Self { Self }
}

impl Indicator for Volume {
    fn name(&self) -> &'static str { "volume" }
    fn warmup_bars(&self) -> usize { 0 }
    fn update(&mut self, c: &CandleView) -> Option<(i64, f64)> {
        Some((c.ts_ms, c.volume))
    }
}

crate::define_series! {
    /// Volume configuration
    name = "volume",
    display = "Volume",
    struct Volume,
    params VolumeParams {
        #[serde(default)]
        pub interval: Option<String>,
        #[serde(default)]
        pub source: Option<String>,
    },
    ctor = |_| Ok(Box::new(crate::volume::Volume::new())),
    role = "volume",
    pane = "separate",
    is_computational = false,
    plot = { line_type: "histogram", color: "#26A69A" }
}