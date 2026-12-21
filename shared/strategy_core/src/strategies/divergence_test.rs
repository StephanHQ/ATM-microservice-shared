// shared/strategy_core/src/strategies/divergence_test.rs
//
// Standalone divergence strategy.
//
// Supports two detection modes, selected via the `mode` parameter:
//
//   mode = "confirmed"  (default)
//     Uses DivergenceDetector.
//     Compares the last TWO CONFIRMED same-direction pivots.
//     Signal fires when the zigzag finally confirms the second pivot
//     (~depth/2 bars of lag). More reliable, slower.
//
//   mode = "tentative"
//     Uses TentativeDivergenceDetector.
//     Compares the latest TENTATIVE (unconfirmed) pivot against the
//     last CONFIRMED same-direction pivot.
//     Signal fires as soon as the tentative pivot forms a divergence,
//     potentially many bars before confirmation. Earlier but noisier.
//     Labels are prefixed "tent_" so downstream consumers can weight them.
//
// Both modes subscribe to the same `zigzag_tentative` indicator so we
// receive both confirmed and tentative pivots each bar.
//
// OUTPUTS
// -------
// Every detected divergence emits one signal row into `strategies.signals`:
//   side          = "flat"         (marker-only)
//   price         = pivot price
//   signal_label  = e.g. "bear_div_cvd | prev=108500 curr=108900 | CVD=2.10→1.70 | Δ=0.47%"
//                or "tent_bear_div_cvd | conf=108500 tent=108900 | CVD=2.10→1.70 | Δ=0.47%"
//
// DEDUP
// -----
// Confirmed pivots are deduped via a bounded ring of seen timestamps.
// Tentative pivots are deduped inside TentativeDivergenceDetector itself
// (fires only when the tentative ts changes or the reference changes).

use crate::prelude::*;
use crate::modules::{
    DivergenceDetector, DivergenceSource, DivergenceEvent,
    TentativeDivergenceDetector, TentativeDivergenceEvent,
};
use std::collections::VecDeque;
use trading_specs::strategy;

// ─────────────────────────────────────────────────────────────────────────
// Active detector enum — holds exactly one variant based on `mode` param
// ─────────────────────────────────────────────────────────────────────────

enum ActiveDetector {
    /// Compare last two confirmed same-direction pivots.
    Confirmed(DivergenceDetector),
    /// Compare latest tentative pivot vs last confirmed same-direction pivot.
    Tentative(TentativeDivergenceDetector),
}

impl ActiveDetector {
    fn new(source: DivergenceSource, mode: &str, max_track: usize) -> Self {
        match mode {
            "tentative" => Self::Tentative(
                TentativeDivergenceDetector::with_capacity(source, max_track, 64),
            ),
            _ => Self::Confirmed(
                DivergenceDetector::with_capacity(source, max_track, 64),
            ),
        }
    }

    fn reset(&mut self) {
        match self {
            Self::Confirmed(d) => d.reset(),
            Self::Tentative(d) => d.reset(),
        }
    }

    fn tick_active(&mut self, ts_ms: i64, sec_val: f64) -> Vec<DivergenceEvent> {
        match self {
            Self::Confirmed(d) => d.tick(ts_ms, sec_val),
            Self::Tentative(_) => Vec::new(), // tentative mode doesn't track active state
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Shared signal output — normalised from either event type
// ─────────────────────────────────────────────────────────────────────────

struct SignalOut {
    price: f64,
    ts_ms: i64,
    label: String,
}

fn signal_from_confirmed(evt: &DivergenceEvent, source: DivergenceSource) -> SignalOut {
    SignalOut {
        price: evt.curr_price,
        ts_ms: evt.curr_ts_ms,
        label: format!(
            "{} | prev={:.1} curr={:.1} | {}={:.2}→{:.2} | Δ={:.2}%",
            evt.kind_label(),
            evt.prev_price,
            evt.curr_price,
            source.display(),
            evt.prev_sec_val,
            evt.curr_sec_val,
            evt.magnitude_pct(),
        ),
    }
}

fn signal_from_tentative(evt: &TentativeDivergenceEvent, source: DivergenceSource) -> SignalOut {
    SignalOut {
        price: evt.tentative_price,
        ts_ms: evt.tentative_ts_ms,
        label: format!(
            "{} | conf={:.1} tent={:.1} | {}={:.2}→{:.2} | Δ={:.2}%",
            evt.kind_label(),
            evt.confirmed_price,
            evt.tentative_price,
            source.display(),
            evt.confirmed_sec_val,
            evt.tentative_sec_val,
            evt.magnitude_pct(),
        ),
    }
}

fn signal_from_active(evt: &DivergenceEvent, source: DivergenceSource) -> SignalOut {
    SignalOut {
        price: evt.curr_price,
        ts_ms: evt.curr_ts_ms,
        label: format!(
            "{} [active] | anchor={:.1} | {}={:.2} | Δ={:.2}%",
            evt.kind_label(),
            evt.curr_price,
            source.display(),
            evt.curr_sec_val,
            evt.magnitude_pct(),
        ),
    }
}

// ─────────────────────────────────────────────────────────────────────────
// Strategy state
// ─────────────────────────────────────────────────────────────────────────

pub struct Divergence {
    /// Zigzag pivots (confirmed + tentative).
    zigzag_token:    Token<Vec<PivotEmission>>,
    /// Secondary series (CVD / OBV / Volume / OI).
    secondary_token: Token<f64>,
    /// Which detector is active.
    detector:        ActiveDetector,
    /// Cached for label formatting.
    source:          DivergenceSource,
    /// Confirmed pivot dedup ring (prevents double-processing during rewind).
    seen_pivots:     VecDeque<i64>,
}

// ─────────────────────────────────────────────────────────────────────────
// Macro registration
// ─────────────────────────────────────────────────────────────────────────

strategy! {
    /// Standalone divergence detector.
    ///
    /// Two modes (set via `mode` param):
    ///   "confirmed"  — fires when two consecutive CONFIRMED zigzag pivots
    ///                  diverge from the secondary series (slower, cleaner).
    ///   "tentative"  — fires as soon as the current TENTATIVE pivot diverges
    ///                  from the last confirmed pivot (earlier, noisier).
    name = "divergence_test",
    display = "Divergence Detector Test",
    struct Divergence,
    output Decision,

    params DivergenceParams {
        #[serde(default = "def_source")]
        #[schemars(schema_with = "schema_divergence_source")]
        pub source: String,

        #[serde(default = "def_mode")]
        #[schemars(schema_with = "schema_divergence_mode")]
        pub mode: String,

        /// ZigZag deviation threshold (percent).
        #[serde(default = "def_dev")]
        pub dev: f64,

        /// ZigZag min-length (bars).
        #[serde(default = "def_depth")]
        pub depth: usize,

        /// How many recent confirmed pivots per direction to track.
        #[serde(default = "def_max_track")]
        pub max_track: usize,
    },

    init(|p, setup| {
        let source = DivergenceSource::parse(&p.source)
            .unwrap_or(DivergenceSource::Cvd);

        let secondary_id = match source {
            DivergenceSource::Cvd          => "cvd",
            DivergenceSource::Obv          => "obv",
            DivergenceSource::Volume       => "volume",
            DivergenceSource::OpenInterest => "open_interest",
            DivergenceSource::Delta        => "cvd", // no standalone delta indicator
        };

        Divergence {
            zigzag_token: setup.require_pivots(
                "zigzag_tentative",
                serde_json::json!({ "dev": p.dev, "depth": p.depth }),
            ),
            secondary_token: setup.require_series(secondary_id, serde_json::json!({})),
            detector: ActiveDetector::new(source, &p.mode, p.max_track),
            source,
            seen_pivots: VecDeque::with_capacity(256),
        }
    }),

    warmup(|_s| 100),

    update(|state, candle, ctx, trace| {
        // 1. Tick every bar — produces continuations if a condition is active
        let sec_now = ctx.series(state.secondary_token).get(0).unwrap_or(f64::NAN);
        let continuations = state.detector.tick_active(candle.ts_ms, sec_now);

        let mut emit: Option<Decision> = None;

        // 2. Emit continuation signals for active conditions
        for cont in &continuations {
            let sig = signal_from_active(cont, state.source);
            emit = Some(Decision {
                side: Side::Flat,
                entry: sig.price,
                stop_loss: None,
                take_profit: None,
                exit_size_pct: None,
                label: Some(sig.label),
                ts_override: Some(sig.ts_ms),
                extra: None,
            });
        }

        // 3. Process confirmed and tentative pivots from the zigzag token
        let pivots = ctx.get_pivots(state.zigzag_token);

        for pv in pivots {
            let is_confirmed = matches!(
                pv.pivot_kind.as_str(),
                "high" | "low" | "main_high" | "main_low"
            );
            let is_tentative = matches!(
                pv.pivot_kind.as_str(),
                "tentative_high" | "tentative_low"
            );

            if !is_confirmed && !is_tentative {
                continue;
            }

            if is_confirmed {
                if state.seen_pivots.iter().any(|&t| t == pv.ts_ms) {
                    continue;
                }
                state.seen_pivots.push_back(pv.ts_ms);
                while state.seen_pivots.len() > 256 {
                    state.seen_pivots.pop_front();
                }
            }

            let offset  = find_bar_offset(ctx, pv.ts_ms, 500);
            let sec_val = offset
                .and_then(|n| ctx.series(state.secondary_token).get(n))
                .unwrap_or(f64::NAN);

            trace.metric("pivot_ts_ms",     pv.ts_ms as f64);
            trace.metric("pivot_price",     pv.price);
            trace.metric("pivot_is_high",   if pv.is_high { 1.0 } else { 0.0 });
            trace.metric("pivot_tentative", if is_tentative { 1.0 } else { 0.0 });
            trace.metric("pivot_sec_val",   sec_val);

            let signal_out: Option<SignalOut> = match &mut state.detector {
                ActiveDetector::Confirmed(det) => {
                    if is_confirmed {
                        det.on_pivot(pv.ts_ms, pv.price, pv.is_high, sec_val)
                            .filter(|e| e.is_new())
                            .map(|evt| {
                                trace.note(&format!(
                                    "{} NEW: prev@{}/{:.1} → curr@{}/{:.1} | mag {:.2}%",
                                    evt.kind_label(),
                                    evt.prev_ts_ms, evt.prev_price,
                                    evt.curr_ts_ms, evt.curr_price,
                                    evt.magnitude_pct(),
                                ));
                                signal_from_confirmed(&evt, state.source)
                            })
                    } else {
                        det.on_tentative_pivot(pv.ts_ms, pv.price, pv.is_high, sec_val)
                            .map(|evt| signal_from_confirmed(&evt, state.source))
                    }
                }

                ActiveDetector::Tentative(det) => {
                    if is_confirmed {
                        det.on_confirmed_pivot(pv.ts_ms, pv.price, pv.is_high, sec_val);
                        None
                    } else {
                        det.on_tentative_pivot(pv.ts_ms, pv.price, pv.is_high, sec_val)
                            .map(|evt| {
                                trace.note(&format!(
                                    "{} TENT: conf@{:.1} vs tent@{:.1} | mag {:.2}%",
                                    evt.kind_label(),
                                    evt.confirmed_price,
                                    evt.tentative_price,
                                    evt.magnitude_pct(),
                                ));
                                signal_from_tentative(&evt, state.source)
                            })
                    }
                }
            };

            if let Some(sig) = signal_out {
                emit = Some(Decision {
                    side: Side::Flat,
                    entry: sig.price,
                    stop_loss: None,
                    take_profit: None,
                    exit_size_pct: None,
                    label: Some(sig.label),
                    ts_override: Some(sig.ts_ms),
                    extra: None,
                });
            }
        }

        emit
    }),

    role = "strategy",
    pane = "overlay",
}

// ─────────────────────────────────────────────────────────────────────────
// Helpers
// ─────────────────────────────────────────────────────────────────────────

/// Walk back through candle history to find the bar whose ts_ms equals
/// `target_ts_ms`. Returns the lookback offset (0 = current bar).
/// If the exact candle has been pruned, returns the nearest available bar.
fn find_bar_offset(
    ctx: &Context,
    target_ts_ms: i64,
    max_lookback: usize,
) -> Option<usize> {
    for n in 0..max_lookback {
        match ctx.candles().get(n) {
            Some(c) if c.ts_ms == target_ts_ms => return Some(n),
            Some(c) if c.ts_ms < target_ts_ms  => {
                return if n > 0 { Some(n - 1) } else { Some(n) };
            }
            Some(_) => continue,
            None    => return None,
        }
    }
    None
}

// ─────────────────────────────────────────────────────────────────────────
// Defaults
// ─────────────────────────────────────────────────────────────────────────

fn def_source()    -> String { "cvd".into() }
fn def_mode()      -> String { "confirmed".into() }
fn def_dev()       -> f64   { 1.0 }
fn def_depth()     -> usize { 10 }
fn def_max_track() -> usize { 10 }

fn schema_divergence_source(_: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
    schemars::schema::Schema::Object(schemars::schema::SchemaObject {
        instance_type: Some(schemars::schema::SingleOrVec::Single(Box::new(schemars::schema::InstanceType::String))),
        enum_values: Some(vec![
            serde_json::json!("cvd"), serde_json::json!("obv"),
            serde_json::json!("vol"), serde_json::json!("oi"),
        ]),
        metadata: Some(Box::new(schemars::schema::Metadata {
            description: Some("Secondary series to compare against price pivots.".into()),
            ..Default::default()
        })),
        ..Default::default()
    })
}

fn schema_divergence_mode(_: &mut schemars::gen::SchemaGenerator) -> schemars::schema::Schema {
    schemars::schema::Schema::Object(schemars::schema::SchemaObject {
        instance_type: Some(schemars::schema::SingleOrVec::Single(Box::new(schemars::schema::InstanceType::String))),
        enum_values: Some(vec![
            serde_json::json!("confirmed"), serde_json::json!("tentative"),
        ]),
        metadata: Some(Box::new(schemars::schema::Metadata {
            description: Some("confirmed: waits for pivot confirmation (~depth/2 lag). tentative: fires immediately on unconfirmed pivot, noisier but earlier.".into()),
            ..Default::default()
        })),
        ..Default::default()
    })
}

register_strategy_factory!("divergence_test", Divergence, DivergenceParams);