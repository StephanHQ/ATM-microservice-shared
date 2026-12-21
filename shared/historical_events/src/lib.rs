use nautilus_core::UnixNanos;
use nautilus_model::identifiers::InstrumentId;
use nautilus_persistence_macros::custom_data;

/// Emitted once when a session closes, recording that session's POC price.
/// The strategy maintains an active list and invalidates inline via on_trade.
#[custom_data]
pub struct NakedPocEvent {
    pub instrument_id: InstrumentId,
    pub poc_price: f64,
    pub session_high: f64,
    pub session_low: f64,
    pub session_volume: f64,
    pub session_kind: String,
    pub ts_event: UnixNanos,
    pub ts_init: UnixNanos,
}

/// Emitted at the first tick of each session, recording the opening price.
/// The strategy invalidates when price returns to open.
#[custom_data]
pub struct UntouchedOpenEvent {
    pub instrument_id: InstrumentId,
    pub open_price: f64,
    pub session_kind: String,
    pub ts_event: UnixNanos,
    pub ts_init: UnixNanos,
}

/// Emitted when a previously active NakedPocEvent is first touched by a trade.
/// The strategy removes the matching entry from its active-levels list.
#[custom_data]
pub struct NakedPocInvalidatedEvent {
    pub instrument_id: InstrumentId,
    pub poc_price: f64,
    pub session_kind: String,
    /// ts_event of the original NakedPocEvent (= session_end_ns), used as a stable key.
    pub formed_ts: UnixNanos,
    pub ts_event: UnixNanos,
    pub ts_init: UnixNanos,
}

/// Emitted when a previously active UntouchedOpenEvent is first touched by a trade.
#[custom_data]
pub struct UntouchedOpenInvalidatedEvent {
    pub instrument_id: InstrumentId,
    pub open_price: f64,
    pub session_kind: String,
    /// ts_event of the original UntouchedOpenEvent (= session_start_ns).
    pub formed_ts: UnixNanos,
    pub ts_event: UnixNanos,
    pub ts_init: UnixNanos,
}

/// Emitted at session close, one event per TPO single-print price level
/// detected in that session. A single print is a price visited by trades
/// in **exactly one** time-bracket within the session (classic TPO
/// definition; bracket length is configurable, default 30 min).
///
/// "Naked" single print = one that hasn't been revisited yet. While
/// active, the event represents the nSP level the strategy treats as
/// confluence; invalidation is signalled via [`SinglePrintInvalidatedEvent`]
/// the first time a later trade touches the price (±price_tick).
#[custom_data]
pub struct SinglePrintEvent {
    pub instrument_id: InstrumentId,
    pub price: f64,
    /// Length of the time-bracket used for single-print detection (ms).
    pub bracket_ms: i64,
    pub session_kind: String,
    pub ts_event: UnixNanos,
    pub ts_init: UnixNanos,
}

/// Emitted when a previously active SinglePrintEvent is first touched by a trade.
#[custom_data]
pub struct SinglePrintInvalidatedEvent {
    pub instrument_id: InstrumentId,
    pub price: f64,
    pub session_kind: String,
    /// ts_event of the original SinglePrintEvent (= session_end_ns).
    pub formed_ts: UnixNanos,
    pub ts_event: UnixNanos,
    pub ts_init: UnixNanos,
}

/// Time-interval market profile snapshot (total / up / down volume by price level).
/// Replaces the ad-hoc Redis-only MarketProfileSnapshot for catalog persistence.
#[custom_data]
pub struct MarketProfileSnapshot {
    pub instrument_id: InstrumentId,
    pub interval_ms: i64,
    pub profile_type: String,
    pub poc: f64,
    pub vah: f64,
    pub val: f64,
    pub eq: f64,
    pub prices: Vec<f64>,
    pub volumes: Vec<f64>,
    pub ts_event: UnixNanos,
    pub ts_init: UnixNanos,
}

/// Completed-session daily Volume-Profile summary + context scorecard.
/// Emitted **once** at each DAILY session close, reusing the session's final
/// `MarketProfileFsm` state (poc/vah/val/eq) and single prints. The context
/// scorecard (`context_score` in −5..+5) is computed against the prior few
/// completed days — an end-of-day reading, not a live intraday score.
/// finplot reads this purely for display (VAH/VAL/POC rays + scorecard box).
#[custom_data]
pub struct DailyProfileEvent {
    pub instrument_id: InstrumentId,
    pub session_kind: String,
    pub poc: f64,
    pub vah: f64,
    pub val: f64,
    pub eq: f64,
    pub session_open: f64,
    pub session_close: f64,
    pub session_volume: f64,
    /// Single-print prices above the value area (above VAH).
    pub single_prints_above: Vec<f64>,
    /// Single-print prices below the value area (below VAL).
    pub single_prints_below: Vec<f64>,
    /// Profile shape classification: "D" | "P" | "b" | "B".
    pub profile_shape: String,
    /// Context bias score in −5..+5.
    pub context_score: i32,
    /// "Strong Bullish" … "Neutral/Balanced" … "Strong Bearish".
    pub context_label: String,
    /// "; "-joined human-readable reasons behind the score.
    pub context_reasons: String,
    pub ts_event: UnixNanos,
    pub ts_init: UnixNanos,
}

/// 8-hour funding rate snapshot stored at each payment timestamp
/// (00:00 / 08:00 / 16:00 UTC). mark_price is 0.0 when not available
/// from the API; FundingRateActor falls back to the last trade price in cache.
#[custom_data]
pub struct FundingRateEvent {
    pub instrument_id: InstrumentId,
    pub rate: f64,
    pub mark_price: f64,
    pub ts_event: UnixNanos,
    pub ts_init: UnixNanos,
}

/// Open interest as Bybit recorded it at `ts_event`, once every 5 minutes. Counts both
/// sides: in USD for inverse contracts, in coins for linear ones.
#[custom_data]
pub struct OpenInterestEvent {
    pub instrument_id: InstrumentId,
    pub open_interest: f64,
    pub ts_event: UnixNanos,
    pub ts_init: UnixNanos,
}

/// CVD/OBV/Delta snapshot emitted at each interval close by `CvdObvActor`.
/// `interval_ms` reflects the actor's configured bucket size. Persisted to
/// the parquet catalog so historical and live values share one source of
/// truth — produced by the same FSM in both modes.
#[custom_data]
pub struct CvdObvSnapshot {
    pub instrument_id: InstrumentId,
    pub interval_ms: i64,
    pub cvd: f64,
    pub obv: f64,
    pub delta: f64,
    pub buy_vol: f64,
    pub sell_vol: f64,
    pub ts_event: UnixNanos,
    pub ts_init: UnixNanos,
}

/// Confirmed pivot point emitted by a `PivotIndicator` (zigzag,
/// zigzag_range, …). One schema for the whole family — the `indicator`
/// field distinguishes streams, mirroring the Redis stream-key labelling.
#[custom_data]
pub struct ZigZagPivotEvent {
    pub instrument_id: InstrumentId,
    /// Indicator id ("zigzag", "zigzag_range", …)
    pub indicator: String,
    /// Pivot label set by the indicator (e.g. "HH", "LL", "").
    pub label: String,
    /// "high" / "low" / indicator-defined.
    pub pivot_kind: String,
    pub price: f64,
    pub is_high: bool,
    pub cum_volume: f64,
    pub ts_event: UnixNanos,
    pub ts_init: UnixNanos,
}

/// One liquidity sweep (SFP) of a range boundary — the SFP program's primary
/// research artifact.
///
/// **One row per POKE, not per trade.** Emitted for every bar whose high/low
/// traded beyond a boundary the engine already held, whether or not the strategy
/// took the trade. That is the point: the pre-Phase-2 code only recorded sweeps
/// that became trades (selection on the dependent variable), which sampled 21.5%
/// of the universe and biased exactly the E[r|div] vs E[r|no_div] contrast the
/// study measures.
///
/// Written to Parquet from inside the engine rather than read back from Redis:
/// the zone stream is trimmed by MAXLEN and `backtest_runner` DELs it on every
/// `--no-resume` run, so a Redis-sourced census races its own cleanup.
///
/// Typed columns on purpose — do NOT make the analysis re-parse `zp_flags`.
#[custom_data]
pub struct SfpSweepEvent {
    pub instrument_id: InstrumentId,
    /// "short" = swept the range top; "long" = swept the range bottom.
    pub side: String,
    /// The boundary price that was swept.
    pub swept_boundary: f64,
    /// Bar extreme beyond the boundary (high for a top sweep, low for a bottom).
    pub sweep_extreme: f64,
    /// Bar OHLC at the sweep, so forward returns and MFE/MAE can be joined
    /// offline without rebuilding a second bar pipeline.
    pub bar_open: f64,
    pub bar_high: f64,
    pub bar_low: f64,
    pub bar_close: f64,
    /// Arm — exactly one of "reclaimed" | "limbo" | "broke". These partition
    /// every poke. Only "reclaimed" existed before Phase 2; "limbo" and "broke"
    /// are the mechanism controls (swept but did not reclaim).
    pub arm: String,
    /// Divergence present at the sweep extreme (tentative, per source).
    pub div_cvd: bool,
    pub div_oi: bool,
    pub div_obv: bool,
    pub div_any: bool,
    /// Censoring flags. The strategy could not have traded this sweep when
    /// either is true — the subpopulation the old flat-gate silently discarded.
    /// Keep them: dropping them would re-create the original bias.
    pub in_position: bool,
    pub exit_bar: bool,
    /// Did this sweep actually become a trade? The dependent variable. Recorded
    /// so the analysis can *exclude* it, never stratify on it.
    pub entered: bool,
    /// Range boundaries as held at the sweep. NOT episode identity — they ratchet.
    pub range_lo: f64,
    pub range_hi: f64,
    /// Episode-identity ingredients. Derive the rule offline; measured on the
    /// 2024-08 sanity window, distinct (range_lo, range_hi) tuples overcount
    /// episodes ~10.8x, which would make the <150-episode kill gate fail open.
    pub episode_seq: i64,
    pub range_widen_seq: i64,
    pub top_set_ts: i64,
    pub bot_set_ts: i64,
    pub ts_event: UnixNanos,
    pub ts_init: UnixNanos,
}
