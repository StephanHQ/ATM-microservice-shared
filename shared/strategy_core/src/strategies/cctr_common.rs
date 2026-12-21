// shared/strategy_core/src/strategies/cctr_common.rs
//!
//! Shared data types between CCTR variants.
//!
//! Verbatim extractions from `cctr.rs` — no behavior change. Visibility is
//! `pub(crate)` so sibling variant modules (e.g. `cctr_zone_fib`) can reuse
//! the same building blocks without duplicating struct definitions.

use crate::prelude::*;
use std::collections::VecDeque;

// ═══════════════════════════════════════════════════════════════════════
// Time-bucketed ACR (wall-clock)
// ═══════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub(crate) struct TimeACR {
    pub(crate) bucket_ms: i64,
    pub(crate) period: usize,
    pub(crate) current_bucket: i64,
    pub(crate) bucket_high: f64,
    pub(crate) bucket_low: f64,
    pub(crate) ranges: VecDeque<f64>,
    pub(crate) started: bool,
}

impl TimeACR {
    pub(crate) fn new(bucket_minutes: i64, period: usize) -> Self {
        Self {
            bucket_ms: bucket_minutes * 60_000, period,
            current_bucket: 0, bucket_high: 0.0, bucket_low: f64::MAX,
            ranges: VecDeque::with_capacity(period + 1), started: false,
        }
    }
    pub(crate) fn update(&mut self, ts_ms: i64, high: f64, low: f64) -> f64 {
        let bucket = (ts_ms / self.bucket_ms) * self.bucket_ms;
        if !self.started {
            self.current_bucket = bucket; self.bucket_high = high;
            self.bucket_low = low; self.started = true; return 0.0;
        }
        if bucket != self.current_bucket {
            let r = self.bucket_high - self.bucket_low;
            if r > 0.0 && r.is_finite() {
                self.ranges.push_back(r);
                if self.ranges.len() > self.period { self.ranges.pop_front(); }
            }
            self.current_bucket = bucket; self.bucket_high = high; self.bucket_low = low;
        } else {
            self.bucket_high = self.bucket_high.max(high);
            self.bucket_low = self.bucket_low.min(low);
        }
        if self.ranges.is_empty() { 0.0 }
        else { self.ranges.iter().sum::<f64>() / self.ranges.len() as f64 }
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Time-bucketed OI tracker
// ═══════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub(crate) struct TimeOI {
    pub(crate) bucket_ms: i64,
    pub(crate) lookback_minutes: i64,
    pub(crate) current_bucket: i64,
    pub(crate) current_oi: f64,
    pub(crate) history: VecDeque<(i64, f64)>,
    pub(crate) started: bool,
}

impl TimeOI {
    pub(crate) fn new(bucket_minutes: i64, lookback_minutes: i64) -> Self {
        let cap = (lookback_minutes / bucket_minutes + 2) as usize;
        Self {
            bucket_ms: bucket_minutes * 60_000, lookback_minutes,
            current_bucket: 0, current_oi: 0.0,
            history: VecDeque::with_capacity(cap), started: false,
        }
    }
    pub(crate) fn update(&mut self, ts_ms: i64, oi: f64) {
        if oi <= 0.0 { return; }
        let bucket = (ts_ms / self.bucket_ms) * self.bucket_ms;
        if !self.started {
            self.current_bucket = bucket; self.current_oi = oi;
            self.history.push_back((bucket, oi)); self.started = true; return;
        }
        if bucket != self.current_bucket {
            self.history.push_back((self.current_bucket, self.current_oi));
            let cutoff = bucket - self.lookback_minutes * 60_000;
            while self.history.front().map(|h| h.0 < cutoff).unwrap_or(false) {
                self.history.pop_front();
            }
            self.current_bucket = bucket;
        }
        self.current_oi = oi;
    }
    pub(crate) fn oi_at(&self, ts_ms: i64, minutes_ago: i64) -> Option<f64> {
        let target = ts_ms - minutes_ago * 60_000;
        self.history.iter().rev().find(|(b, _)| *b <= target).map(|(_, oi)| *oi)
    }
    pub(crate) fn change_pct(&self, ts_ms: i64, minutes: i64) -> Option<f64> {
        let old = self.oi_at(ts_ms, minutes)?;
        if old <= 0.0 { return None; }
        Some(((self.current_oi - old) / old) * 100.0)
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Time-bucketed volume tracker
// ═══════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub(crate) struct TimeVolume {
    pub(crate) bucket_ms: i64,
    pub(crate) period: usize,
    pub(crate) current_bucket: i64,
    pub(crate) current_vol: f64,
    pub(crate) history: VecDeque<f64>,
    pub(crate) started: bool,
}

impl TimeVolume {
    pub(crate) fn new(bucket_minutes: i64, period: usize) -> Self {
        Self {
            bucket_ms: bucket_minutes * 60_000, period,
            current_bucket: 0, current_vol: 0.0,
            history: VecDeque::with_capacity(period + 1), started: false,
        }
    }
    pub(crate) fn update(&mut self, ts_ms: i64, volume: f64) {
        let bucket = (ts_ms / self.bucket_ms) * self.bucket_ms;
        if !self.started {
            self.current_bucket = bucket; self.current_vol = volume;
            self.started = true; return;
        }
        if bucket != self.current_bucket {
            self.history.push_back(self.current_vol);
            if self.history.len() > self.period { self.history.pop_front(); }
            self.current_bucket = bucket; self.current_vol = volume;
        } else { self.current_vol += volume; }
    }
    pub(crate) fn avg_and_current(&self) -> (f64, f64) {
        if self.history.is_empty() { return (0.0, self.current_vol); }
        let avg = self.history.iter().sum::<f64>() / self.history.len() as f64;
        (avg, self.current_vol)
    }
    pub(crate) fn is_spike(&self, mult: f64) -> bool {
        let (avg, cur) = self.avg_and_current();
        avg > 0.0 && cur >= avg * mult
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Swing level from zigzag pivots
// ═══════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub(crate) struct SwingLevel {
    pub(crate) price: f64,
    pub(crate) ts_ms: i64,
    pub(crate) is_high: bool,
    pub(crate) depth: usize,
}

// ═══════════════════════════════════════════════════════════════════════
// 1B: SL Cooldown Entry
// ═══════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub(crate) struct SlCooldownEntry {
    pub(crate) price: f64,
    pub(crate) _ts_ms: i64,
    pub(crate) candles_remaining: usize,
}

// ═══════════════════════════════════════════════════════════════════════
// Timeframe tier
// ═══════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub(crate) enum TfTier { Micro = 0, Intraday = 1, Daily = 2, Weekly = 3, Monthly = 4 }

impl TfTier {
    pub(crate) fn from_timeframe(tf: &str) -> Self {
        match tf {
            "2h" | "4h" | "8h" => Self::Intraday,
            "D" | "1d" => Self::Daily,
            "W" | "1W" => Self::Weekly,
            "M" | "1M" | "3M" | "Y" | "1Y" => Self::Monthly,
            _ => Self::Micro,
        }
    }
    pub(crate) fn tp_multiplier(self) -> f64 {
        match self {
            Self::Micro | Self::Intraday => 1.0,
            Self::Daily => 1.2, Self::Weekly => 1.5, Self::Monthly => 2.0,
        }
    }
    pub(crate) fn has_runner(self) -> bool { self >= Self::Daily }
    pub(crate) fn split(self) -> (f64, f64, f64) {
        match self {
            Self::Micro | Self::Intraday => (0.50, 0.50, 0.00),
            Self::Daily   => (0.50, 0.25, 0.25),
            Self::Weekly  => (0.50, 0.20, 0.30),
            Self::Monthly => (0.40, 0.20, 0.40),
        }
    }
}

pub(crate) fn find_bar_offset(ctx: &crate::context::Context, target_ts_ms: i64, max_lookback: usize) -> Option<usize> {
    // offset 0 = newest bar (largest ts_ms), larger offset = older bar (smaller ts_ms)
    let newest = ctx.candles().get(0)?;
    if newest.ts_ms == target_ts_ms { return Some(0); }
    // target is newer than newest bar: match original behaviour (return offset 0)
    if newest.ts_ms < target_ts_ms { return Some(0); }

    // Find deepest valid offset within [0, max_lookback-1]. O(1) when buffer is full.
    let limit = max_lookback.saturating_sub(1);
    let deepest = if limit == 0 {
        0
    } else if ctx.candles().get(limit).is_some() {
        limit
    } else {
        let mut d = 0usize;
        for i in 1..limit {
            if ctx.candles().get(i).is_none() { break; }
            d = i;
        }
        d
    };

    // Binary search between offset=0 (newest/largest ts) and offset=deepest (oldest/smallest ts).
    let mut lo = 0usize;
    let mut hi = deepest;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match ctx.candles().get(mid) {
            Some(c) if c.ts_ms == target_ts_ms => return Some(mid),
            Some(c) if c.ts_ms > target_ts_ms => lo = mid + 1, // bar newer than target → go deeper
            Some(_) => { hi = if mid > 0 { mid - 1 } else { return Some(0); } }  // bar older → go shallower
            None    => { hi = if mid > 0 { mid - 1 } else { return Some(0); } }
        }
    }
    match ctx.candles().get(lo) {
        Some(c) if c.ts_ms > target_ts_ms && lo >= deepest => None, // all bars newer than target
        Some(c) if c.ts_ms >= target_ts_ms => Some(lo),             // bar at or newer than target
        Some(_) if lo > 0 => Some(lo - 1),                          // bar older than target → return newer neighbour
        _ => Some(lo),
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Fee-aware TP calculator
// ═══════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone)]
pub(crate) struct FeeConfig {
    pub(crate) taker_fee_pct: f64,
    pub(crate) maker_fee_pct: f64,
    pub(crate) use_limit_exits: bool,
    pub(crate) tp1_close_pct: f64,
    pub(crate) min_profit_mult: f64,
    pub(crate) gate_acr_mult: f64,
}

impl FeeConfig {
    pub(crate) fn exit_fee(&self) -> f64 { if self.use_limit_exits { self.maker_fee_pct } else { self.taker_fee_pct } }
    pub(crate) fn round_trip_fee(&self) -> f64 { self.taker_fee_pct + self.exit_fee() }
    pub(crate) fn min_tp1_pct(&self) -> f64 { (self.round_trip_fee() * self.min_profit_mult) / self.tp1_close_pct }
    pub(crate) fn min_tp1_abs(&self, price: f64) -> f64 { price * self.min_tp1_pct() }
    pub(crate) fn min_tp2_pct(&self) -> f64 {
        let remaining = 1.0 - self.tp1_close_pct;
        if remaining <= 0.0 { return self.min_tp1_pct(); }
        (self.exit_fee() * self.min_profit_mult) / remaining
    }
    pub(crate) fn min_tp2_abs(&self, price: f64) -> f64 { price * self.min_tp2_pct() }
    pub(crate) fn effective_tp1(&self, raw_tp1: f64, price: f64) -> (f64, bool) {
        let floor = self.min_tp1_abs(price);
        let eff = raw_tp1.max(floor);
        (eff, floor <= raw_tp1 * self.gate_acr_mult)
    }
    pub(crate) fn effective_tp2(&self, raw_tp2: f64, eff_tp1: f64, price: f64) -> f64 {
        raw_tp2.max(eff_tp1 + self.min_tp2_abs(price))
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Per-trade feature capture (populated at detection, completed at entry)
// ═══════════════════════════════════════════════════════════════════════

#[derive(Clone)]
pub(crate) struct CctrPending {
    pub(crate) level_count: u16,
    pub(crate) top_level_name: String,
    pub(crate) has_sfp: bool,
    /// NOT "which zigzag depth produced this level" — it is "the DEEPEST zigzag
    /// that also confirmed this level". Do not stratify on it. Traced 2026-07-17:
    ///
    /// The four zigzags (d30/50/100/200) feed one shared, un-deduplicated swing
    /// deque capped at 80 globally. Their pivot sets are approximately NESTED — a
    /// bar that is the extremum over ±100 is necessarily the extremum over ±15 —
    /// so one physical price is emitted by several depths. Confirmation fires at
    /// bar `k_next + 1 + d`, so the deeper copy of the same price is pushed LATER,
    /// and `bullish_sfp`/`bearish_sfp` use `.iter().rev().find(..)`, which returns
    /// the entry nearest the back: the deepest depth that confirmed. d30 therefore
    /// wins only for minor swings no deeper zigzag ever confirmed — which is the
    /// measured 1.7% residual, not an anomaly.
    ///
    /// This also inflates `level_count` and crowds `build_label`'s `.take(3)`,
    /// so deduplicating the deque would shift every label bucket and break
    /// comparability with run012-018. That fix needs its own hypothesis ID and run;
    /// see experiments/design/sfp_research_plan.md (Phase 2, step 4 — CCTR-only).
    /// Note `0` is the "no SFP" sentinel: gate on `has_sfp`, or no-SFP trades fold
    /// into a phantom d0 bucket.
    pub(crate) sfp_depth: u16,
    pub(crate) div_cvd_fine: bool, pub(crate) div_obv_fine: bool, pub(crate) div_oi_fine: bool,
    pub(crate) div_cvd_med: bool,  pub(crate) div_obv_med: bool,  pub(crate) div_oi_med: bool,
    pub(crate) tent_cvd_fine: bool, pub(crate) tent_obv_fine: bool, pub(crate) tent_oi_fine: bool,
    pub(crate) div_confirmed_count: u8,
    pub(crate) div_tentative_count: u8,
    pub(crate) absorption_ratio: f64,
    pub(crate) trap_oi_change_pct: f64,
    pub(crate) vol_ratio: f64,
    pub(crate) wick_ratio: f64,
    pub(crate) body_pct: f64,
    pub(crate) near_prev_sl: bool,
    pub(crate) session: bool,
    pub(crate) hour_utc: u8,
    pub(crate) entry_ts_ms: i64,
    pub(crate) direction: String,
    pub(crate) bars_since_color_change: u8,
}

// ═══════════════════════════════════════════════════════════════════════
// Position state machine
// ═══════════════════════════════════════════════════════════════════════

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) enum Pos {
    Flat,
    WaitLong  { sl: f64, tf_tier: TfTier, label: String },
    WaitShort { sl: f64, tf_tier: TfTier, label: String },
    Long  {
        entry: f64, sl: f64, tp1: f64, tp2: f64,
        tp1_hit: bool, tp2_hit: bool,
        tp3_target: Option<f64>, trailing_sl: Option<f64>,
        tier: TfTier, label: String,
        mae: f64, mfe: f64, mae_bars: u16, mfe_bars: u16, bar_count: u16,
        #[serde(default)]
        triggered_by_mark: bool,
    },
    Short {
        entry: f64, sl: f64, tp1: f64, tp2: f64,
        tp1_hit: bool, tp2_hit: bool,
        tp3_target: Option<f64>, trailing_sl: Option<f64>,
        tier: TfTier, label: String,
        mae: f64, mfe: f64, mae_bars: u16, mfe_bars: u16, bar_count: u16,
        #[serde(default)]
        triggered_by_mark: bool,
    },
    StalkLong  { level_price: f64, sl: f64, bars_left: usize, tf_tier: TfTier, label: String },
    StalkShort { level_price: f64, sl: f64, bars_left: usize, tf_tier: TfTier, label: String },
}
