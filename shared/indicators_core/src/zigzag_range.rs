// shared/indicators_core/src/zigzag_range.rs
// ZigZagRange — ZigZag pivots + Trailing Range Logic
use crate::candle_view::CandleView;
use crate::indicator::{PivotIndicator, PivotEmission};
use trading_specs::OutputSpec;

#[derive(Clone, Debug, serde::Serialize, schemars::JsonSchema)]
pub struct ZigZagRangeEmission {
    pub ts_ms: i64,
    pub price: f64,
    pub lane: String,
    pub is_high: bool,
    pub pivot_kind: String,
    pub cum_volume: f64,
    pub label: String,
}

impl OutputSpec for ZigZagRangeEmission {
    const NAME: &'static str = "zigzag_range_emission";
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
        if self.show_price { out.push_str(&format!("{end}")); }
        if self.show_change {
            if !out.is_empty() { out.push(' '); }
            match self.change_mode {
                DiffMode::Absolute => {
                    let diff = end - start;
                    let sign = if diff >= 0.0 { "+" } else { "" };
                    out.push_str(&format!("({sign}{diff})"));
                }
                DiffMode::Percent => {
                    out.push_str(&format!("({:+.2}%)", Self::pct(start, end)));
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

#[derive(Clone, Debug)]
struct Pivot {
    idx: usize,
    ts_ms: i64,
    price: f64,
    is_high: bool,
}

pub struct ZigZagRange {
    s: Settings,
    times: Vec<i64>,
    highs: Vec<f64>,
    lows:  Vec<f64>,
    vols:  Vec<f64>,
    pivots: Vec<Pivot>,
    
    // Active Range Lanes
    range_top: Option<Pivot>,
    range_bottom: Option<Pivot>,
    
    // Forward-looking state: wait for next counter pivot
    awaiting_bottom_update: bool,  // When true, next confirmed LOW updates range_bottom
    awaiting_top_update: bool,     // When true, next confirmed HIGH updates range_top
}

impl ZigZagRange {
    pub fn new(dev: f64, depth: usize, allow_on_one_bar: bool) -> Self {
        Self {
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
            pivots: vec![],
            range_top: None,
            range_bottom: None,
            awaiting_bottom_update: false,
            awaiting_top_update: false,
        }
    }

    #[inline]
    fn is_high_at(&self, k: usize, d: usize) -> bool {
        if k < d || k + d >= self.highs.len() { return false; }
        let p = self.highs[k];
        for j in k.saturating_sub(d)..k { if self.highs[j] >  p { return false; } }
        for j in (k + 1)..=k + d      { if self.highs[j] >= p { return false; } }
        true
    }

    #[inline]
    fn is_low_at(&self, k: usize, d: usize) -> bool {
        if k < d || k + d >= self.lows.len() { return false; }
        let p = self.lows[k];
        for j in k.saturating_sub(d)..k { if self.lows[j]  <  p { return false; } }
        for j in (k + 1)..=k + d      { if self.lows[j]  <= p { return false; } }
        true
    }

    #[inline]
    fn dev_pct(from: f64, to: f64) -> f64 {
        if from == 0.0 { 0.0 } else { 100.0 * (to - from) / from.abs() }
    }

    fn push_or_update(&mut self, k: usize, is_high: bool) -> (bool, bool) {
        let ts = self.times[k];
        let price = if is_high { self.highs[k] } else { self.lows[k] };

        if let Some(last) = self.pivots.last_mut() {
            if last.is_high == is_high {
                let better = if is_high { price > last.price } else { price < last.price };
                if better {
                    last.idx = k; last.ts_ms = ts; last.price = price;
                }
                return (better, false);
            } else {
                let dev = Self::dev_pct(last.price, price);
                let ok = (!last.is_high && dev >= self.s.dev_threshold)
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
        if a < b { self.vols[(a + 1)..=b].iter().copied().sum() } else { 0.0 }
    }

    /// Apply Range Rules with forward-looking counter pivot logic
    /// When breakout occurs: update breakout side immediately, wait for NEXT counter pivot
    /// Also updates range if the underlying pivot is updated (not just appended)
    fn apply_range_rules(&mut self, new_pivot: &Pivot, current_ts: i64, is_new_pivot: bool) -> Vec<ZigZagRangeEmission> {
        let mut emissions = Vec::new();

        let current_top_price = self.range_top.as_ref().map(|p| p.price);
        let current_bottom_price = self.range_bottom.as_ref().map(|p| p.price);
        let current_top_idx = self.range_top.as_ref().map(|p| p.idx);
        let current_bottom_idx = self.range_bottom.as_ref().map(|p| p.idx);

        if new_pivot.is_high {
            // New or updated HIGH pivot
            
            // Check if we were awaiting a HIGH to update range_top (after a LOW breakout)
            if is_new_pivot && self.awaiting_top_update {
                self.range_top = Some(new_pivot.clone());
                self.awaiting_top_update = false;
                emissions.push(ZigZagRangeEmission {
                    ts_ms: current_ts,
                    price: new_pivot.price,
                    lane: "range_top".into(),
                    is_high: true,
                    pivot_kind: "range_top".into(),
                    cum_volume: 0.0,
                    label: format!("{}", new_pivot.price),
                });
            } else if !is_new_pivot {
                // Pivot was UPDATED - check if it's the same pivot as our range_top
                if current_top_idx == Some(new_pivot.idx) && new_pivot.price > current_top_price.unwrap_or(0.0) {
                    self.range_top = Some(new_pivot.clone());
                    emissions.push(ZigZagRangeEmission {
                        ts_ms: current_ts,
                        price: new_pivot.price,
                        lane: "range_top".into(),
                        is_high: true,
                        pivot_kind: "range_top".into(),
                        cum_volume: 0.0,
                        label: format!("{}", new_pivot.price),
                    });
                } else if self.awaiting_top_update {
                    // We're awaiting but this is an update to a different pivot? 
                    // This shouldn't happen normally, but handle it
                    let should_update = current_top_price.map(|p| new_pivot.price > p).unwrap_or(true);
                    if should_update {
                        self.range_top = Some(new_pivot.clone());
                        emissions.push(ZigZagRangeEmission {
                            ts_ms: current_ts,
                            price: new_pivot.price,
                            lane: "range_top".into(),
                            is_high: true,
                            pivot_kind: "range_top".into(),
                            cum_volume: 0.0,
                            label: format!("{}", new_pivot.price),
                        });
                    }
                }
            }
            
            // Check if this HIGH breaks the current range_top (new breakout)
            let breaks_top = current_top_price.map(|p| new_pivot.price > p).unwrap_or(true);
            
            if breaks_top && (is_new_pivot || current_top_idx != Some(new_pivot.idx)) {
                // Update range_top
                self.range_top = Some(new_pivot.clone());
                emissions.push(ZigZagRangeEmission {
                    ts_ms: current_ts,
                    price: new_pivot.price,
                    lane: "range_top".into(),
                    is_high: true,
                    pivot_kind: "range_top".into(),
                    cum_volume: 0.0,
                    label: format!("{}", new_pivot.price),
                });
                
                // Only set awaiting flag on NEW pivot, not updates
                if is_new_pivot {
                    self.awaiting_bottom_update = true;
                }
            }
        } else {
            // New or updated LOW pivot
            
            // Check if we were awaiting a LOW to update range_bottom (after a HIGH breakout)
            if is_new_pivot && self.awaiting_bottom_update {
                self.range_bottom = Some(new_pivot.clone());
                self.awaiting_bottom_update = false;
                emissions.push(ZigZagRangeEmission {
                    ts_ms: current_ts,
                    price: new_pivot.price,
                    lane: "range_bottom".into(),
                    is_high: false,
                    pivot_kind: "range_bottom".into(),
                    cum_volume: 0.0,
                    label: format!("{}", new_pivot.price),
                });
            } else if !is_new_pivot {
                // Pivot was UPDATED - check if it's the same pivot as our range_bottom
                if current_bottom_idx == Some(new_pivot.idx) && new_pivot.price < current_bottom_price.unwrap_or(f64::MAX) {
                    self.range_bottom = Some(new_pivot.clone());
                    emissions.push(ZigZagRangeEmission {
                        ts_ms: current_ts,
                        price: new_pivot.price,
                        lane: "range_bottom".into(),
                        is_high: false,
                        pivot_kind: "range_bottom".into(),
                        cum_volume: 0.0,
                        label: format!("{}", new_pivot.price),
                    });
                } else if self.awaiting_bottom_update {
                    // We're awaiting but this is an update to a different pivot?
                    let should_update = current_bottom_price.map(|p| new_pivot.price < p).unwrap_or(true);
                    if should_update {
                        self.range_bottom = Some(new_pivot.clone());
                        emissions.push(ZigZagRangeEmission {
                            ts_ms: current_ts,
                            price: new_pivot.price,
                            lane: "range_bottom".into(),
                            is_high: false,
                            pivot_kind: "range_bottom".into(),
                            cum_volume: 0.0,
                            label: format!("{}", new_pivot.price),
                        });
                    }
                }
            }
            
            // Check if this LOW breaks the current range_bottom (new breakout)
            let breaks_bottom = current_bottom_price.map(|p| new_pivot.price < p).unwrap_or(true);

            if breaks_bottom && (is_new_pivot || current_bottom_idx != Some(new_pivot.idx)) {
                // Update range_bottom
                self.range_bottom = Some(new_pivot.clone());
                emissions.push(ZigZagRangeEmission {
                    ts_ms: current_ts,
                    price: new_pivot.price,
                    lane: "range_bottom".into(),
                    is_high: false,
                    pivot_kind: "range_bottom".into(),
                    cum_volume: 0.0,
                    label: format!("{}", new_pivot.price),
                });
                
                // Only set awaiting flag on NEW pivot, not updates
                if is_new_pivot {
                    self.awaiting_top_update = true;
                }
            }
        }

        emissions
    }

    fn update_internal(&mut self, c: &CandleView) -> Vec<ZigZagRangeEmission> {
        self.times.push(c.ts_ms);
        self.highs.push(c.high);
        self.lows.push(c.low);
        self.vols.push(c.volume);

        let i = self.times.len();
        let d = self.s.d();
        if i <= d * 2 { return vec![]; }
        let k = i - 1 - d;

        let hi_cand = self.is_high_at(k, d);
        let mut appended = false;
        let mut changed = false;  // Track any change (append OR update)
        let mut changed_hi = false;

        if hi_cand {
            let (ch, a) = self.push_or_update(k, true);
            changed_hi = ch;
            changed |= ch;
            appended |= a;
        }

        let lo_cand = self.is_low_at(k, d);
        if lo_cand && (self.s.allow_on_one_bar || !changed_hi) {
            let (ch, a) = self.push_or_update(k, false);
            changed |= ch;
            appended |= a;
        }

        let mut emissions = Vec::new();

        // 1. Emit Main Pivot (Confirmed) - only on NEW pivots
        if appended && self.pivots.len() >= 3 {
            let len = self.pivots.len();
            let prev_idx      = self.pivots[len - 2].idx;
            let prev_ts       = self.pivots[len - 2].ts_ms;
            let prev_price    = self.pivots[len - 2].price;
            let prev_is_high  = self.pivots[len - 2].is_high;

            let counter_idx   = self.pivots[len - 3].idx;
            
            let cum   = self.cum_volume_between(counter_idx, prev_idx);
            let start_price = self.pivots[len - 3].price;
            let label = self.s.format_label(start_price, prev_price, cum);

            emissions.push(ZigZagRangeEmission {
                ts_ms: prev_ts,
                price: prev_price,
                lane: if prev_is_high { "up".into() } else { "down".into() },
                is_high: prev_is_high,
                pivot_kind: if prev_is_high { "main_high".into() } else { "main_low".into() },
                cum_volume: cum,
                label: label.clone(),
            });
        }

        // 2. Range Logic - process on ANY change (append OR update)
        if changed && self.pivots.len() >= 2 {
            let len = self.pivots.len();
            let curr = self.pivots[len - 1].clone(); // Current pivot (may be new or updated)
            
            // Apply range rules with forward-looking logic
            let range_emissions = self.apply_range_rules(&curr, c.ts_ms, appended);
            emissions.extend(range_emissions);
        }
        
        emissions
    }
}

impl PivotIndicator for ZigZagRange {
    fn name(&self) -> &'static str { "zigzag_range" }
    fn warmup_bars(&self) -> usize { self.s.depth }
    
    fn update(&mut self, c: &CandleView) -> Vec<PivotEmission> {
        let emissions = self.update_internal(c);
        
        emissions.into_iter().map(|e| PivotEmission {
            ts_ms: e.ts_ms,
            price: e.price,
            is_high: e.is_high,
            pivot_kind: e.pivot_kind,
            cum_volume: e.cum_volume,
            label: e.label,
            range_top_ts_ms: None,
            range_top_price: None,
            range_bottom_ts_ms: None,
            range_bottom_price: None,
        }).collect()
    }
}

inventory::submit! {
    crate::indicator::PivotIndicatorFactory {
        id: "zigzag_range",
        ctor: |params| {
            let dev = params.get("dev").and_then(|v| v.as_f64()).unwrap_or(1.0);
            let depth = params.get("depth").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
            let allow = params.get("allow_on_one_bar").and_then(|v| v.as_bool()).unwrap_or(false);
            Ok(Box::new(ZigZagRange::new(dev, depth, allow)))
        }
    }
}

fn def_dev() -> f64 { 1.0 }
fn def_depth() -> usize { 10 }
fn def_allow() -> bool { false }

trading_specs::events_indicator! {
    name = "zigzag_range",
    display = "ZigZag (Range)",
    struct ZigZagRange,
    output ZigZagRangeEmission,
    params ZigZagRangeParams {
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
        ("lane", "string"),
        ("is_high", "bool"),
        ("pivot_kind", "string"),
        ("cum_volume", "f64"),
        ("label", "string")
    ],
    lines = [
        {
            name: "main",
            line_type: "line",
            line_style: "solid",
            line_width: 1.5,
            default_visible: true,
            color: "#9C27B0",
            pivot_kinds: ["main_high", "main_low"],
        },
        {
            name: "range_top",
            line_type: "step",
            line_style: "dashed",
            step_mode: "end",
            line_width: 2.0,
            default_visible: true,
            color: "#F97316",
            pivot_kinds: ["range_top"],
        },
        {
            name: "range_bottom",
            line_type: "step",
            line_style: "dashed",
            step_mode: "end",
            line_width: 2.0,
            default_visible: true,
            color: "#3B82F6",
            pivot_kinds: ["range_bottom"],
        },
    ]
}