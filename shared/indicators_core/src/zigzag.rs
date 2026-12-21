// Pine-aligned ZigZag: emits pivot *events* when a new pivot confirms.
use crate::candle_view::CandleView;
use crate::indicator::{PivotIndicator, PivotEmission};
use trading_specs::OutputSpec;

/// Event emitted when a pivot gets confirmed (i.e., a new pivot was appended).
#[derive(Clone, Debug, serde::Serialize, schemars::JsonSchema)]
pub struct ZigZagEmission {
    pub ts_ms: i64,
    pub price: f64,
    pub is_high: bool,
    pub pivot_kind: String,
    pub cum_volume: f64,
    pub label: String,
}

// Output spec marker for the emission
impl OutputSpec for ZigZagEmission {
    const NAME: &'static str = "zigzag_emission";
}

#[derive(Copy, Clone, Debug)]
enum DiffMode { Percent, Absolute }

#[derive(Clone, Debug)]
struct Settings {
    dev_threshold: f64,
    depth: usize,
    allow_on_one_bar: bool,
    show_price: bool,
    show_change: bool,
    show_cum_volume: bool,
    change_mode: DiffMode,
}

impl Settings {
    fn d(&self) -> usize { (self.depth / 2).max(2) }

    #[inline]
    fn pct(from: f64, to: f64) -> f64 {
        if from == 0.0 { 0.0 } else { 100.0 * (to - from) / from.abs() }
    }

    fn format_label(&self, start: f64, end: f64, vol: f64) -> String {
        let mut out = String::new();

        if self.show_price {
            out.push_str(&format!("{end}"));
        }

        if self.show_change {
            if !out.is_empty() { out.push(' '); }
            match self.change_mode {
                DiffMode::Absolute => {
                    let diff = end - start;
                    let sign = if diff >= 0.0 { "+" } else { "" };
                    out.push_str(&format!("({sign}{diff})"));
                }
                DiffMode::Percent => {
                    let pct = Self::pct(start, end);
                    out.push_str(&format!("({:+.2}%)", pct));
                }
            }
        }

        if self.show_cum_volume {
            if !out.is_empty() { out.push('\n'); }
            out.push_str(&format!("{vol}"));
        }

        out
    }
}

/// Internal pivot representation (bar index + fixed values).
#[derive(Clone, Debug)]
struct Pivot {
    idx: usize,
    ts_ms: i64,
    price: f64,
    is_high: bool,
}

/// ZigZag aligned with the example script.
pub struct ZigZag {
    s: Settings,
    // series buffers (indices are absolute; subtract base_offset to get vec position)
    times: Vec<i64>,
    highs: Vec<f64>,
    lows:  Vec<f64>,
    vols:  Vec<f64>,
    base_offset: usize,
    // confirmed pivots (alternating highs/lows); idx fields are absolute
    pivots: Vec<Pivot>,
}

impl ZigZag {
    /// Keep the same ctor signature your service already uses.
    pub fn new(dev: f64, depth: usize, allow_on_one_bar: bool) -> Self {
        ZigZag {
            s: Settings {
                dev_threshold: dev,
                depth,
                allow_on_one_bar,
                show_price: true,
                show_change: true,
                show_cum_volume: true,
                change_mode: DiffMode::Percent,
            },
            times: vec![],
            highs: vec![],
            lows:  vec![],
            vols:  vec![],
            base_offset: 0,
            pivots: vec![],
        }
    }

    // Inline accessors: all public indices are absolute; subtract base_offset for vec position.
    #[inline] fn h(&self, k: usize) -> f64 { self.highs[k - self.base_offset] }
    #[inline] fn l(&self, k: usize) -> f64 { self.lows [k - self.base_offset] }
    #[inline] fn t(&self, k: usize) -> i64 { self.times[k - self.base_offset] }

    #[inline]
    fn is_high_at(&self, k: usize, d: usize) -> bool {
        if k < d || k + d >= self.highs.len() + self.base_offset { return false; }
        let p = self.h(k);
        for j in k.saturating_sub(d)..k { if self.h(j) >  p { return false; } }
        for j in (k + 1)..=k + d      { if self.h(j) >= p { return false; } }
        true
    }

    #[inline]
    fn is_low_at(&self, k: usize, d: usize) -> bool {
        if k < d || k + d >= self.lows.len() + self.base_offset { return false; }
        let p = self.l(k);
        for j in k.saturating_sub(d)..k { if self.l(j) <  p { return false; } }
        for j in (k + 1)..=k + d      { if self.l(j) <= p { return false; } }
        true
    }

    #[inline]
    fn calc_dev_pct(from: f64, to: f64) -> f64 {
        if from == 0.0 { 0.0 } else { 100.0 * (to - from) / from.abs() }
    }

    /// Append a new pivot or update the most recent pivot if the direction matches.
    /// Returns (changed, appended_new).
    fn push_or_update(&mut self, k: usize, is_high: bool) -> (bool, bool) {
        let ts = self.t(k);
        let price = if is_high { self.h(k) } else { self.l(k) };

        if let Some(last) = self.pivots.last_mut() {
            if last.is_high == is_high {
                let better = if is_high { price > last.price } else { price < last.price };
                if better {
                    last.idx = k;
                    last.ts_ms = ts;
                    last.price = price;
                }
                return (better, false);
            } else {
                let dev = Self::calc_dev_pct(last.price, price);
                let ok =
                    (!last.is_high && dev >= self.s.dev_threshold)
                 || ( last.is_high && dev <= -self.s.dev_threshold);

                if ok {
                    self.pivots.push(Pivot { idx: k, ts_ms: ts, price, is_high });
                    return (true, true);
                }
                return (false, false);
            }
        }

        self.pivots.push(Pivot { idx: k, ts_ms: ts, price, is_high });
        (true, true)
    }

    #[inline]
    fn cum_volume_between(&self, a: usize, b: usize) -> f64 {
        if a < b && a.saturating_add(1) >= self.base_offset && b >= self.base_offset {
            let lo = a + 1 - self.base_offset;
            let hi = b - self.base_offset;
            if hi < self.vols.len() {
                self.vols[lo..=hi].iter().copied().sum()
            } else {
                0.0
            }
        } else {
            0.0
        }
    }

    /// Return the current tentative (unconfirmed) pivot, if any.
    /// This is the most recent pivot in the internal list — it has NOT
    /// been confirmed by a counter-move yet. It changes or disappears
    /// as new bars arrive.
    ///
    /// Returns None if fewer than 1 pivot exists.
    pub fn tentative_pivot(&self) -> Option<ZigZagEmission> {
        let last = self.pivots.last()?;
        let (start_price, cum) = if self.pivots.len() >= 2 {
            let prev = &self.pivots[self.pivots.len() - 2];
            (prev.price, self.cum_volume_between(prev.idx, last.idx))
        } else {
            (last.price, 0.0)
        };

        Some(ZigZagEmission {
            ts_ms: last.ts_ms,
            price: last.price,
            is_high: last.is_high,
            pivot_kind: if last.is_high { "tentative_high".into() } else { "tentative_low".into() },
            cum_volume: cum,
            label: self.s.format_label(start_price, last.price, cum),
        })
    }

    /// Feed a candle and (optionally) emit a confirmed pivot for persistence.
    fn update_internal(&mut self, c: &crate::candle_view::CandleView) -> Option<ZigZagEmission> {
        self.times.push(c.ts_ms);
        self.highs.push(c.high);
        self.lows.push(c.low);
        self.vols.push(c.volume);

        let i = self.times.len() + self.base_offset;
        let d = self.s.d();
        if i <= d * 2 { return None; }
        let k = i - 1 - d;

        let hi_cand = self.is_high_at(k, d);
        let mut appended = false;
        let mut changed_hi = false;

        if hi_cand {
            let (changed, a) = self.push_or_update(k, true);
            changed_hi = changed;
            appended |= a;
        }

        let lo_cand = self.is_low_at(k, d);
        if lo_cand && (self.s.allow_on_one_bar || !changed_hi) {
            let (_changed, a) = self.push_or_update(k, false);
            appended |= a;
        }

        let emission = if appended && self.pivots.len() >= 2 {
            let prev = &self.pivots[self.pivots.len() - 2];
            let next = &self.pivots[self.pivots.len() - 1];

            let cum = self.cum_volume_between(prev.idx, next.idx);
            let label = self.s.format_label(prev.price, next.price, cum);

            Some(ZigZagEmission {
                ts_ms: prev.ts_ms,
                price: prev.price,
                is_high: prev.is_high,
                pivot_kind: if prev.is_high { "high".into() } else { "low".into() },
                cum_volume: cum,
                label,
            })
        } else {
            None
        };

        // Prune front of buffers to keep only what is needed:
        //   • the pivot-detection window [k-d … k+d]
        //   • all bars from the second-to-last pivot onward (for cum_volume_between)
        // When only 1 pivot exists it will become prev on the next emission, so
        // keep its bar in the buffer to avoid an underflow in cum_volume_between.
        let prune_up_to = if self.pivots.len() >= 2 {
            let prev_idx = self.pivots[self.pivots.len() - 2].idx;
            prev_idx.min(k.saturating_sub(d))
        } else if let Some(sole) = self.pivots.first() {
            sole.idx.min(k.saturating_sub(d))
        } else {
            k.saturating_sub(d)
        };
        let remove = prune_up_to.saturating_sub(self.base_offset);
        if remove > 0 {
            self.times.drain(..remove);
            self.highs.drain(..remove);
            self.lows.drain(..remove);
            self.vols.drain(..remove);
            self.base_offset += remove;
        }

        emission
    }
}

impl PivotIndicator for ZigZag {
    fn name(&self) -> &'static str { "zigzag" }
    fn warmup_bars(&self) -> usize { self.s.depth }
    
    fn update(&mut self, c: &CandleView) -> Vec<PivotEmission> {
        if let Some(emission) = self.update_internal(c) {
            vec![PivotEmission {
                ts_ms: emission.ts_ms,
                price: emission.price,
                is_high: emission.is_high,
                pivot_kind: emission.pivot_kind,
                cum_volume: emission.cum_volume,
                label: emission.label,
                range_top_ts_ms: None,
                range_top_price: None,
                range_bottom_ts_ms: None,
                range_bottom_price: None,
            }]
        } else {
            vec![]
        }
    }
}

// Register in inventory
inventory::submit! {
    crate::indicator::PivotIndicatorFactory {
        id: "zigzag",
        ctor: |params| {
            let dev = params.get("dev").and_then(|v| v.as_f64()).unwrap_or(1.0);
            let depth = params.get("depth").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
            let allow = params.get("allow_on_one_bar").and_then(|v| v.as_bool()).unwrap_or(false);
            Ok(Box::new(ZigZag::new(dev, depth, allow)))
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// ZigZagTentative — emits unconfirmed pivots every bar
// ─────────────────────────────────────────────────────────────────────────────

/// ZigZag variant that emits TENTATIVE (unconfirmed) pivots every bar.
/// Used by divergence detection to get early signals without waiting
/// for confirmation delay.
///
/// Emissions:
/// - "tentative_high" / "tentative_low": the current working pivot (changes each bar)
/// - "high" / "low": confirmed pivots (same as standard ZigZag)
pub struct ZigZagTentative {
    inner: ZigZag,
    last_tentative_ts: i64,
    last_tentative_is_high: Option<bool>,
    /// Suppresses tentative pivot allocations during historical backfill.
    /// Confirmed pivots still emit. Live path must keep this false.
    pub backfill_mode: bool,
}

impl ZigZagTentative {
    pub fn new(dev: f64, depth: usize, allow_on_one_bar: bool) -> Self {
        Self {
            inner: ZigZag::new(dev, depth, allow_on_one_bar),
            last_tentative_ts: 0,
            last_tentative_is_high: None,
            backfill_mode: false,
        }
    }
}

impl PivotIndicator for ZigZagTentative {
    fn name(&self) -> &'static str { "zigzag_tentative" }
    fn warmup_bars(&self) -> usize { self.inner.s.depth }

    fn update(&mut self, c: &CandleView) -> Vec<PivotEmission> {
        let mut out = Vec::new();

        if let Some(confirmed) = self.inner.update_internal(c) {
            out.push(PivotEmission {
                ts_ms: confirmed.ts_ms,
                price: confirmed.price,
                is_high: confirmed.is_high,
                pivot_kind: confirmed.pivot_kind,
                cum_volume: confirmed.cum_volume,
                label: confirmed.label,
                range_top_ts_ms: None,
                range_top_price: None,
                range_bottom_ts_ms: None,
                range_bottom_price: None,
            });
        }

        if !self.backfill_mode {
            if let Some(tent) = self.inner.tentative_pivot() {
                let changed = tent.ts_ms != self.last_tentative_ts
                    || self.last_tentative_is_high != Some(tent.is_high);
                if changed {
                    self.last_tentative_ts = tent.ts_ms;
                    self.last_tentative_is_high = Some(tent.is_high);
                    out.push(PivotEmission {
                        ts_ms: tent.ts_ms,
                        price: tent.price,
                        is_high: tent.is_high,
                        pivot_kind: tent.pivot_kind,
                        cum_volume: tent.cum_volume,
                        label: tent.label,
                        range_top_ts_ms: None,
                        range_top_price: None,
                        range_bottom_ts_ms: None,
                        range_bottom_price: None,
                    });
                }
            }
        }

        out
    }
}

impl crate::indicator::BatchPivotIndicator for ZigZagTentative {
    fn update_batch(
        &mut self,
        timestamps: &[i64],
        opens: &[f64],
        highs: &[f64],
        lows: &[f64],
        closes: &[f64],
        volumes: &[f64],
    ) -> Vec<PivotEmission> {
        let len = timestamps.len();
        let mut emissions = Vec::with_capacity(len / 20);

        for i in 0..len {
            let cv = CandleView {
                ts_ms: timestamps[i],
                open: opens[i],
                high: highs[i],
                low: lows[i],
                close: closes[i],
                volume: volumes[i],
                open_interest: None,
                cvd: None,
                obv: None,
                delta: None,
                buy_volume: None,
                sell_volume: None,
            };
            emissions.extend(self.update(&cv));
        }

        emissions
    }

    fn set_backfill_mode(&mut self, on: bool) {
        self.backfill_mode = on;
    }
}

inventory::submit! {
    crate::indicator::PivotIndicatorFactory {
        id: "zigzag_tentative",
        ctor: |params| {
            let dev = params.get("dev").and_then(|v| v.as_f64()).unwrap_or(1.0);
            let depth = params.get("depth").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
            let allow = params.get("allow_on_one_bar").and_then(|v| v.as_bool()).unwrap_or(false);
            Ok(Box::new(ZigZagTentative::new(dev, depth, allow)))
        }
    }
}

// ---- Params + Spec + UI + Registry ----------------------------------------

fn def_dev() -> f64 { 1.0 }
fn def_depth() -> usize { 10 }
fn def_allow() -> bool { false }

trading_specs::events_indicator! {
    /// ZigZag configuration - alternating high/low pivots with connecting polyline
    name = "zigzag",
    display = "ZigZag",
    struct ZigZag,
    output ZigZagEmission,
    params ZigZagParams {
        /// deviation threshold in %
        #[serde(default = "def_dev")]
        pub dev: f64,
        /// "min length" from the example
        #[serde(default = "def_depth")]
        pub depth: usize,
        /// allow high & low pivot on same bar
        #[serde(default = "def_allow")]
        pub allow_on_one_bar: bool,
        /// input interval (None = inherit)
        #[serde(default)]
        pub interval: Option<String>,
    },
    role = "events",
    pane = "overlay",
    fields [
        ("ts_ms", "i64"),
        ("price", "f64"),
        ("is_high", "bool"),
        ("pivot_kind", "string"),
        ("cum_volume", "f64"),
        ("label", "string"),
    ],
    lines = [
        {
            name: "zigzag",
            line_type: "line",
            line_style: "solid",
            line_width: 1.5,
            default_visible: true,
            color: "#9C27B0",
            pivot_kinds: ["high", "low"],
        },
    ]
}

trading_specs::events_indicator! {
    /// ZigZag with tentative pivot emission — emits unconfirmed pivots each bar
    /// for early divergence detection without waiting for confirmation delay.
    name = "zigzag_tentative",
    display = "ZigZag (Tentative)",
    struct ZigZagTentative,
    output ZigZagEmission,
    params ZigZagTentativeParams {
        #[serde(default = "def_dev")]
        pub dev: f64,
        #[serde(default = "def_depth")]
        pub depth: usize,
        #[serde(default = "def_allow")]
        pub allow_on_one_bar: bool,
        #[serde(default)]
        pub interval: Option<String>,
    },
    role = "events",
    pane = "overlay",
    fields [
        ("ts_ms", "i64"),
        ("price", "f64"),
        ("is_high", "bool"),
        ("pivot_kind", "string"),
        ("cum_volume", "f64"),
        ("label", "string"),
    ],
    lines = [
        {
            name: "zigzag",
            line_type: "line",
            line_style: "solid",
            line_width: 1.5,
            default_visible: true,
            color: "#9C27B0",
            pivot_kinds: ["high", "low", "tentative_high", "tentative_low"],
        },
    ]
}