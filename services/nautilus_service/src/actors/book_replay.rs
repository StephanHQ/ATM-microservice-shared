//! Backtest-side replay of historical L2 BookSnapshot Parquets.
//!
//! Mirrors the live [`OrderBookSnapshotActor`] but reads pre-baked
//! per-day Parquet files written by `bybit_orderbook_downloader` (Stage 2)
//! and replays them in WS-clock order, pushing each snapshot through the
//! same `BookSnapshotSender` watch channel the strategy already consumes.
//!
//! ## Mechanism
//!
//! - Subscribes to [`ParsedTick`] (the in-process bus filled by
//!   [`TickFanoutActor`] from incoming `TradeTick`s). In backtest mode,
//!   ParsedTicks fire in strict timestamp order via Nautilus' BacktestEngine.
//! - Lazy-loads one day at a time from
//!   `{catalog}/data/book/{category}/{symbol}/{YYYY-MM-DD}.parquet`.
//! - On each tick, advances a cursor through the day's snapshots whose
//!   `ts_ns ≤ tick.ts_event`, sending each via `book_tx`. The strategy then
//!   sees the freshest snapshot ≤ tick time, exactly matching live semantics.
//! - When the day's cursor is exhausted, opens the next available day's
//!   Parquet (skipping missing dates — no error if a date is absent).

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, Result};
use arrow::array::{Array, Float64Array, Int64Array};
use chrono::{DateTime, Datelike, Duration, NaiveDate, TimeZone, Utc};
use nautilus_common::actor::data_actor::{DataActor, DataActorConfig, DataActorCore};
use nautilus_common::nautilus_actor;
use nautilus_model::data::CustomData;
use nautilus_model::identifiers::ActorId;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use std::fs::File;
use strategy_core::BookSnapshot;

use crate::actors::order_book::BookSnapshotSender;
use crate::actors::tick_fanout::{parsed_tick_data_type, ParsedTick};

pub struct BookReplayActor {
    core: DataActorCore,
    /// Root path of the orderbook catalog, e.g.
    /// `/Volumes/ATM_project/nautilus_catalog/data/book/{category}/{symbol}`.
    pair_dir: PathBuf,
    /// Watch-channel receiver consumed by [`CctrStrategy`] for L2 absorption.
    book_tx: BookSnapshotSender,
    /// In-memory snapshot rows for the currently-loaded day. Sorted ASC by ts_ns.
    cur_rows: Vec<BookSnapshot>,
    /// Next-row index into `cur_rows`. Equal to `cur_rows.len()` when the
    /// current day is exhausted and the next tick should trigger a day roll.
    cur_idx: usize,
    /// Currently-loaded day (None = nothing loaded yet).
    cur_date: Option<NaiveDate>,
    /// Inclusive upper bound — backtest end date. Beyond this, no further
    /// Parquet loads are attempted.
    end_date: NaiveDate,
    /// Snapshots sent so far (for end-of-run diagnostics).
    n_sent: u64,
    /// Days successfully loaded.
    n_days_loaded: u32,
}

nautilus_actor!(BookReplayActor);

impl fmt::Debug for BookReplayActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BookReplayActor({})", self.pair_dir.display())
    }
}

impl BookReplayActor {
    pub fn new(
        actor_id_suffix: &str,
        pair_dir:        PathBuf,
        book_tx:         BookSnapshotSender,
        end_date:        NaiveDate,
    ) -> Self {
        let actor_id = format!("BookReplayActor-{actor_id_suffix}");
        Self {
            core: DataActorCore::new(DataActorConfig {
                actor_id: Some(ActorId::from(actor_id.as_str())),
                ..Default::default()
            }),
            pair_dir,
            book_tx,
            cur_rows: Vec::new(),
            cur_idx: 0,
            cur_date: None,
            end_date,
            n_sent: 0,
            n_days_loaded: 0,
        }
    }

    /// Load `{pair_dir}/{date}.parquet` into `cur_rows`. Returns Ok(true)
    /// if loaded, Ok(false) if the file doesn't exist (missing day), Err
    /// for actual read/decode errors.
    fn load_day(&mut self, date: NaiveDate) -> Result<bool> {
        let path = self.pair_dir.join(format!("{}.parquet", date.format("%Y-%m-%d")));
        if !path.exists() {
            return Ok(false);
        }
        let f = File::open(&path)?;
        let builder = ParquetRecordBatchReaderBuilder::try_new(f)?;
        let mut reader = builder.build()?;

        // Pre-size: the catalog is written from one RecordBatch so usually a
        // single read returns everything; loop guards against multi-batch files.
        let mut out: Vec<BookSnapshot> = Vec::new();
        while let Some(batch) = reader.next() {
            let batch = batch?;
            let n = batch.num_rows();
            let ts        = col_i64(&batch, "ts_ns")?;
            let best_bid  = col_f64(&batch, "best_bid")?;
            let best_ask  = col_f64(&batch, "best_ask")?;
            let spread    = col_f64(&batch, "spread")?;
            let mid       = col_f64(&batch, "mid")?;
            let bid_vol   = col_f64(&batch, "bid_vol")?;
            let ask_vol   = col_f64(&batch, "ask_vol")?;
            let imbalance = col_f64(&batch, "imbalance")?;
            for i in 0..n {
                out.push(BookSnapshot {
                    ts_ns:     ts.value(i),
                    best_bid:  best_bid.value(i),
                    best_ask:  best_ask.value(i),
                    spread:    spread.value(i),
                    mid:       mid.value(i),
                    bid_vol:   bid_vol.value(i),
                    ask_vol:   ask_vol.value(i),
                    imbalance: imbalance.value(i),
                });
            }
        }
        // Parquet writer emits rows in order, but sort defensively.
        out.sort_by_key(|s| s.ts_ns);
        self.cur_rows = out;
        self.cur_idx = 0;
        self.cur_date = Some(date);
        self.n_days_loaded += 1;
        tracing::debug!(rows = self.cur_rows.len(), %date, "BookReplayActor: loaded day");
        Ok(true)
    }

    /// Roll forward to the day containing or following `target_date`. Skips
    /// missing dates. Returns false once `end_date` is exceeded.
    fn advance_to_date(&mut self, target_date: NaiveDate) -> Result<bool> {
        // Already on or past target — no-op.
        if let Some(cd) = self.cur_date {
            if cd >= target_date && self.cur_idx < self.cur_rows.len() {
                return Ok(true);
            }
        }
        let mut date = match self.cur_date {
            Some(d) if d < target_date => d + Duration::days(1),
            _ => target_date,
        };
        while date <= self.end_date {
            if self.load_day(date)? {
                return Ok(true);
            }
            date += Duration::days(1);
        }
        Ok(false)
    }

    /// Send through the watch channel every snapshot whose `ts_ns ≤ tick_ts_ns`.
    /// Handles day rollover internally.
    fn replay_until(&mut self, tick_ts_ns: i64) -> Result<()> {
        // tick_ts_ns → UTC date for the rollover check.
        let secs = tick_ts_ns / 1_000_000_000;
        let nsec = (tick_ts_ns % 1_000_000_000) as u32;
        let dt: DateTime<Utc> = Utc.timestamp_opt(secs, nsec).single()
            .ok_or_else(|| anyhow!("invalid tick ts_ns {tick_ts_ns}"))?;
        let tick_date = NaiveDate::from_ymd_opt(dt.year(), dt.month(), dt.day())
            .ok_or_else(|| anyhow!("invalid date from ts_ns {tick_ts_ns}"))?;

        // Need to ensure we have a day loaded that covers or precedes tick_date.
        // First load: jump straight to tick_date (skip backtest-start gaps).
        if self.cur_date.is_none() {
            if !self.advance_to_date(tick_date)? { return Ok(()); }
        }

        loop {
            // Drain rows from current day whose ts_ns ≤ tick_ts_ns.
            while self.cur_idx < self.cur_rows.len()
                && self.cur_rows[self.cur_idx].ts_ns <= tick_ts_ns
            {
                let snap = self.cur_rows[self.cur_idx].clone();
                let _ = self.book_tx.send(Some(snap));
                self.cur_idx += 1;
                self.n_sent += 1;
            }
            // Day exhausted but tick is still ahead — try next day.
            if self.cur_idx >= self.cur_rows.len() {
                let cur = self.cur_date.unwrap_or(self.end_date);
                if cur >= self.end_date || cur >= tick_date {
                    return Ok(());
                }
                if !self.advance_to_date(cur + Duration::days(1))? {
                    return Ok(());
                }
                continue;
            }
            // Day not exhausted; we've sent everything ≤ tick_ts_ns. Done.
            return Ok(());
        }
    }
}

impl DataActor for BookReplayActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        self.subscribe_data(parsed_tick_data_type(), None, None);
        tracing::info!(
            pair_dir = %self.pair_dir.display(),
            end_date = %self.end_date,
            "BookReplayActor started — will stream historical L2 BookSnapshots into book_tx"
        );
        Ok(())
    }

    fn on_data(&mut self, data: &CustomData) -> anyhow::Result<()> {
        if let Some(pt) = data.data.as_any().downcast_ref::<ParsedTick>() {
            let ts_ns = pt.ts_event.as_u64() as i64;
            if let Err(e) = self.replay_until(ts_ns) {
                tracing::warn!(error = %e, "BookReplayActor::replay_until");
            }
        }
        Ok(())
    }

    fn on_stop(&mut self) -> anyhow::Result<()> {
        tracing::info!(
            snapshots_sent = self.n_sent,
            days_loaded    = self.n_days_loaded,
            "BookReplayActor stopped"
        );
        Ok(())
    }
}

fn col_f64<'a>(batch: &'a arrow::record_batch::RecordBatch, name: &str) -> Result<&'a Float64Array> {
    let arr = batch.column_by_name(name)
        .ok_or_else(|| anyhow!("column {name} missing"))?;
    arr.as_any().downcast_ref::<Float64Array>()
        .ok_or_else(|| anyhow!("column {name} not Float64"))
}

fn col_i64<'a>(batch: &'a arrow::record_batch::RecordBatch, name: &str) -> Result<&'a Int64Array> {
    let arr = batch.column_by_name(name)
        .ok_or_else(|| anyhow!("column {name} missing"))?;
    arr.as_any().downcast_ref::<Int64Array>()
        .ok_or_else(|| anyhow!("column {name} not Int64"))
}

// Silence unused-import warnings if no caller uses Arc directly.
#[allow(dead_code)]
fn _force_link_arc(_: Arc<()>) {}
#[allow(dead_code)]
fn _force_link_path(_: &Path) {}
