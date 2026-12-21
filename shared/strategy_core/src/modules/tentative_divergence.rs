// shared/strategy_core/src/modules/tentative_divergence.rs
//
// Tentative Divergence Detection — early divergence signals.
//
// ARCHITECTURE
// ------------
// Compares the latest TENTATIVE (unconfirmed) zigzag pivot against the
// last CONFIRMED same-direction pivot. This fires earlier than the
// standard DivergenceDetector which waits for TWO confirmed pivots.
//
// Trade-off: tentative pivots are unstable — they move or disappear as
// new bars arrive. Signals from this detector are inherently speculative
// and should be weighted lower than confirmed divergence signals, or
// used only as a pre-filter / early warning.
//
// API
// ---
//   detector.on_confirmed_pivot(ts, price, is_high, sec_val)
//       → stores the pivot in the confirmed queue (same as DivergenceDetector.on_pivot)
//       → returns None (confirmed-vs-confirmed is handled by the standard detector)
//
//   detector.on_tentative_pivot(ts, price, is_high, sec_val)
//       → compares against the last CONFIRMED same-direction pivot
//       → returns Some(TentativeDivergenceEvent) if divergence detected
//       → does NOT advance the confirmed queue
//
// DEDUP
// -----
// Tentative pivots change every bar. Without dedup, this detector would
// fire on every single bar while a tentative divergence holds. We track:
//   - last_tentative_high_ts / last_tentative_low_ts: the tentative pivot
//     that last triggered an event. Only fire again when the tentative
//     pivot's timestamp changes (meaning zigzag moved to a new bar).
//   - confirmed queue length at time of last fire: if a new confirmed
//     pivot arrives, reset dedup so the tentative can be re-checked
//     against the updated reference.
//
// USAGE
// -----
//   pub struct MyStrategy {
//       zz_token:        Token<Vec<PivotEmission>>,
//       cvd_token:       Token<f64>,
//       tent_detector:   TentativeDivergenceDetector,
//   }
//
//   // in update():
//   for pv in ctx.get_pivots(state.zz_token) {
//       let sec = sample_series_at(ctx, state.cvd_token, pv.ts_ms);
//       let is_confirmed = pv.pivot_kind == "high" || pv.pivot_kind == "low";
//       if is_confirmed {
//           state.tent_detector.on_confirmed_pivot(pv.ts_ms, pv.price, pv.is_high, sec);
//       } else {
//           if let Some(evt) = state.tent_detector.on_tentative_pivot(pv.ts_ms, pv.price, pv.is_high, sec) {
//               // early warning: tentative divergence detected
//           }
//       }
//   }

use std::collections::VecDeque;
use super::divergence::{DivergenceKind, DivergenceSource};

// ─────────────────────────────────────────────────────────────────────────
// Public types
// ─────────────────────────────────────────────────────────────────────────

/// A divergence event where the CURRENT pivot is tentative (unconfirmed)
/// and the PREVIOUS pivot is the last confirmed same-direction pivot.
///
/// Marked separately from `DivergenceEvent` so callers can distinguish
/// tentative signals from confirmed ones at the type level.
#[derive(Clone, Debug)]
pub struct TentativeDivergenceEvent {
    pub kind:         DivergenceKind,
    pub source:       DivergenceSource,

    /// The tentative (unconfirmed) pivot that completed the divergence.
    pub tentative_ts_ms:   i64,
    pub tentative_price:   f64,
    pub tentative_sec_val: f64,

    /// The confirmed pivot it was compared against.
    pub confirmed_ts_ms:   i64,
    pub confirmed_price:   f64,
    pub confirmed_sec_val: f64,
}

impl TentativeDivergenceEvent {
    /// Canonical label like "tent_bear_div_cvd" / "tent_bull_div_oi".
    pub fn kind_label(&self) -> String {
        format!("tent_{}_div_{}", self.kind.label(), self.source.label())
    }

    pub fn price_change(&self) -> f64 {
        self.tentative_price - self.confirmed_price
    }

    pub fn sec_change(&self) -> f64 {
        self.tentative_sec_val - self.confirmed_sec_val
    }

    /// Magnitude metric — same formula as DivergenceEvent.
    pub fn magnitude_pct(&self) -> f64 {
        let p = if self.confirmed_price != 0.0 {
            (self.price_change() / self.confirmed_price.abs()) * 100.0
        } else { 0.0 };
        let s = if self.confirmed_sec_val != 0.0 {
            (self.sec_change() / self.confirmed_sec_val.abs()) * 100.0
        } else { 0.0 };
        (p - s).abs()
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Detector
// ─────────────────────────────────────────────────────────────────────────

/// Stateful detector that compares tentative pivots against confirmed pivots.
///
/// Feed confirmed pivots via `on_confirmed_pivot` to build the reference
/// queue, then check tentative pivots via `on_tentative_pivot`.
pub struct TentativeDivergenceDetector {
    source: DivergenceSource,

    // Confirmed pivot queues: (ts_ms, price, sec_val)
    confirmed_highs: VecDeque<(i64, f64, f64)>,
    confirmed_lows:  VecDeque<(i64, f64, f64)>,

    // Dedup state for tentative signals.
    // Only re-fire when the tentative pivot's ts changes or when a new
    // confirmed pivot arrives (changing the reference).
    last_tent_bear_ts: i64,
    last_tent_bull_ts: i64,
    last_bear_ref_count: usize, // confirmed_highs.len() when last bear fired
    last_bull_ref_count: usize, // confirmed_lows.len() when last bull fired

    // Recent events ring for freshness queries.
    recent_events: VecDeque<TentativeDivergenceEvent>,

    max_track: usize,
    max_recent: usize,
}

impl TentativeDivergenceDetector {
    pub fn new(source: DivergenceSource) -> Self {
        Self::with_capacity(source, 10, 32)
    }

    pub fn with_capacity(source: DivergenceSource, max_track: usize, max_recent: usize) -> Self {
        Self {
            source,
            confirmed_highs: VecDeque::with_capacity(max_track.max(2)),
            confirmed_lows:  VecDeque::with_capacity(max_track.max(2)),
            last_tent_bear_ts: 0,
            last_tent_bull_ts: 0,
            last_bear_ref_count: 0,
            last_bull_ref_count: 0,
            recent_events: VecDeque::with_capacity(max_recent.max(1)),
            max_track: max_track.max(2),
            max_recent: max_recent.max(1),
        }
    }

    pub fn source(&self) -> DivergenceSource {
        self.source
    }

    pub fn reset(&mut self) {
        self.confirmed_highs.clear();
        self.confirmed_lows.clear();
        self.last_tent_bear_ts = 0;
        self.last_tent_bull_ts = 0;
        self.last_bear_ref_count = 0;
        self.last_bull_ref_count = 0;
        self.recent_events.clear();
    }

    /// Feed a CONFIRMED pivot into the reference queue.
    ///
    /// This builds the baseline that tentative pivots are compared against.
    /// Does not return events — confirmed-vs-confirmed detection is
    /// handled by the standard `DivergenceDetector`.
    pub fn on_confirmed_pivot(
        &mut self,
        ts_ms:   i64,
        price:   f64,
        is_high: bool,
        sec_val: f64,
    ) {
        if !sec_val.is_finite() || !price.is_finite() {
            return;
        }

        if is_high {
            self.confirmed_highs.push_back((ts_ms, price, sec_val));
            while self.confirmed_highs.len() > self.max_track {
                self.confirmed_highs.pop_front();
            }
        } else {
            self.confirmed_lows.push_back((ts_ms, price, sec_val));
            while self.confirmed_lows.len() > self.max_track {
                self.confirmed_lows.pop_front();
            }
        }
    }

    /// Check a TENTATIVE pivot against the last confirmed same-direction pivot.
    ///
    /// Returns `Some(event)` if:
    ///   - There is at least one confirmed pivot of the same direction
    ///   - The tentative pivot forms a classical divergence against it
    ///   - Dedup allows firing (tentative ts changed or reference changed)
    ///
    /// The confirmed queue is never modified.
    pub fn on_tentative_pivot(
        &mut self,
        ts_ms:   i64,
        price:   f64,
        is_high: bool,
        sec_val: f64,
    ) -> Option<TentativeDivergenceEvent> {
        if !sec_val.is_finite() || !price.is_finite() {
            return None;
        }

        if is_high {
            self.try_tentative_bearish(ts_ms, price, sec_val)
        } else {
            self.try_tentative_bullish(ts_ms, price, sec_val)
        }
    }

    // ── internals ─────────────────────────────────────────────────────

    fn try_tentative_bearish(
        &mut self,
        tent_ts: i64,
        tent_price: f64,
        tent_sec: f64,
    ) -> Option<TentativeDivergenceEvent> {
        let n = self.confirmed_highs.len();
        if n == 0 {
            return None;
        }
        let (conf_ts, conf_price, conf_sec) = self.confirmed_highs[n - 1];

        // Classical bearish: tentative higher high, secondary lower high
        if tent_price <= conf_price || tent_sec >= conf_sec {
            return None;
        }

        // Dedup: only fire if tentative ts changed or reference queue grew
        let ref_changed = n != self.last_bear_ref_count;
        let tent_changed = tent_ts != self.last_tent_bear_ts;
        if !ref_changed && !tent_changed {
            return None;
        }

        self.last_tent_bear_ts = tent_ts;
        self.last_bear_ref_count = n;

        let evt = TentativeDivergenceEvent {
            kind: DivergenceKind::Bearish,
            source: self.source,
            tentative_ts_ms: tent_ts,
            tentative_price: tent_price,
            tentative_sec_val: tent_sec,
            confirmed_ts_ms: conf_ts,
            confirmed_price: conf_price,
            confirmed_sec_val: conf_sec,
        };
        self.record_recent(evt.clone());
        Some(evt)
    }

    fn try_tentative_bullish(
        &mut self,
        tent_ts: i64,
        tent_price: f64,
        tent_sec: f64,
    ) -> Option<TentativeDivergenceEvent> {
        let n = self.confirmed_lows.len();
        if n == 0 {
            return None;
        }
        let (conf_ts, conf_price, conf_sec) = self.confirmed_lows[n - 1];

        // Classical bullish: tentative lower low, secondary higher low
        if tent_price >= conf_price || tent_sec <= conf_sec {
            return None;
        }

        // Dedup
        let ref_changed = n != self.last_bull_ref_count;
        let tent_changed = tent_ts != self.last_tent_bull_ts;
        if !ref_changed && !tent_changed {
            return None;
        }

        self.last_tent_bull_ts = tent_ts;
        self.last_bull_ref_count = n;

        let evt = TentativeDivergenceEvent {
            kind: DivergenceKind::Bullish,
            source: self.source,
            tentative_ts_ms: tent_ts,
            tentative_price: tent_price,
            tentative_sec_val: tent_sec,
            confirmed_ts_ms: conf_ts,
            confirmed_price: conf_price,
            confirmed_sec_val: conf_sec,
        };
        self.record_recent(evt.clone());
        Some(evt)
    }

    fn record_recent(&mut self, evt: TentativeDivergenceEvent) {
        self.recent_events.push_back(evt);
        while self.recent_events.len() > self.max_recent {
            self.recent_events.pop_front();
        }
    }

    // ── queries ───────────────────────────────────────────────────────

    /// Is there a tentative divergence of the given kind within `fresh_ms` of `now_ms`?
    pub fn has_recent(
        &self,
        kind:     DivergenceKind,
        now_ms:   i64,
        fresh_ms: i64,
    ) -> bool {
        self.recent_events
            .iter()
            .rev()
            .any(|e| e.kind == kind && (now_ms - e.tentative_ts_ms).abs() < fresh_ms)
    }

    /// Iterate recent events of a given kind, newest first.
    pub fn recent_of_kind(
        &self,
        kind: DivergenceKind,
    ) -> impl Iterator<Item = &TentativeDivergenceEvent> {
        self.recent_events.iter().rev().filter(move |e| e.kind == kind)
    }

    /// Most recent event of any kind.
    pub fn latest(&self) -> Option<&TentativeDivergenceEvent> {
        self.recent_events.back()
    }

    /// Number of confirmed pivots tracked per side.
    pub fn confirmed_counts(&self) -> (usize, usize) {
        (self.confirmed_highs.len(), self.confirmed_lows.len())
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn det() -> TentativeDivergenceDetector {
        TentativeDivergenceDetector::new(DivergenceSource::Cvd)
    }

    #[test]
    fn no_event_without_confirmed() {
        let mut d = det();
        // tentative with no confirmed reference → None
        assert!(d.on_tentative_pivot(1000, 100.0, true, 10.0).is_none());
        assert!(d.on_tentative_pivot(1000, 90.0, false, 5.0).is_none());
    }

    #[test]
    fn bearish_tentative_fires() {
        let mut d = det();
        d.on_confirmed_pivot(1000, 100.0, true, 10.0);
        // tentative higher high + lower secondary → bearish
        let evt = d.on_tentative_pivot(2000, 105.0, true, 8.0).expect("should fire");
        assert_eq!(evt.kind, DivergenceKind::Bearish);
        assert_eq!(evt.tentative_price, 105.0);
        assert_eq!(evt.confirmed_price, 100.0);
        assert_eq!(evt.tentative_sec_val, 8.0);
        assert_eq!(evt.confirmed_sec_val, 10.0);
        assert_eq!(evt.kind_label(), "tent_bear_div_cvd");
    }

    #[test]
    fn bullish_tentative_fires() {
        let mut d = det();
        d.on_confirmed_pivot(1000, 90.0, false, 5.0);
        // tentative lower low + higher secondary → bullish
        let evt = d.on_tentative_pivot(2000, 85.0, false, 7.0).expect("should fire");
        assert_eq!(evt.kind, DivergenceKind::Bullish);
        assert_eq!(evt.tentative_price, 85.0);
        assert_eq!(evt.confirmed_price, 90.0);
        assert_eq!(evt.kind_label(), "tent_bull_div_cvd");
    }

    #[test]
    fn no_fire_same_direction_both_higher() {
        let mut d = det();
        d.on_confirmed_pivot(1000, 100.0, true, 10.0);
        // both price and secondary higher → no divergence
        assert!(d.on_tentative_pivot(2000, 105.0, true, 12.0).is_none());
    }

    #[test]
    fn dedup_same_tentative_ts() {
        let mut d = det();
        d.on_confirmed_pivot(1000, 100.0, true, 10.0);
        let first = d.on_tentative_pivot(2000, 105.0, true, 8.0);
        assert!(first.is_some());
        // Same tentative ts → dedup suppresses
        assert!(d.on_tentative_pivot(2000, 106.0, true, 7.0).is_none());
    }

    #[test]
    fn fires_again_when_tentative_ts_changes() {
        let mut d = det();
        d.on_confirmed_pivot(1000, 100.0, true, 10.0);
        assert!(d.on_tentative_pivot(2000, 105.0, true, 8.0).is_some());
        // New tentative ts → fires again
        assert!(d.on_tentative_pivot(3000, 107.0, true, 7.0).is_some());
    }

    #[test]
    fn fires_again_when_new_confirmed_arrives() {
        let mut d = det();
        d.on_confirmed_pivot(1000, 100.0, true, 10.0);
        assert!(d.on_tentative_pivot(2000, 105.0, true, 8.0).is_some());
        // Same tentative ts, suppressed
        assert!(d.on_tentative_pivot(2000, 105.0, true, 8.0).is_none());
        // New confirmed pivot changes the reference
        d.on_confirmed_pivot(2500, 103.0, true, 9.0);
        // Same tentative ts but reference changed → fires again
        let evt = d.on_tentative_pivot(2000, 105.0, true, 8.0).expect("ref changed");
        assert_eq!(evt.confirmed_price, 103.0);
    }

    #[test]
    fn confirmed_does_not_return_events() {
        let mut d = det();
        d.on_confirmed_pivot(1000, 100.0, true, 10.0);
        d.on_confirmed_pivot(2000, 105.0, true, 8.0);
        // No events from on_confirmed_pivot (that's the standard detector's job)
        assert!(d.latest().is_none());
    }

    #[test]
    fn confirmed_queue_does_not_grow_past_capacity() {
        let mut d = TentativeDivergenceDetector::with_capacity(DivergenceSource::Cvd, 3, 8);
        for i in 0..10 {
            d.on_confirmed_pivot(i * 1000, 100.0 + i as f64, true, 10.0);
        }
        assert_eq!(d.confirmed_counts().0, 3);
    }

    #[test]
    fn has_recent_works() {
        let mut d = det();
        d.on_confirmed_pivot(1000, 100.0, true, 10.0);
        d.on_tentative_pivot(2000, 105.0, true, 8.0);
        assert!(d.has_recent(DivergenceKind::Bearish, 2100, 500));
        assert!(!d.has_recent(DivergenceKind::Bearish, 5000, 500));
        assert!(!d.has_recent(DivergenceKind::Bullish, 2100, 500));
    }

    #[test]
    fn non_finite_rejected() {
        let mut d = det();
        d.on_confirmed_pivot(1000, f64::NAN, true, 10.0);
        assert_eq!(d.confirmed_counts(), (0, 0));
        d.on_confirmed_pivot(1000, 100.0, true, f64::INFINITY);
        assert_eq!(d.confirmed_counts(), (0, 0));
        d.on_confirmed_pivot(1000, 100.0, true, 10.0);
        assert!(d.on_tentative_pivot(2000, f64::NAN, true, 8.0).is_none());
    }

    #[test]
    fn reset_clears_everything() {
        let mut d = det();
        d.on_confirmed_pivot(1000, 100.0, true, 10.0);
        d.on_tentative_pivot(2000, 105.0, true, 8.0);
        assert!(d.latest().is_some());
        d.reset();
        assert!(d.latest().is_none());
        assert_eq!(d.confirmed_counts(), (0, 0));
    }

    #[test]
    fn magnitude_calculation() {
        let mut d = det();
        d.on_confirmed_pivot(1000, 100.0, false, 5.0);
        let evt = d.on_tentative_pivot(2000, 85.0, false, 7.0).unwrap();
        // price: (85-100)/100 = -15%, sec: (7-5)/5 = +40%, gap = 55%
        assert!((evt.magnitude_pct() - 55.0).abs() < 0.1);
    }
}