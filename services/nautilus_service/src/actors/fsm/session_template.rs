//! 5-minute Session Template FSM.
//!
//! Aggregates ParsedTicks into:
//!  - Wall-clock 5-min and 10-min ACR (mirrors `TimeACR` in
//!    `shared/strategy_core/src/strategies/cctr.rs:46-84` but lives in the
//!    actor process so the strategy can read finished snapshots instead of
//!    re-bucketing the same ticks).
//!  - Session open / high / low for a configurable session window (default
//!    24h UTC).
//!
//! Emits a `SessionTemplateResult` on every 5-min bucket boundary and on
//! session rollover. The actor publishes this as a `SessionSnapshot`
//! custom-data event on the NT message bus.

use std::collections::VecDeque;

/// Result emitted by the FSM each time the 5-min wall-clock bucket rolls
/// or the session window rolls. One snapshot per event.
#[derive(Debug, Clone)]
pub struct SessionTemplateResult {
    pub ts_ns: i64,
    pub acr_5m: f64,
    pub acr_10m: f64,
    pub session_open: f64,
    pub session_high: f64,
    pub session_low: f64,
    pub session_start_ms: i64,
    pub session_length_ms: i64,
}

/// Rolling per-bucket Average Candle Range (range = high - low) tracker.
/// Identical math to `strategy_core::strategies::cctr::TimeACR`.
#[derive(Debug, Clone)]
struct BucketAcr {
    bucket_ns: i64,
    period: usize,
    current_bucket: i64,
    bucket_high: f64,
    bucket_low: f64,
    ranges: VecDeque<f64>,
    started: bool,
}

impl BucketAcr {
    fn new(bucket_minutes: i64, period: usize) -> Self {
        Self {
            bucket_ns: bucket_minutes * 60_000 * 1_000_000,
            period,
            current_bucket: 0,
            bucket_high: 0.0,
            bucket_low: f64::MAX,
            ranges: VecDeque::with_capacity(period + 1),
            started: false,
        }
    }

    /// Returns the current ACR after observing the trade. When a new bucket
    /// opens, the previous bucket's range is rolled into the rolling window.
    fn update(&mut self, ts_ns: i64, price: f64) -> f64 {
        let bucket = (ts_ns / self.bucket_ns) * self.bucket_ns;
        if !self.started {
            self.current_bucket = bucket;
            self.bucket_high = price;
            self.bucket_low = price;
            self.started = true;
            return 0.0;
        }
        if bucket != self.current_bucket {
            let r = self.bucket_high - self.bucket_low;
            if r > 0.0 && r.is_finite() {
                self.ranges.push_back(r);
                if self.ranges.len() > self.period {
                    self.ranges.pop_front();
                }
            }
            self.current_bucket = bucket;
            self.bucket_high = price;
            self.bucket_low = price;
        } else {
            self.bucket_high = self.bucket_high.max(price);
            self.bucket_low = self.bucket_low.min(price);
        }
        if self.ranges.is_empty() {
            0.0
        } else {
            self.ranges.iter().sum::<f64>() / self.ranges.len() as f64
        }
    }
}

/// FSM owning two ACR trackers (5m + 10m) and a rolling session window.
/// Default session length is 24h UTC; configurable via `new`.
pub struct SessionTemplateFsm {
    acr_5m: BucketAcr,
    acr_10m: BucketAcr,
    session_length_ms: i64,
    /// Emission cadence (ns) — emits on every cadence-bucket rollover and
    /// on session rollover. Default 5 min matches the 5-min ACR bucket.
    emit_cadence_ns: i64,
    last_emit_bucket: i64,
    session_start_ms: i64,
    session_open: f64,
    session_high: f64,
    session_low: f64,
    initialized: bool,
}

impl SessionTemplateFsm {
    pub fn new(session_length_ms: i64, acr_period: usize) -> Self {
        Self {
            acr_5m: BucketAcr::new(5, acr_period),
            acr_10m: BucketAcr::new(10, acr_period),
            session_length_ms: session_length_ms.max(60_000),
            emit_cadence_ns: 5 * 60_000 * 1_000_000,
            last_emit_bucket: 0,
            session_start_ms: 0,
            session_open: 0.0,
            session_high: f64::NEG_INFINITY,
            session_low: f64::INFINITY,
            initialized: false,
        }
    }

    /// Returns at most one snapshot per call. Snapshots fire when the
    /// 5-min emission bucket rolls, when the session rolls, and on the
    /// first tick (so consumers see initial state immediately).
    pub fn process_tick(&mut self, ts_ns: i64, price: f64) -> Option<SessionTemplateResult> {
        let ts_ms = ts_ns / 1_000_000;
        let session_bucket_ms = (ts_ms / self.session_length_ms) * self.session_length_ms;
        let emit_bucket = (ts_ns / self.emit_cadence_ns) * self.emit_cadence_ns;

        // ACR trackers run on every tick regardless of emission.
        let acr_5m = self.acr_5m.update(ts_ns, price);
        let acr_10m = self.acr_10m.update(ts_ns, price);

        let mut session_rolled = false;
        if !self.initialized {
            self.session_start_ms = session_bucket_ms;
            self.session_open = price;
            self.session_high = price;
            self.session_low = price;
            self.initialized = true;
            session_rolled = true;
        } else if session_bucket_ms != self.session_start_ms {
            // Session rolled — reset open/high/low to the first tick of
            // the new window. ACR keeps rolling across sessions.
            self.session_start_ms = session_bucket_ms;
            self.session_open = price;
            self.session_high = price;
            self.session_low = price;
            session_rolled = true;
        } else {
            if price > self.session_high {
                self.session_high = price;
            }
            if price < self.session_low {
                self.session_low = price;
            }
        }

        if session_rolled || emit_bucket != self.last_emit_bucket {
            self.last_emit_bucket = emit_bucket;
            return Some(SessionTemplateResult {
                ts_ns,
                acr_5m,
                acr_10m,
                session_open: self.session_open,
                session_high: self.session_high,
                session_low: self.session_low,
                session_start_ms: self.session_start_ms,
                session_length_ms: self.session_length_ms,
            });
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000_000_000;

    #[test]
    fn emits_on_first_tick_and_each_5min_bucket() {
        let mut fsm = SessionTemplateFsm::new(24 * 60 * 60_000, 14);
        // First tick at t=0 — should emit (initialization).
        let s0 = fsm.process_tick(0, 100.0).expect("init emission");
        assert_eq!(s0.session_open, 100.0);

        // Tick 1 min later — same 5-min bucket, no emission.
        assert!(fsm.process_tick(1 * MIN, 101.0).is_none());

        // Tick 6 min later — new 5-min bucket, expect emission.
        let s2 = fsm.process_tick(6 * MIN, 102.0).expect("5-min rollover emission");
        assert_eq!(s2.session_open, 100.0);
        assert_eq!(s2.session_high, 102.0);
    }

    #[test]
    fn session_rollover_resets_open_high_low() {
        let session_len = 24 * 60 * 60_000;
        let mut fsm = SessionTemplateFsm::new(session_len, 14);
        // First session.
        fsm.process_tick(60 * MIN, 100.0);
        fsm.process_tick(2 * 60 * MIN, 110.0);
        // Cross session boundary (24h later).
        let ts = 25 * 60 * MIN; // 25 hours
        let snap = fsm.process_tick(ts, 95.0).expect("session rollover emits");
        assert_eq!(snap.session_open, 95.0);
        assert_eq!(snap.session_high, 95.0);
        assert_eq!(snap.session_low, 95.0);
    }

    #[test]
    fn acr_rolls_correctly_over_buckets() {
        let mut acr = BucketAcr::new(5, 3);
        // Bucket 0: 0..5 min. Range will be 10.0
        acr.update(0, 100.0);
        acr.update(1 * MIN, 110.0);
        acr.update(4 * MIN, 100.0);
        // Bucket 1: 5..10 min. Range will be 5.0
        acr.update(5 * MIN, 100.0);
        let mid = acr.update(9 * MIN, 105.0);
        // After bucket 1 update, only one full bucket (bucket 0) is in
        // the rolling window with range 10.0.
        assert!((mid - 10.0).abs() < 1e-9, "ACR after partial window = {mid}");
        // Bucket 2: 10..15 min — closes bucket 1 (range 5.0) into the window.
        acr.update(10 * MIN, 100.0);
        let after = acr.update(14 * MIN, 100.5);
        // Now the window holds [10.0, 5.0], avg = 7.5.
        assert!((after - 7.5).abs() < 1e-9, "ACR after closing bucket 1 = {after}");
    }
}
