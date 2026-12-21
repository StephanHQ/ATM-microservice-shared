// shared/strategy_core/src/modules/divergence.rs

use std::collections::VecDeque;

// ─────────────────────────────────────────────────────────────────────────
// Public types
// ─────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DivergenceSource {
    Cvd,
    Obv,
    Delta,
    Volume,
    OpenInterest,
}

impl DivergenceSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Cvd          => "cvd",
            Self::Obv          => "obv",
            Self::Delta        => "delta",
            Self::Volume       => "vol",
            Self::OpenInterest => "oi",
        }
    }

    pub fn display(self) -> &'static str {
        match self {
            Self::Cvd          => "CVD",
            Self::Obv          => "OBV",
            Self::Delta        => "Delta",
            Self::Volume       => "Volume",
            Self::OpenInterest => "OI",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "cvd" | "cum_delta"      => Some(Self::Cvd),
            "obv"                    => Some(Self::Obv),
            "delta"                  => Some(Self::Delta),
            "vol" | "volume"         => Some(Self::Volume),
            "oi"  | "open_interest"  => Some(Self::OpenInterest),
            _                        => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DivergenceKind {
    Bearish,
    Bullish,
}

impl DivergenceKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Bearish => "bear",
            Self::Bullish => "bull",
        }
    }
}

/// Whether this emission is the first bar the divergence was confirmed,
/// or a continuation bar where the condition still structurally holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DivergenceEmissionKind {
    /// The bar on which the second pivot confirmed the divergence.
    New,
    /// Subsequent bars — condition still holds, not yet negated.
    Continuation,
}

#[derive(Clone, Debug)]
pub struct DivergenceEvent {
    pub kind:         DivergenceKind,
    pub source:       DivergenceSource,
    /// Whether this is a new confirmation or a continuation of an active condition.
    pub emission:     DivergenceEmissionKind,

    /// Timestamp of the current bar (for New: confirmation bar; for Continuation: current bar).
    pub curr_ts_ms:   i64,
    /// Price anchored at the confirmation pivot (does not move on continuations).
    pub curr_price:   f64,
    /// Secondary value at the current bar (updates each bar for continuations).
    pub curr_sec_val: f64,

    pub prev_ts_ms:   i64,
    pub prev_price:   f64,
    pub prev_sec_val: f64,
}

impl DivergenceEvent {
    pub fn is_new(&self) -> bool {
        matches!(self.emission, DivergenceEmissionKind::New)
    }

    pub fn is_continuation(&self) -> bool {
        matches!(self.emission, DivergenceEmissionKind::Continuation)
    }

    /// Canonical string key like "bear_div_cvd" / "bull_div_oi"
    pub fn kind_label(&self) -> String {
        format!("{}_div_{}", self.kind.label(), self.source.label())
    }

    pub fn price_change(&self) -> f64 {
        self.curr_price - self.prev_price
    }

    pub fn sec_change(&self) -> f64 {
        self.curr_sec_val - self.prev_sec_val
    }

    pub fn magnitude_pct(&self) -> f64 {
        let p = if self.prev_price != 0.0 {
            (self.price_change() / self.prev_price.abs()) * 100.0
        } else { 0.0 };
        let s = if self.prev_sec_val != 0.0 {
            (self.sec_change() / self.prev_sec_val.abs()) * 100.0
        } else { 0.0 };
        (p - s).abs()
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Detector
// ─────────────────────────────────────────────────────────────────────────

pub struct DivergenceDetector {
    source: DivergenceSource,

    confirmed_highs: VecDeque<(i64, f64, f64)>,
    confirmed_lows:  VecDeque<(i64, f64, f64)>,

    last_bear_count: usize,
    last_bull_count: usize,

    /// Currently active bullish divergence condition.
    /// Some(_) means the condition structurally holds right now.
    /// None means no active condition or it was negated.
    active_bull: Option<DivergenceEvent>,
    /// Currently active bearish divergence condition.
    active_bear: Option<DivergenceEvent>,

    recent_events: VecDeque<DivergenceEvent>,

    max_track:          usize,
    max_recent_events:  usize,
}

impl DivergenceDetector {
    pub fn new(source: DivergenceSource) -> Self {
        Self::with_capacity(source, 10, 32)
    }

    pub fn with_capacity(
        source: DivergenceSource,
        max_track: usize,
        max_recent_events: usize,
    ) -> Self {
        Self {
            source,
            confirmed_highs:   VecDeque::with_capacity(max_track.max(2)),
            confirmed_lows:    VecDeque::with_capacity(max_track.max(2)),
            last_bear_count:   0,
            last_bull_count:   0,
            active_bull:       None,
            active_bear:       None,
            recent_events:     VecDeque::with_capacity(max_recent_events.max(1)),
            max_track:         max_track.max(2),
            max_recent_events: max_recent_events.max(1),
        }
    }

    pub fn source(&self) -> DivergenceSource { self.source }

    pub fn reset(&mut self) {
        self.confirmed_highs.clear();
        self.confirmed_lows.clear();
        self.last_bear_count = 0;
        self.last_bull_count = 0;
        self.active_bull = None;
        self.active_bear = None;
        self.recent_events.clear();
    }

    /// Feed a confirmed pivot.
    ///
    /// Returns `Some(event)` with `emission = New` if this pivot completes a
    /// divergence. Returns `None` if no new divergence formed.
    ///
    /// Call `tick()` every bar to get continuation emissions for active conditions.
    pub fn on_pivot(
        &mut self,
        ts_ms:    i64,
        price:    f64,
        is_high:  bool,
        sec_val:  f64,
    ) -> Option<DivergenceEvent> {
        if !sec_val.is_finite() || !price.is_finite() {
            return None;
        }

        if is_high {
            self.push_high(ts_ms, price, sec_val);
            // A new confirmed high may negate an active bear divergence
            self.maybe_negate_bear(price, sec_val);
            let evt = self.try_detect_bearish();
            if let Some(ref e) = evt {
                self.active_bear = Some(e.clone());
                self.record_recent(e.clone());
            }
            evt
        } else {
            self.push_low(ts_ms, price, sec_val);
            // A new confirmed low may negate an active bull divergence
            self.maybe_negate_bull(price, sec_val);
            let evt = self.try_detect_bullish();
            if let Some(ref e) = evt {
                self.active_bull = Some(e.clone());
                self.record_recent(e.clone());
            }
            evt
        }
    }

    /// Call once per bar with the current timestamp and secondary series value.
    ///
    /// Returns continuation events for every active divergence condition.
    /// This replaces the freshness-window approach — no time-based approximation needed.
    ///
    /// The returned events have `emission = Continuation`. `curr_sec_val` updates
    /// each bar so callers can track whether the condition is strengthening or weakening.
    /// `curr_price` stays anchored at the confirmation pivot price.
    pub fn tick(
        &mut self,
        ts_ms:   i64,
        sec_val: f64,
    ) -> Vec<DivergenceEvent> {
        let mut out = Vec::new();

        if let Some(ref base) = self.active_bull.clone() {
            let cont = DivergenceEvent {
                emission:     DivergenceEmissionKind::Continuation,
                curr_ts_ms:   ts_ms,
                curr_sec_val: sec_val,
                // price stays anchored at the confirmation pivot
                curr_price:   base.curr_price,
                kind:         base.kind,
                source:       base.source,
                prev_ts_ms:   base.prev_ts_ms,
                prev_price:   base.prev_price,
                prev_sec_val: base.prev_sec_val,
            };
            self.record_recent(cont.clone());
            out.push(cont);
        }

        if let Some(ref base) = self.active_bear.clone() {
            let cont = DivergenceEvent {
                emission:     DivergenceEmissionKind::Continuation,
                curr_ts_ms:   ts_ms,
                curr_sec_val: sec_val,
                curr_price:   base.curr_price,
                kind:         base.kind,
                source:       base.source,
                prev_ts_ms:   base.prev_ts_ms,
                prev_price:   base.prev_price,
                prev_sec_val: base.prev_sec_val,
            };
            self.record_recent(cont.clone());
            out.push(cont);
        }

        out
    }

    // ── Active state queries ────────────────────────────────────────────

    /// Returns the active bullish divergence event if the condition currently holds.
    pub fn active_bull(&self) -> Option<&DivergenceEvent> {
        self.active_bull.as_ref()
    }

    /// Returns the active bearish divergence event if the condition currently holds.
    pub fn active_bear(&self) -> Option<&DivergenceEvent> {
        self.active_bear.as_ref()
    }

    pub fn has_active_bull(&self) -> bool { self.active_bull.is_some() }
    pub fn has_active_bear(&self) -> bool { self.active_bear.is_some() }

    // ── Negation logic ──────────────────────────────────────────────────

    /// A new confirmed low negates an active bull divergence when both
    /// price AND secondary make a new lower low — the accumulation thesis is
    /// invalidated because order flow is confirming the move down.
    fn maybe_negate_bull(&mut self, new_price: f64, new_sec: f64) {
        if let Some(ref active) = self.active_bull {
            let price_lower = new_price < active.curr_price;
            let sec_lower   = new_sec   < active.curr_sec_val;
            if price_lower && sec_lower {
                self.active_bull = None;
            }
        }
    }

    /// A new confirmed high negates an active bear divergence when both
    /// price AND secondary make a new higher high — distribution thesis invalidated.
    fn maybe_negate_bear(&mut self, new_price: f64, new_sec: f64) {
        if let Some(ref active) = self.active_bear {
            let price_higher = new_price > active.curr_price;
            let sec_higher   = new_sec   > active.curr_sec_val;
            if price_higher && sec_higher {
                self.active_bear = None;
            }
        }
    }

    // ── Internals ───────────────────────────────────────────────────────

    fn push_high(&mut self, ts_ms: i64, price: f64, sec_val: f64) {
        self.confirmed_highs.push_back((ts_ms, price, sec_val));
        while self.confirmed_highs.len() > self.max_track {
            self.confirmed_highs.pop_front();
            self.last_bear_count = self.last_bear_count.saturating_sub(1);
        }
    }

    fn push_low(&mut self, ts_ms: i64, price: f64, sec_val: f64) {
        self.confirmed_lows.push_back((ts_ms, price, sec_val));
        while self.confirmed_lows.len() > self.max_track {
            self.confirmed_lows.pop_front();
            self.last_bull_count = self.last_bull_count.saturating_sub(1);
        }
    }

    fn try_detect_bearish(&mut self) -> Option<DivergenceEvent> {
        let n = self.confirmed_highs.len();
        if n < 2 || n <= self.last_bear_count {
            return None;
        }
        let (prev_ts, prev_price, prev_sec) = self.confirmed_highs[n - 2];
        let (curr_ts, curr_price, curr_sec) = self.confirmed_highs[n - 1];

        self.last_bear_count = n;

        if curr_price > prev_price && curr_sec < prev_sec {
            Some(DivergenceEvent {
                kind:         DivergenceKind::Bearish,
                source:       self.source,
                emission:     DivergenceEmissionKind::New,
                curr_ts_ms:   curr_ts,
                curr_price,
                curr_sec_val: curr_sec,
                prev_ts_ms:   prev_ts,
                prev_price,
                prev_sec_val: prev_sec,
            })
        } else {
            None
        }
    }

    fn try_detect_bullish(&mut self) -> Option<DivergenceEvent> {
        let n = self.confirmed_lows.len();
        if n < 2 || n <= self.last_bull_count {
            return None;
        }
        let (prev_ts, prev_price, prev_sec) = self.confirmed_lows[n - 2];
        let (curr_ts, curr_price, curr_sec) = self.confirmed_lows[n - 1];

        self.last_bull_count = n;

        if curr_price < prev_price && curr_sec > prev_sec {
            Some(DivergenceEvent {
                kind:         DivergenceKind::Bullish,
                source:       self.source,
                emission:     DivergenceEmissionKind::New,
                curr_ts_ms:   curr_ts,
                curr_price,
                curr_sec_val: curr_sec,
                prev_ts_ms:   prev_ts,
                prev_price,
                prev_sec_val: prev_sec,
            })
        } else {
            None
        }
    }

    fn record_recent(&mut self, evt: DivergenceEvent) {
        self.recent_events.push_back(evt);
        while self.recent_events.len() > self.max_recent_events {
            self.recent_events.pop_front();
        }
    }

    /// Speculative check against a tentative (unconfirmed) pivot.
    /// Does NOT advance the confirmed queue or update active state.
    pub fn on_tentative_pivot(
        &mut self,
        ts_ms:    i64,
        price:    f64,
        is_high:  bool,
        sec_val:  f64,
    ) -> Option<DivergenceEvent> {
        if !sec_val.is_finite() || !price.is_finite() {
            return None;
        }

        let event = if is_high {
            let n = self.confirmed_highs.len();
            if n < 1 { return None; }
            let (prev_ts, prev_price, prev_sec) = self.confirmed_highs[n - 1];
            if price > prev_price && sec_val < prev_sec {
                Some(DivergenceEvent {
                    kind:         DivergenceKind::Bearish,
                    source:       self.source,
                    emission:     DivergenceEmissionKind::New,
                    curr_ts_ms:   ts_ms,
                    curr_price:   price,
                    curr_sec_val: sec_val,
                    prev_ts_ms:   prev_ts,
                    prev_price,
                    prev_sec_val: prev_sec,
                })
            } else {
                None
            }
        } else {
            let n = self.confirmed_lows.len();
            if n < 1 { return None; }
            let (prev_ts, prev_price, prev_sec) = self.confirmed_lows[n - 1];
            if price < prev_price && sec_val > prev_sec {
                Some(DivergenceEvent {
                    kind:         DivergenceKind::Bullish,
                    source:       self.source,
                    emission:     DivergenceEmissionKind::New,
                    curr_ts_ms:   ts_ms,
                    curr_price:   price,
                    curr_sec_val: sec_val,
                    prev_ts_ms:   prev_ts,
                    prev_price,
                    prev_sec_val: prev_sec,
                })
            } else {
                None
            }
        };

        if let Some(ref evt) = event {
            self.record_recent(evt.clone());
        }
        event
    }

    // ── Legacy recent-event queries (kept for backward compat) ──────────

    /// Whether there is currently an active condition of the given kind.
    /// Prefer `has_active_bull()` / `has_active_bear()` over this.
    pub fn has_recent(
        &self,
        kind:      DivergenceKind,
        _now_ms:   i64,
        _fresh_ms: i64,
    ) -> bool {
        match kind {
            DivergenceKind::Bullish => self.has_active_bull(),
            DivergenceKind::Bearish => self.has_active_bear(),
        }
    }

    pub fn recent_of_kind(
        &self,
        kind: DivergenceKind,
    ) -> impl Iterator<Item = &DivergenceEvent> {
        self.recent_events.iter().rev().filter(move |e| e.kind == kind)
    }

    pub fn latest(&self) -> Option<&DivergenceEvent> {
        self.recent_events.back()
    }

    pub fn pivot_counts(&self) -> (usize, usize) {
        (self.confirmed_highs.len(), self.confirmed_lows.len())
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn det() -> DivergenceDetector {
        DivergenceDetector::new(DivergenceSource::Cvd)
    }

    #[test]
    fn no_event_before_two_highs() {
        let mut d = det();
        assert!(d.on_pivot(1000, 100.0, true, 10.0).is_none());
        assert!(d.on_pivot(2000, 95.0, false, 5.0).is_none());
    }

    #[test]
    fn bearish_divergence_fires_as_new() {
        let mut d = det();
        d.on_pivot(1000, 100.0, true, 10.0);
        d.on_pivot(1500, 90.0, false, 4.0);
        let evt = d.on_pivot(2000, 105.0, true, 8.0).expect("should fire");
        assert_eq!(evt.kind, DivergenceKind::Bearish);
        assert_eq!(evt.emission, DivergenceEmissionKind::New);
        assert_eq!(evt.curr_price, 105.0);
        assert_eq!(evt.prev_price, 100.0);
        assert_eq!(evt.kind_label(), "bear_div_cvd");
    }

    #[test]
    fn bullish_divergence_fires_as_new() {
        let mut d = det();
        d.on_pivot(1000, 90.0, false, 5.0);
        d.on_pivot(1500, 100.0, true, 8.0);
        let evt = d.on_pivot(2000, 85.0, false, 7.0).expect("should fire");
        assert_eq!(evt.kind, DivergenceKind::Bullish);
        assert_eq!(evt.emission, DivergenceEmissionKind::New);
        assert_eq!(evt.kind_label(), "bull_div_cvd");
    }

    #[test]
    fn tick_produces_continuations_while_active() {
        let mut d = det();
        d.on_pivot(1000, 90.0, false, 5.0);
        d.on_pivot(1500, 100.0, true, 8.0);
        d.on_pivot(2000, 85.0, false, 7.0); // bull div confirmed

        assert!(d.has_active_bull());

        let conts = d.tick(2100, 7.5);
        assert_eq!(conts.len(), 1);
        assert_eq!(conts[0].emission, DivergenceEmissionKind::Continuation);
        assert_eq!(conts[0].kind, DivergenceKind::Bullish);
        // curr_price stays anchored at confirmation pivot
        assert_eq!(conts[0].curr_price, 85.0);
        // curr_sec_val updates each bar
        assert_eq!(conts[0].curr_sec_val, 7.5);
    }

    #[test]
    fn tick_produces_no_continuations_when_inactive() {
        let mut d = det();
        let conts = d.tick(1000, 5.0);
        assert!(conts.is_empty());
    }

    #[test]
    fn bull_div_negated_when_price_and_sec_both_make_lower_low() {
        let mut d = det();
        d.on_pivot(1000, 90.0, false, 5.0);
        d.on_pivot(1500, 100.0, true, 8.0);
        d.on_pivot(2000, 85.0, false, 7.0); // bull div confirmed

        assert!(d.has_active_bull());

        // New low: price lower AND secondary also lower → negates bull div
        d.on_pivot(3000, 80.0, false, 4.0);
        assert!(!d.has_active_bull());
    }

    #[test]
    fn bull_div_survives_when_price_lower_but_sec_higher() {
        let mut d = det();
        d.on_pivot(1000, 90.0, false, 5.0);
        d.on_pivot(1500, 100.0, true, 8.0);
        d.on_pivot(2000, 85.0, false, 7.0); // bull div confirmed

        // New low: price lower but secondary HIGHER → new divergence, old still valid concept
        // (actually this forms a new bull div, but old one is not negated by sec being higher)
        d.on_pivot(3000, 82.0, false, 9.0);
        // secondary went higher, so negation condition (sec_lower) is false
        // old active_bull was replaced by new bull div event
        assert!(d.has_active_bull());
    }

    #[test]
    fn bear_div_negated_when_price_and_sec_both_make_higher_high() {
        let mut d = det();
        d.on_pivot(1000, 100.0, true, 10.0);
        d.on_pivot(1500, 90.0, false, 4.0);
        d.on_pivot(2000, 105.0, true, 8.0); // bear div confirmed

        assert!(d.has_active_bear());

        // New high: price higher AND secondary also higher → negates bear div
        d.on_pivot(3000, 110.0, true, 12.0);
        assert!(!d.has_active_bear());
    }

    #[test]
    fn bear_div_survives_when_sec_lower_on_new_high() {
        let mut d = det();
        d.on_pivot(1000, 100.0, true, 10.0);
        d.on_pivot(1500, 90.0, false, 4.0);
        d.on_pivot(2000, 105.0, true, 8.0); // bear div confirmed

        // New high: price higher but secondary LOWER → new bear div, not negated
        d.on_pivot(3000, 108.0, true, 6.0);
        assert!(d.has_active_bear());
    }

    #[test]
    fn has_recent_delegates_to_active_state() {
        let mut d = det();
        d.on_pivot(1000, 90.0, false, 5.0);
        d.on_pivot(1500, 100.0, true, 8.0);
        d.on_pivot(2000, 85.0, false, 7.0);

        // has_recent now just checks active state, ignoring time args
        assert!(d.has_recent(DivergenceKind::Bullish, 99999, 1));
        assert!(!d.has_recent(DivergenceKind::Bearish, 99999, 1));

        // Negate it
        d.on_pivot(3000, 80.0, false, 4.0);
        assert!(!d.has_recent(DivergenceKind::Bullish, 99999, 1));
    }

    #[test]
    fn no_event_when_both_move_same_direction() {
        let mut d = det();
        d.on_pivot(1000, 100.0, true, 10.0);
        assert!(d.on_pivot(2000, 105.0, true, 12.0).is_none());
        assert!(!d.has_active_bear());
    }

    #[test]
    fn non_finite_values_rejected() {
        let mut d = det();
        assert!(d.on_pivot(1000, f64::NAN, true, 10.0).is_none());
        assert!(d.on_pivot(1000, 100.0, true, f64::INFINITY).is_none());
        assert_eq!(d.pivot_counts(), (0, 0));
    }

    #[test]
    fn reset_clears_active_state() {
        let mut d = det();
        d.on_pivot(1000, 90.0, false, 5.0);
        d.on_pivot(1500, 100.0, true, 8.0);
        d.on_pivot(2000, 85.0, false, 7.0);
        assert!(d.has_active_bull());

        d.reset();
        assert!(!d.has_active_bull());
        assert!(!d.has_active_bear());
        assert!(d.latest().is_none());
        assert_eq!(d.pivot_counts(), (0, 0));
    }

    #[test]
    fn active_bull_exposes_confirmation_event() {
        let mut d = det();
        d.on_pivot(1000, 90.0, false, 5.0);
        d.on_pivot(1500, 100.0, true, 8.0);
        d.on_pivot(2000, 85.0, false, 7.0);

        let active = d.active_bull().expect("should be active");
        assert_eq!(active.curr_price, 85.0);
        assert_eq!(active.prev_price, 90.0);
        assert_eq!(active.curr_sec_val, 7.0);
        assert_eq!(active.prev_sec_val, 5.0);
    }

    #[test]
    fn max_track_bounds_memory() {
        let mut d = DivergenceDetector::with_capacity(DivergenceSource::OpenInterest, 3, 8);
        for i in 0..10 {
            d.on_pivot(i * 1000, 100.0 + i as f64, true, 10.0 - i as f64);
        }
        let (highs, _) = d.pivot_counts();
        assert_eq!(highs, 3);
    }

    #[test]
    fn tentative_pivot_does_not_update_active_state() {
        let mut d = det();
        d.on_pivot(1000, 100.0, true, 10.0);

        let evt = d.on_tentative_pivot(2000, 105.0, true, 8.0).expect("should fire");
        assert_eq!(evt.kind, DivergenceKind::Bearish);

        // active_bear should NOT be set — tentative pivots don't change active state
        assert!(!d.has_active_bear());
        assert_eq!(d.pivot_counts(), (1, 0));
    }

    #[test]
    fn third_pivot_replaces_active_event() {
        let mut d = det();
        d.on_pivot(1000, 100.0, true, 10.0);
        d.on_pivot(1500, 90.0, false, 4.0);
        d.on_pivot(2000, 105.0, true, 8.0); // bear div #1

        let first_active = d.active_bear().unwrap().curr_price;
        assert_eq!(first_active, 105.0);

        // Another higher high with lower secondary → new bear div replaces active
        d.on_pivot(2500, 95.0, false, 3.0);
        d.on_pivot(3000, 108.0, true, 6.0);

        let second_active = d.active_bear().unwrap().curr_price;
        assert_eq!(second_active, 108.0);
    }
}

#[allow(dead_code)]
impl DivergenceSource {
    pub const Oi: Self = Self::OpenInterest;
}
