mod daily_context;
mod profile;
mod session;

#[path = "../agg_manifest.rs"]
mod agg_manifest;

#[path = "../catalog_integrity.rs"]
mod catalog_integrity;

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context as _;
use chrono::{Datelike, Duration, NaiveDate};
use serde::{Deserialize, Serialize};
use clap::Parser;
use nautilus_core::UnixNanos;
use nautilus_model::data::{CustomData, TradeTick};
use nautilus_model::identifiers::InstrumentId;
use nautilus_persistence::backend::catalog::ParquetDataCatalog;
use nautilus_serialization::arrow::custom::ensure_custom_data_registered;

use historical_events::{
    DailyProfileEvent, MarketProfileSnapshot, NakedPocEvent, NakedPocInvalidatedEvent,
    SinglePrintEvent, SinglePrintInvalidatedEvent, UntouchedOpenEvent, UntouchedOpenInvalidatedEvent,
};
use daily_context::{DailySummary, classify_shape, score_context, split_single_prints};
use profile::{MarketProfileFsm, SessionAccumulator};
use session::{SessionKind, dt_to_nanos};

/// Trailing completed-day summaries kept in memory for the context scorecard.
const DAILY_HISTORY_LEN: usize = 5;

use agg_manifest::AggStats;

// ─── CLI ─────────────────────────────────────────────────────────────────────

#[derive(Parser)]
#[command(about = "Aggregate NakedPoc, UntouchedOpen, and MarketProfile events from catalog ticks")]
struct Cli {
    #[arg(long, default_value = "/data/catalog")]
    catalog: PathBuf,

    #[arg(long)]
    instrument_id: String,

    #[arg(long, value_parser = parse_date)]
    start: NaiveDate,

    #[arg(long, value_parser = parse_date)]
    end: NaiveDate,

    #[arg(long, default_value = "DAILY,4H,RTH,GLOBEX")]
    session_kinds: String,

    /// Interval (ms) for time-bucketed MarketProfileSnapshot events.
    #[arg(long, default_value_t = 30_000)]
    profile_interval_ms: i64,

    /// Price tick size used for profile bucketing and invalidation tolerance.
    #[arg(long, default_value_t = 0.5)]
    price_tick: f64,

    /// Bracket length (ms) for TPO-style single-print detection.
    /// Default 30 min matches classic TPO letters. A price level touched by
    /// exactly one bracket within a session is emitted as a SinglePrintEvent
    /// at session close. Naked (unrevisited) until invalidated.
    #[arg(long, default_value_t = 30 * 60_000)]
    single_print_bracket_ms: i64,

    /// Optional path to a checkpoint JSON file from a prior aggregator run.
    /// Seeds active_pocs/active_uos so incremental runs don't start from an empty state.
    #[arg(long)]
    initial_state: Option<PathBuf>,
}

fn parse_date(s: &str) -> anyhow::Result<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|e| anyhow::anyhow!(e))
}

// ─── Session tracking ────────────────────────────────────────────────────────

struct SessionWindow {
    kind: SessionKind,
    start_ns: u64,
    end_ns: u64,
}

struct OpenSession {
    window: SessionWindow,
    acc: SessionAccumulator,
    fsm: MarketProfileFsm,
    open_emitted: bool,
}

/// An active NPOC level waiting to be invalidated.
#[derive(Serialize, Deserialize)]
struct TrackedPoc {
    price: f64,
    kind: String,
    formed_ts: u64, // = session.window.end_ns, stable key matching NakedPocEvent.ts_event
}

/// An active UO level waiting to be invalidated.
#[derive(Serialize, Deserialize)]
struct TrackedUo {
    price: f64,
    kind: String,
    formed_ts: u64, // = session.window.start_ns, stable key matching UntouchedOpenEvent.ts_event
}

/// An active single-print level waiting to be invalidated.
struct TrackedSp {
    price: f64,
    kind: String,
    formed_ts: u64, // = session.window.end_ns, stable key matching SinglePrintEvent.ts_event
}

/// Active level container — bucketed by price-tick index so the per-tick
/// invalidation check is O(log L + bucket_size) instead of a full O(L) Vec scan.
/// Tradeoff: 3 BTreeMap lookups per tick (left/center/right buckets) cover any
/// price within `price_tick` of an active level.
type ActiveLevels<T> = BTreeMap<i64, Vec<T>>;

#[inline]
fn price_key(price: f64, tick: f64) -> i64 {
    (price / tick).floor() as i64
}

fn active_total_len<T>(map: &ActiveLevels<T>) -> usize {
    map.values().map(|v| v.len()).sum()
}

// ─── Event batch helpers ─────────────────────────────────────────────────────

#[derive(Default)]
struct EventBatch {
    npocs: Vec<CustomData>,
    npoc_inv: Vec<CustomData>,
    uos: Vec<CustomData>,
    uo_inv: Vec<CustomData>,
    sps: Vec<CustomData>,
    sp_inv: Vec<CustomData>,
    profiles: Vec<CustomData>,
    daily_profiles: Vec<CustomData>,
}

impl EventBatch {
    fn is_empty(&self) -> bool {
        self.npocs.is_empty()
            && self.npoc_inv.is_empty()
            && self.uos.is_empty()
            && self.uo_inv.is_empty()
            && self.sps.is_empty()
            && self.sp_inv.is_empty()
            && self.profiles.is_empty()
            && self.daily_profiles.is_empty()
    }

    fn flush(&mut self, catalog: &mut ParquetDataCatalog) -> anyhow::Result<()> {
        macro_rules! write_if_nonempty {
            ($field:expr) => {
                if !$field.is_empty() {
                    catalog.write_custom_data_batch(
                        std::mem::take(&mut $field),
                        None,
                        None,
                        Some(true),
                    )?;
                }
            };
        }
        write_if_nonempty!(self.npocs);
        write_if_nonempty!(self.npoc_inv);
        write_if_nonempty!(self.uos);
        write_if_nonempty!(self.uo_inv);
        write_if_nonempty!(self.sps);
        write_if_nonempty!(self.sp_inv);
        write_if_nonempty!(self.profiles);
        write_if_nonempty!(self.daily_profiles);
        Ok(())
    }
}

// ─── Session generation ───────────────────────────────────────────────────────

fn generate_sessions(
    start: NaiveDate,
    end: NaiveDate,
    kinds: &[SessionKind],
) -> Vec<SessionWindow> {
    let mut windows = Vec::new();
    let mut date = start;
    while date <= end {
        for &kind in kinds {
            for (s, e) in kind.windows_for_date(date) {
                windows.push(SessionWindow {
                    kind,
                    start_ns: dt_to_nanos(s),
                    end_ns: dt_to_nanos(e),
                });
            }
        }
        date += Duration::days(1);
    }
    windows.sort_by_key(|w| w.start_ns);
    windows
}

// ─── Close helper ────────────────────────────────────────────────────────────

fn close_session(
    session: OpenSession,
    iid: &InstrumentId,
    price_tick: f64,
    profile_interval_ms: i64,
    active_pocs: &mut ActiveLevels<TrackedPoc>,
    active_sps: &mut ActiveLevels<TrackedSp>,
    daily_history: &mut VecDeque<DailySummary>,
    batch: &mut EventBatch,
    stats: &mut AggStats,
) {
    let end_ns = session.window.end_ns;
    let ts = UnixNanos::from(end_ns);
    let session_kind = session.window.kind;
    let kind_label = session_kind.label().to_string();

    // Flush remaining interval bucket at session close.
    let mut fsm = session.fsm;
    for r in fsm.flush(end_ns as i64) {
        let rts = UnixNanos::from(r.ts_ns as u64);
        batch.profiles.push(CustomData::from_arc(Arc::new(MarketProfileSnapshot {
            instrument_id: iid.clone(),
            interval_ms: r.interval_ms,
            profile_type: r.profile_type,
            poc: r.poc,
            vah: r.vah,
            val: r.val,
            eq: r.eq,
            prices: r.prices,
            volumes: r.volumes,
            ts_event: rts,
            ts_init: rts,
        })));
        stats.profile_snapshots += 1;
    }

    // Emit NakedPocEvent at session_end_ns (after all session ticks).
    let acc = session.acc;
    if !acc.is_empty() {
        let poc_price = acc.poc();
        batch.npocs.push(CustomData::from_arc(Arc::new(NakedPocEvent {
            instrument_id: iid.clone(),
            poc_price,
            session_high: acc.session_high(),
            session_low: acc.session_low(),
            session_volume: acc.session_volume(),
            session_kind: kind_label.clone(),
            ts_event: ts,
            ts_init: ts,
        })));
        stats.npocs_written += 1;
        active_pocs.entry(price_key(poc_price, price_tick))
            .or_default()
            .push(TrackedPoc {
                price: poc_price,
                kind: kind_label.clone(),
                formed_ts: end_ns,
            });

        // TPO-style single prints: price levels touched by exactly one
        // bracket within this session. Each becomes a SinglePrintEvent
        // that stays naked until invalidated by a later trade.
        let bracket_ms = acc.bracket_ms();
        let single_prints = acc.single_prints();
        for &sp_price in &single_prints {
            batch.sps.push(CustomData::from_arc(Arc::new(SinglePrintEvent {
                instrument_id: iid.clone(),
                price: sp_price,
                bracket_ms,
                session_kind: kind_label.clone(),
                ts_event: ts,
                ts_init: ts,
            })));
            stats.sps_written += 1;
            active_sps.entry(price_key(sp_price, price_tick))
                .or_default()
                .push(TrackedSp {
                    price: sp_price,
                    kind: kind_label.clone(),
                    formed_ts: end_ns,
                });
        }

        // Completed-day Volume-Profile summary + context scorecard. Emitted
        // once per DAILY session close, reusing the session's final FSM/SP
        // state. finplot reads this purely for display.
        if session_kind == SessionKind::Daily {
            let (poc, vah, val, eq) = acc.profile_summary();
            let (prices, volumes) = acc.price_volume_pairs();
            let (sp_above, sp_below) = split_single_prints(&single_prints, vah, val);
            let summary = DailySummary {
                open: acc.open_price().unwrap_or(0.0),
                close: acc.session_close(),
                poc,
                vah,
                val,
                single_prints_above: sp_above.clone(),
                single_prints_below: sp_below.clone(),
            };
            let (score, label, reasons) = score_context(&summary, daily_history);
            batch.daily_profiles.push(CustomData::from_arc(Arc::new(DailyProfileEvent {
                instrument_id: iid.clone(),
                session_kind: kind_label.clone(),
                poc,
                vah,
                val,
                eq,
                session_open: summary.open,
                session_close: summary.close,
                session_volume: acc.session_volume(),
                single_prints_above: sp_above,
                single_prints_below: sp_below,
                profile_shape: classify_shape(&prices, &volumes).to_string(),
                context_score: score,
                context_label: label,
                context_reasons: reasons,
                ts_event: ts,
                ts_init: ts,
            })));
            stats.daily_profiles_written += 1;

            daily_history.push_back(summary);
            while daily_history.len() > DAILY_HISTORY_LEN {
                daily_history.pop_front();
            }
        }
    }
    let _ = profile_interval_ms;
}

// ─── Main ─────────────────────────────────────────────────────────────────────

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    ensure_custom_data_registered::<NakedPocEvent>();
    ensure_custom_data_registered::<NakedPocInvalidatedEvent>();
    ensure_custom_data_registered::<UntouchedOpenEvent>();
    ensure_custom_data_registered::<UntouchedOpenInvalidatedEvent>();
    ensure_custom_data_registered::<SinglePrintEvent>();
    ensure_custom_data_registered::<SinglePrintInvalidatedEvent>();
    ensure_custom_data_registered::<MarketProfileSnapshot>();
    ensure_custom_data_registered::<DailyProfileEvent>();

    let kinds: Vec<SessionKind> = cli
        .session_kinds
        .split(',')
        .filter_map(|s| SessionKind::from_str(s.trim()))
        .collect();
    if kinds.is_empty() {
        anyhow::bail!("No valid session kinds specified");
    }

    let iid: InstrumentId = cli.instrument_id.parse()?;
    let mut catalog = ParquetDataCatalog::new(&cli.catalog, None, None, None, None);

    // Pre-generate all session windows.
    // Start 1 day early so GLOBEX sessions opening the night before cli.start are included.
    let gen_start = cli.start - Duration::days(1);
    let gen_end = cli.end + Duration::days(1);
    let all_windows = generate_sessions(gen_start, gen_end, &kinds);
    let mut win_iter = all_windows.into_iter().peekable();

    let mut open_sessions: Vec<OpenSession> = Vec::new();
    let mut active_pocs: ActiveLevels<TrackedPoc> = BTreeMap::new();
    let mut active_uos: ActiveLevels<TrackedUo> = BTreeMap::new();
    let mut active_sps: ActiveLevels<TrackedSp> = BTreeMap::new();
    let mut daily_history: VecDeque<DailySummary> = VecDeque::new();
    let mut batch = EventBatch::default();
    let mut stats = AggStats::default();
    let mut current_month = 0u32;

    // Seed active state from a prior run's checkpoint when --initial-state is given.
    if let Some(ref state_path) = cli.initial_state {
        let content = std::fs::read_to_string(state_path)
            .with_context(|| format!("Cannot read --initial-state: {}", state_path.display()))?;
        let ckpt: agg_manifest::AggCheckpoint = serde_json::from_str(&content)
            .with_context(|| format!("Corrupt --initial-state: {}", state_path.display()))?;
        if ckpt.fsm_hash != env!("AGGREGATOR_FSM_HASH") {
            anyhow::bail!(
                "Initial state FSM hash mismatch:\n  checkpoint : {}\n  binary     : {}\n\
                 The aggregator FSM has changed — run a full re-aggregation.",
                ckpt.fsm_hash,
                env!("AGGREGATOR_FSM_HASH"),
            );
        }
        eprintln!(
            "Seeding from checkpoint {}: {} active POCs, {} active UOs",
            state_path.display(),
            ckpt.active_pocs.len(),
            ckpt.active_uos.len(),
        );
        for p in ckpt.active_pocs {
            active_pocs.entry(price_key(p.price, cli.price_tick))
                .or_default()
                .push(TrackedPoc { price: p.price, kind: p.kind, formed_ts: p.formed_ts });
        }
        for u in ckpt.active_uos {
            active_uos.entry(price_key(u.price, cli.price_tick))
                .or_default()
                .push(TrackedUo { price: u.price, kind: u.kind, formed_ts: u.formed_ts });
        }
    }

    let total_days = (cli.end - cli.start).num_days() + 1;
    eprintln!(
        "Aggregating {} → {} ({} days, sessions: {})",
        cli.start, cli.end, total_days, cli.session_kinds
    );

    let mut day_num = 0u32;
    let mut date = cli.start;
    while date <= cli.end {
        day_num += 1;
        let day_start = UnixNanos::from(dt_to_nanos(
            chrono::TimeZone::from_utc_datetime(
                &chrono::Utc,
                &date.and_time(chrono::NaiveTime::from_hms_opt(0, 0, 0).unwrap()),
            ),
        ));
        let day_end = UnixNanos::from(dt_to_nanos(
            chrono::TimeZone::from_utc_datetime(
                &chrono::Utc,
                &(date + Duration::days(1))
                    .and_time(chrono::NaiveTime::from_hms_opt(0, 0, 0).unwrap()),
            ),
        ));

        // Load ticks one parquet file at a time — hard memory bound per file (~71 MB
        // compressed) regardless of day volume. High-volatility days with many files
        // (e.g. 2025-08-14: 37 × 71 MB) are processed safely without accumulating a
        // multi-GB Vec.
        //
        // `dedup_day_files` enforces what this loop needs and used to merely assume:
        // that the day's files are chronologically ordered and cover each tick once.
        // 2019-10-01 violated both — a 50,000-row file fully contained in the same
        // day's 93,598-row file — which replayed 13.6h of trades, inflated that day's
        // volume 1.53x, and offset cum_delta/obv by +34,020,815 for the whole run,
        // because they never reset.
        eprintln!("[{}/{}] {}", day_num, total_days, date);
        let day_files = catalog_integrity::dedup_day_files(
            catalog.query_files(
                "trades",
                Some(vec![iid.to_string()]),
                Some(day_start),
                Some(day_end),
            )?,
            &date.to_string(),
        )?;

        for file_path in &day_files {
            let ticks = catalog.query_typed_data::<TradeTick>(
                Some(vec![iid.to_string()]),
                None,
                None,
                None,
                Some(vec![file_path.clone()]),
                false,
            )?;

        for tick in &ticks {
            let ts = tick.ts_event.as_u64();
            let price = f64::from(tick.price);
            let size = f64::from(tick.size);
            let side = tick.aggressor_side.to_string();

            // 1. Close sessions whose end time has passed.
            let mut remaining = Vec::with_capacity(open_sessions.len());
            for s in open_sessions.drain(..) {
                if s.window.end_ns <= ts {
                    close_session(
                        s,
                        &iid,
                        cli.price_tick,
                        cli.profile_interval_ms,
                        &mut active_pocs,
                        &mut active_sps,
                        &mut daily_history,
                        &mut batch,
                        &mut stats,
                    );
                } else {
                    remaining.push(s);
                }
            }
            open_sessions = remaining;

            // 2. Open sessions whose start time has arrived.
            while win_iter.peek().map(|w| w.start_ns <= ts).unwrap_or(false) {
                let w = win_iter.next().unwrap();
                // Only track sessions that overlap our target range.
                let range_start_ns = dt_to_nanos(chrono::TimeZone::from_utc_datetime(
                    &chrono::Utc,
                    &cli.start
                        .and_time(chrono::NaiveTime::from_hms_opt(0, 0, 0).unwrap()),
                ));
                let range_end_ns = dt_to_nanos(chrono::TimeZone::from_utc_datetime(
                    &chrono::Utc,
                    &(cli.end + Duration::days(1))
                        .and_time(chrono::NaiveTime::from_hms_opt(0, 0, 0).unwrap()),
                ));
                if w.end_ns > range_start_ns && w.start_ns < range_end_ns {
                    open_sessions.push(OpenSession {
                        window: w,
                        acc: SessionAccumulator::with_bracket_ms(
                            cli.price_tick,
                            cli.single_print_bracket_ms,
                        ),
                        fsm: MarketProfileFsm::new(cli.profile_interval_ms, cli.price_tick),
                        open_emitted: false,
                    });
                }
            }

            // 3. Check invalidations — only scan the 3 buckets that can contain
            // a level within `price_tick` of the current price. Any level outside
            // [tick_key-1, tick_key+1] is guaranteed to be >= 1 tick away. Inner
            // bucket sizes are typically 1-3, so this is O(log L) per tick.
            let price_tick = cli.price_tick;
            let tk = price_key(price, price_tick);
            let ts_ns = UnixNanos::from(ts);

            for k in [tk - 1, tk, tk + 1] {
                let mut became_empty = false;
                if let Some(bucket) = active_pocs.get_mut(&k) {
                    bucket.retain(|poc| {
                        if (price - poc.price).abs() < price_tick {
                            batch.npoc_inv.push(CustomData::from_arc(Arc::new(
                                NakedPocInvalidatedEvent {
                                    instrument_id: iid.clone(),
                                    poc_price: poc.price,
                                    session_kind: poc.kind.clone(),
                                    formed_ts: UnixNanos::from(poc.formed_ts),
                                    ts_event: ts_ns,
                                    ts_init: ts_ns,
                                },
                            )));
                            stats.npocs_invalidated += 1;
                            false
                        } else {
                            true
                        }
                    });
                    became_empty = bucket.is_empty();
                }
                if became_empty { active_pocs.remove(&k); }
            }

            for k in [tk - 1, tk, tk + 1] {
                let mut became_empty = false;
                if let Some(bucket) = active_uos.get_mut(&k) {
                    bucket.retain(|uo| {
                        if (price - uo.price).abs() < price_tick {
                            batch.uo_inv.push(CustomData::from_arc(Arc::new(
                                UntouchedOpenInvalidatedEvent {
                                    instrument_id: iid.clone(),
                                    open_price: uo.price,
                                    session_kind: uo.kind.clone(),
                                    formed_ts: UnixNanos::from(uo.formed_ts),
                                    ts_event: ts_ns,
                                    ts_init: ts_ns,
                                },
                            )));
                            stats.uos_invalidated += 1;
                            false
                        } else {
                            true
                        }
                    });
                    became_empty = bucket.is_empty();
                }
                if became_empty { active_uos.remove(&k); }
            }

            for k in [tk - 1, tk, tk + 1] {
                let mut became_empty = false;
                if let Some(bucket) = active_sps.get_mut(&k) {
                    bucket.retain(|sp| {
                        if (price - sp.price).abs() < price_tick {
                            batch.sp_inv.push(CustomData::from_arc(Arc::new(
                                SinglePrintInvalidatedEvent {
                                    instrument_id: iid.clone(),
                                    price: sp.price,
                                    session_kind: sp.kind.clone(),
                                    formed_ts: UnixNanos::from(sp.formed_ts),
                                    ts_event: ts_ns,
                                    ts_init: ts_ns,
                                },
                            )));
                            stats.sps_invalidated += 1;
                            false
                        } else {
                            true
                        }
                    });
                    became_empty = bucket.is_empty();
                }
                if became_empty { active_sps.remove(&k); }
            }

            // 4. Feed tick to all open sessions.
            for s in &mut open_sessions {
                // Emit UntouchedOpenEvent at session_start_ns on first tick —
                // ts_init is before any trade tick so it replays first in backtest.
                if !s.open_emitted {
                    s.open_emitted = true;
                    let ots = UnixNanos::from(s.window.start_ns);
                    let kind_label = s.window.kind.label().to_string();
                    batch.uos.push(CustomData::from_arc(Arc::new(UntouchedOpenEvent {
                        instrument_id: iid.clone(),
                        open_price: price,
                        session_kind: kind_label.clone(),
                        ts_event: ots,
                        ts_init: ots,
                    })));
                    stats.uos_written += 1;
                    active_uos.entry(price_key(price, cli.price_tick))
                        .or_default()
                        .push(TrackedUo {
                            price,
                            kind: kind_label,
                            formed_ts: s.window.start_ns,
                        });
                }

                s.acc.process_tick_with_ts(ts as i64, price, size);
                for r in s.fsm.process_tick(ts as i64, price, size, &side) {
                    let rts = UnixNanos::from(r.ts_ns as u64);
                    batch.profiles.push(CustomData::from_arc(Arc::new(
                        MarketProfileSnapshot {
                            instrument_id: iid.clone(),
                            interval_ms: r.interval_ms,
                            profile_type: r.profile_type,
                            poc: r.poc,
                            vah: r.vah,
                            val: r.val,
                            eq: r.eq,
                            prices: r.prices,
                            volumes: r.volumes,
                            ts_event: rts,
                            ts_init: rts,
                        },
                    )));
                    stats.profile_snapshots += 1;
                }
            }
        }
        } // end per-file loop; ticks Vec dropped, next file loaded

        // Monthly batched write — flush accumulated events at month boundary.
        let month = date.month();
        if month != current_month && current_month != 0 {
            if !batch.is_empty() {
                eprintln!("Writing month {}...", current_month);
                batch.flush(&mut catalog)?;
            }
            // Write checkpoint for the just-completed month so incremental runs can resume.
            // `date - 1 day` is the last day of the completed month.
            let month_str = (date - Duration::days(1)).format("%Y-%m").to_string();
            let ckpt_pocs: Vec<agg_manifest::CheckpointPoc> = active_pocs
                .values()
                .flatten()
                .map(|p| agg_manifest::CheckpointPoc { price: p.price, kind: p.kind.clone(), formed_ts: p.formed_ts })
                .collect();
            let ckpt_uos: Vec<agg_manifest::CheckpointUo> = active_uos
                .values()
                .flatten()
                .map(|u| agg_manifest::CheckpointUo { price: u.price, kind: u.kind.clone(), formed_ts: u.formed_ts })
                .collect();
            agg_manifest::write_checkpoint(&cli.catalog, &cli.instrument_id, &month_str, &ckpt_pocs, &ckpt_uos)?;
        }
        current_month = month;

        date += Duration::days(1);
    }

    // Close sessions that are still open after the last day's ticks.
    for s in open_sessions.drain(..) {
        close_session(
            s,
            &iid,
            cli.price_tick,
            cli.profile_interval_ms,
            &mut active_pocs,
            &mut active_sps,
            &mut daily_history,
            &mut batch,
            &mut stats,
        );
    }

    // Final write for the last month's events.
    if !batch.is_empty() {
        eprintln!("Writing final batch...");
        batch.flush(&mut catalog)?;
    }

    // Write end-of-run checkpoint for the last (possibly partial) month.
    // This covers single-month runs where the boundary flush never fires.
    {
        let final_month = cli.end.format("%Y-%m").to_string();
        let ckpt_pocs: Vec<agg_manifest::CheckpointPoc> = active_pocs
            .values()
            .flatten()
            .map(|p| agg_manifest::CheckpointPoc { price: p.price, kind: p.kind.clone(), formed_ts: p.formed_ts })
            .collect();
        let ckpt_uos: Vec<agg_manifest::CheckpointUo> = active_uos
            .values()
            .flatten()
            .map(|u| agg_manifest::CheckpointUo { price: u.price, kind: u.kind.clone(), formed_ts: u.formed_ts })
            .collect();
        agg_manifest::write_checkpoint(&cli.catalog, &cli.instrument_id, &final_month, &ckpt_pocs, &ckpt_uos)?;
    }

    stats.npocs_active_eod  = active_total_len(&active_pocs) as u64;
    stats.uos_active_eod    = active_total_len(&active_uos) as u64;
    stats.sps_active_eod    = active_total_len(&active_sps) as u64;

    agg_manifest::write_manifest(
        &cli.catalog,
        &cli.instrument_id,
        cli.start,
        cli.end,
        &cli.session_kinds,
        cli.price_tick,
        cli.profile_interval_ms,
        stats,
    )?;

    eprintln!("Done.");
    Ok(())
}
