//! Bybit L2 orderbook history downloader + catalog writer.
//!
//! Pulls daily zipped WS-replay files from `quote-saver.bycsi.com`, an
//! undocumented but auth-free Bybit-operated CDN. Each zip contains one
//! `.data` file — newline-delimited JSON of the full
//! `orderbook.500.{SYMBOL}` WebSocket stream (one snapshot, then deltas)
//! for the entire UTC day.
//!
//! **Coverage observed (probed 2026-05-16):**
//!   - inverse + linear perps + spot, all 6 of our trading pairs OK
//!   - Earliest day: ~2023-02-01
//!   - Latest day:   ~2025-08-20  (Bybit stopped publishing after this)
//!   - Depth:        ob500 only
//!
//! # Operating modes
//!
//! 1. **Download-only** (default): pull zips into `--out`.
//! 2. **Download + catalog** (`--catalog DIR`): after each zip download,
//!    stream-parse it, fold the WS event stream into a live L2 state,
//!    emit one row every `--downsample-ms` milliseconds with `BookSnapshot`
//!    semantics (best bid/ask, top-K bid/ask vol sums, imbalance), and
//!    append to `{catalog}/data/book/{category}/{symbol}/{date}.parquet`.
//!    Output schema is byte-compatible with [`strategy_core::book_snapshot::BookSnapshot`].
//! 3. **Catalog + auto-delete zips** (`--catalog DIR --delete-zip-after-parse`):
//!    same as (2) but the zip is removed after a successful Parquet write.
//!    Keeps cache disk usage low for the full 6-pair × 2.5-year ingest
//!    (~85 GB Parquet vs ~560 GB raw zips).
//!
//! # CLI
//!
//! ```text
//! bybit_orderbook_downloader \
//!     --symbol BTCUSD --category inverse \
//!     --start 2024-01-01 --end 2024-01-31 \
//!     --out /Volumes/ATM_project/bybit_orderbook_zips \
//!     --catalog /Volumes/ATM_project/nautilus_catalog \
//!     --depth 10 --downsample-ms 100 \
//!     --delete-zip-after-parse
//! ```
//!
//! Resumable: skips dates whose Parquet output already exists (or, in
//! download-only mode, whose zip already exists).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use chrono::{Duration as ChronoDuration, NaiveDate};
use clap::Parser;
use futures_util::StreamExt;
use rand::Rng;
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;
use tracing::{debug, info, warn};

const CDN_BASE: &str = "https://quote-saver.bycsi.com/orderbook";

#[derive(Parser)]
#[command(
    name = "bybit_orderbook_downloader",
    about = "Download Bybit L2 orderbook history zips from quote-saver.bycsi.com (no auth required)."
)]
struct Cli {
    /// Bybit instrument symbol (e.g. BTCUSD, SOLUSDT).
    #[arg(long)]
    symbol: String,

    /// Bybit product category: inverse | linear | spot.
    #[arg(long, default_value = "inverse")]
    category: String,

    /// Start date (YYYY-MM-DD). Default: 2023-02-01 (earliest observed).
    #[arg(long, default_value = "2023-02-01")]
    start: NaiveDate,

    /// End date inclusive (YYYY-MM-DD). Default: 2025-08-20 (latest observed).
    #[arg(long, default_value = "2025-08-20")]
    end: NaiveDate,

    /// Output directory. Zips written as `{out}/{category}/{symbol}/{YYYY-MM-DD}_{symbol}_ob500.data.zip`.
    #[arg(long, env = "BYBIT_OB_ZIP_DIR", default_value = "/Volumes/ATM_project/bybit_orderbook_zips")]
    out: PathBuf,

    /// Maximum concurrent HTTP downloads (be gentle on the CDN).
    #[arg(long, default_value_t = 4)]
    concurrency: usize,

    /// Max retry attempts per day on transient errors (5xx, 429, 403, network).
    #[arg(long, default_value_t = 4)]
    max_attempts: u32,

    /// If set, after each zip download stream-parse it and write a Parquet
    /// of downsampled BookSnapshot rows under `{catalog}/data/book/{category}/{symbol}/`.
    #[arg(long, env = "BYBIT_OB_CATALOG_DIR")]
    catalog: Option<PathBuf>,

    /// Top-K levels to sum into `bid_vol` / `ask_vol` (mirrors live
    /// OrderBookSnapshotActor's `depth` config). Only used with --catalog.
    #[arg(long, default_value_t = 10)]
    depth: usize,

    /// Emit one BookSnapshot row every N milliseconds of WS time.
    /// Lower = bigger Parquet + finer L2 detection; higher = cheaper.
    #[arg(long, default_value_t = 100)]
    downsample_ms: u64,

    /// Delete the zip after a successful Parquet write (saves ~85% disk).
    /// Has no effect in download-only mode.
    #[arg(long, default_value_t = false)]
    delete_zip_after_parse: bool,
}

#[derive(Default, Debug)]
struct Stats {
    days_downloaded: usize,
    days_skipped: usize,
    days_missing: usize,
    days_failed: usize,
    days_parquet_written: usize,
    days_parquet_skipped: usize,
    bytes_dl: u64,
    rows_written: u64,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,bybit_orderbook_downloader=info".into()),
        )
        .init();

    let cli = Cli::parse();
    if cli.start > cli.end {
        return Err(anyhow!("--start must be ≤ --end"));
    }
    let category = match cli.category.to_lowercase().as_str() {
        c @ ("inverse" | "linear" | "spot") => c.to_string(),
        other => return Err(anyhow!("Unknown category: {other} (expected inverse|linear|spot)")),
    };

    // Per-pair output directory.
    let pair_dir = cli.out.join(&category).join(&cli.symbol);
    tokio::fs::create_dir_all(&pair_dir).await?;

    let client = reqwest::Client::builder()
        .user_agent(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 \
             (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36",
        )
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))   // big zips → generous timeout
        .pool_max_idle_per_host(cli.concurrency)
        .gzip(false)
        .build()?;

    info!(
        category = %category,
        symbol   = %cli.symbol,
        start    = %cli.start,
        end      = %cli.end,
        out      = %pair_dir.display(),
        concurrency = cli.concurrency,
        "bybit_orderbook_downloader starting"
    );

    let dates: Vec<NaiveDate> = std::iter::successors(Some(cli.start), |d| {
        let nxt = *d + ChronoDuration::days(1);
        if nxt > cli.end { None } else { Some(nxt) }
    })
    .chain(std::iter::once(cli.end))
    .collect::<std::collections::BTreeSet<_>>()
    .into_iter()
    .collect();

    let stats = Arc::new(tokio::sync::Mutex::new(Stats::default()));
    let sem = Arc::new(Semaphore::new(cli.concurrency));
    let mut tasks = tokio::task::JoinSet::new();

    // Output Parquet dir per pair (created up-front so spawned tasks can
    // race into it without each calling create_dir_all).
    let catalog_pair_dir = if let Some(c) = &cli.catalog {
        let d = c.join("data").join("book").join(&category).join(&cli.symbol);
        tokio::fs::create_dir_all(&d).await?;
        Some(d)
    } else { None };

    for date in dates {
        // Resume gate (Parquet-first): if the Parquet for this date already
        // exists, there's nothing to do — skip download entirely.
        if let Some(d) = &catalog_pair_dir {
            if parquet_path_for(d, date).exists() {
                let mut s = stats.lock().await;
                s.days_parquet_skipped += 1;
                continue;
            }
        }
        let permit = sem.clone().acquire_owned().await.unwrap();
        let client       = client.clone();
        let pair_dir     = pair_dir.clone();
        let cat_pair_dir = catalog_pair_dir.clone();
        let symbol       = cli.symbol.clone();
        let category     = category.clone();
        let max_atts     = cli.max_attempts;
        let depth        = cli.depth;
        let ds_ms        = cli.downsample_ms;
        let delete_zip   = cli.delete_zip_after_parse;
        let stats        = stats.clone();
        tasks.spawn(async move {
            let _p = permit;
            let zip_path = day_path(&pair_dir, &symbol, date);
            let outcome = fetch_one_day(&client, &category, &symbol, date, &pair_dir, max_atts).await;
            let mut s = stats.lock().await;
            let downloaded = match outcome {
                Ok(FetchOutcome::Downloaded(bytes)) => {
                    s.days_downloaded += 1;
                    s.bytes_dl += bytes;
                    true
                }
                Ok(FetchOutcome::AlreadyPresent) => { s.days_skipped += 1; true }
                Ok(FetchOutcome::NotAvailable)   => { s.days_missing += 1; false }
                Err(e) => {
                    warn!(date = %date, error = %e, "permanent fetch failure");
                    s.days_failed += 1;
                    false
                }
            };
            drop(s);
            if !downloaded { return; }
            if let Some(out_dir) = cat_pair_dir.as_ref() {
                // Stream-parse the zip → Parquet on a blocking thread; both
                // zip decompression and Parquet write are CPU-bound.
                let zip_clone = zip_path.clone();
                let out_clone = out_dir.clone();
                let sym_clone = symbol.clone();
                let res = tokio::task::spawn_blocking(move || {
                    parse_zip_to_parquet(&zip_clone, &out_clone, &sym_clone, date, depth, ds_ms)
                }).await.expect("parse task panicked");
                let mut s = stats.lock().await;
                match res {
                    Ok(rows) => {
                        s.days_parquet_written += 1;
                        s.rows_written += rows;
                        info!(date = %date, rows, "parquet written");
                        if delete_zip {
                            if let Err(e) = std::fs::remove_file(&zip_path) {
                                warn!(date = %date, error = %e, "could not delete zip");
                            }
                        }
                    }
                    Err(e) => warn!(date = %date, error = %e, "parquet write failed"),
                }
            }
        });
    }
    while let Some(_) = tasks.join_next().await {}

    let s = stats.lock().await;
    info!(stats = ?*s, "bybit_orderbook_downloader done");
    Ok(())
}

enum FetchOutcome {
    Downloaded(u64),
    AlreadyPresent,
    /// 404 — Bybit never published this date for this symbol.
    NotAvailable,
}

fn day_url(category: &str, symbol: &str, date: NaiveDate) -> String {
    format!(
        "{CDN_BASE}/{category}/{symbol}/{date}_{symbol}_ob500.data.zip",
        date = date.format("%Y-%m-%d"),
    )
}

fn day_path(pair_dir: &Path, symbol: &str, date: NaiveDate) -> PathBuf {
    pair_dir.join(format!("{}_{symbol}_ob500.data.zip", date.format("%Y-%m-%d")))
}

async fn fetch_one_day(
    client:    &reqwest::Client,
    category:  &str,
    symbol:    &str,
    date:      NaiveDate,
    pair_dir:  &Path,
    max_atts:  u32,
) -> Result<FetchOutcome> {
    let dst = day_path(pair_dir, symbol, date);
    if dst.exists() {
        debug!(%date, "already cached");
        return Ok(FetchOutcome::AlreadyPresent);
    }
    let url = day_url(category, symbol, date);

    let mut delay = Duration::from_millis(500);
    let mut attempt = 0u32;
    loop {
        match try_fetch(client, &url, &dst).await {
            Ok(o) => return Ok(o),
            Err(Transient(msg)) if attempt + 1 < max_atts => {
                attempt += 1;
                let jitter: f64 = rand::thread_rng().gen_range(-0.25..=0.25);
                let sleep = mul_dur(delay, 1.0 + jitter);
                warn!(%date, attempt, error = %msg, sleep_ms = sleep.as_millis() as u64, "transient — retrying");
                tokio::time::sleep(sleep).await;
                delay = (delay * 2).min(Duration::from_secs(30));
            }
            Err(Transient(msg)) => {
                return Err(anyhow!("{msg} (after {} attempts)", attempt + 1));
            }
            Err(Permanent(msg)) => return Err(anyhow!(msg)),
        }
    }
}

enum FetchErr {
    Transient(String),
    Permanent(String),
}
use FetchErr::*;

async fn try_fetch(
    client: &reqwest::Client,
    url:    &str,
    dst:    &Path,
) -> Result<FetchOutcome, FetchErr> {
    let resp = client.get(url).send().await.map_err(|e| classify(&e))?;
    let status = resp.status();
    if status.as_u16() == 404 {
        return Ok(FetchOutcome::NotAvailable);
    }
    if status.is_server_error() || status.as_u16() == 429 || status.as_u16() == 403 {
        return Err(Transient(format!("HTTP {status}")));
    }
    if !status.is_success() {
        return Err(Permanent(format!("HTTP {status} for {url}")));
    }

    // Stream to a tempfile in the same dir, then rename — never leave a
    // partial .zip in the cache (next run would skip it as "already present").
    let tmp = dst.with_extension("zip.partial");
    let mut f = tokio::fs::File::create(&tmp)
        .await
        .map_err(|e| Transient(format!("create tempfile: {e}")))?;
    let mut total: u64 = 0;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| classify(&e))?;
        total += chunk.len() as u64;
        f.write_all(&chunk)
            .await
            .map_err(|e| Transient(format!("write: {e}")))?;
    }
    f.flush().await.map_err(|e| Transient(format!("flush: {e}")))?;
    drop(f);
    tokio::fs::rename(&tmp, dst).await
        .map_err(|e| Transient(format!("rename: {e}")))?;
    info!(date = %dst.file_name().unwrap().to_string_lossy(), bytes = total, "downloaded");
    Ok(FetchOutcome::Downloaded(total))
}

fn classify(e: &reqwest::Error) -> FetchErr {
    if e.is_timeout() || e.is_connect() || e.is_request() {
        Transient(e.to_string())
    } else {
        Permanent(e.to_string())
    }
}

fn mul_dur(d: Duration, f: f64) -> Duration {
    let ns = (d.as_nanos() as f64 * f).max(0.0) as u128;
    Duration::from_nanos(ns.min(u64::MAX as u128) as u64)
}

#[allow(dead_code)]
fn _force_link_chrono(_d: ChronoDuration) {}

// ═══════════════════════════════════════════════════════════════════════
// Zip → Parquet pipeline (Stage 2)
// ═══════════════════════════════════════════════════════════════════════
//
// Each daily zip from quote-saver.bycsi.com is ~100 MB compressed →
// ~600 MB raw JSONL of the WS `orderbook.500.{SYMBOL}` topic. Each line
// is either a `snapshot` (replaces the whole book) or `delta` (mutates
// individual levels; size==0 removes a level).
//
// The pipeline:
//   1. open zip, locate the single .data entry, wrap in BufReader
//   2. line-by-line: deserialise → fold into LiveBook (BTreeMap state)
//   3. on each fold, check if `downsample_ms` has elapsed since last
//      emit → write one BookSnapshot row to in-memory buffers
//   4. after all lines consumed, flush buffers to a single Parquet file
//      `{out_dir}/{date}.parquet`, written via tempfile + rename for
//      atomic resumability.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::sync::Arc as StdArc;

use arrow::array::{Float64Array, Int64Array};
use arrow::datatypes::{DataType, Field, Schema};
use arrow::record_batch::RecordBatch;
use ordered_float::OrderedFloat;
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;
use serde::Deserialize;

/// Output Parquet schema — one row per emitted downsampled snapshot.
/// Mirrors `strategy_core::book_snapshot::BookSnapshot` 1:1.
fn book_schema() -> StdArc<Schema> {
    StdArc::new(Schema::new(vec![
        Field::new("ts_ns",     DataType::Int64,   false),
        Field::new("best_bid",  DataType::Float64, false),
        Field::new("best_ask",  DataType::Float64, false),
        Field::new("spread",    DataType::Float64, false),
        Field::new("mid",       DataType::Float64, false),
        Field::new("bid_vol",   DataType::Float64, false),
        Field::new("ask_vol",   DataType::Float64, false),
        Field::new("imbalance", DataType::Float64, false),
    ]))
}

fn parquet_path_for(out_dir: &Path, date: NaiveDate) -> PathBuf {
    out_dir.join(format!("{}.parquet", date.format("%Y-%m-%d")))
}

#[derive(Deserialize)]
struct BybitBookMsg {
    #[serde(rename = "type")] msg_type: String,
    ts: i64, // ms
    data: BookData,
}

#[derive(Deserialize)]
struct BookData {
    /// `[[price_str, size_str], ...]`. Snapshot = full book; delta =
    /// changed levels (size == "0" → remove).
    #[serde(default)] b: Vec<[String; 2]>,
    #[serde(default)] a: Vec<[String; 2]>,
}

/// Live L2 state. Bids keyed by price (we iterate `.rev()` for top-K).
/// `OrderedFloat` because f64 isn't Ord.
#[derive(Default)]
struct LiveBook {
    bids: BTreeMap<OrderedFloat<f64>, f64>,
    asks: BTreeMap<OrderedFloat<f64>, f64>,
}

impl LiveBook {
    fn apply_snapshot(&mut self, d: &BookData) {
        self.bids.clear();
        self.asks.clear();
        for [p, s] in &d.b {
            if let (Ok(pp), Ok(ss)) = (p.parse::<f64>(), s.parse::<f64>()) {
                if ss > 0.0 { self.bids.insert(OrderedFloat(pp), ss); }
            }
        }
        for [p, s] in &d.a {
            if let (Ok(pp), Ok(ss)) = (p.parse::<f64>(), s.parse::<f64>()) {
                if ss > 0.0 { self.asks.insert(OrderedFloat(pp), ss); }
            }
        }
    }
    fn apply_delta(&mut self, d: &BookData) {
        for [p, s] in &d.b {
            if let (Ok(pp), Ok(ss)) = (p.parse::<f64>(), s.parse::<f64>()) {
                let k = OrderedFloat(pp);
                if ss == 0.0 { self.bids.remove(&k); } else { self.bids.insert(k, ss); }
            }
        }
        for [p, s] in &d.a {
            if let (Ok(pp), Ok(ss)) = (p.parse::<f64>(), s.parse::<f64>()) {
                let k = OrderedFloat(pp);
                if ss == 0.0 { self.asks.remove(&k); } else { self.asks.insert(k, ss); }
            }
        }
    }
    /// Project to BookSnapshot tuple at depth K. Returns None until both
    /// sides have at least one level (early-of-day before the initial
    /// snapshot is applied).
    fn snapshot(&self, ts_ns: i64, k: usize) -> Option<(i64, f64, f64, f64, f64, f64, f64, f64)> {
        let best_bid = self.bids.iter().next_back().map(|(p, _)| p.into_inner())?;
        let best_ask = self.asks.iter().next().map(|(p, _)| p.into_inner())?;
        let bid_vol: f64 = self.bids.iter().rev().take(k).map(|(_, v)| *v).sum();
        let ask_vol: f64 = self.asks.iter().take(k).map(|(_, v)| *v).sum();
        let spread = best_ask - best_bid;
        let mid    = (best_bid + best_ask) * 0.5;
        let tot    = bid_vol + ask_vol;
        let imb    = if tot > 0.0 { (bid_vol - ask_vol) / tot } else { 0.0 };
        Some((ts_ns, best_bid, best_ask, spread, mid, bid_vol, ask_vol, imb))
    }
}

fn parse_zip_to_parquet(
    zip_path:      &Path,
    out_dir:       &Path,
    _symbol:       &str,
    date:          NaiveDate,
    depth:         usize,
    downsample_ms: u64,
) -> Result<u64> {
    let zip_file = File::open(zip_path)?;
    let mut archive = zip::ZipArchive::new(zip_file)?;
    if archive.len() != 1 {
        return Err(anyhow!("expected single-entry zip, got {} entries", archive.len()));
    }
    let entry = archive.by_index(0)?;
    let rdr = BufReader::with_capacity(8 * 1024 * 1024, entry);

    let mut book = LiveBook::default();
    // 0 sentinel: any real WS timestamp (ms since 1970 ≈ 1.7e12) is >>
    // downsample_ms, so the first message always passes the gate.
    // Using i64::MIN would overflow on the first subtraction.
    let mut last_emit_ms: i64 = 0;

    // Columnar accumulators (Float64Array builders).
    let mut col_ts:        Vec<i64> = Vec::with_capacity(1_000_000);
    let mut col_best_bid:  Vec<f64> = Vec::with_capacity(1_000_000);
    let mut col_best_ask:  Vec<f64> = Vec::with_capacity(1_000_000);
    let mut col_spread:    Vec<f64> = Vec::with_capacity(1_000_000);
    let mut col_mid:       Vec<f64> = Vec::with_capacity(1_000_000);
    let mut col_bid_vol:   Vec<f64> = Vec::with_capacity(1_000_000);
    let mut col_ask_vol:   Vec<f64> = Vec::with_capacity(1_000_000);
    let mut col_imbalance: Vec<f64> = Vec::with_capacity(1_000_000);

    // Debug counters (temporary — confirm pipeline reaches each stage).
    let mut n_lines = 0u64;
    let mut n_parsed = 0u64;
    let mut n_parse_err = 0u64;
    let mut n_snap = 0u64;
    let mut n_delta = 0u64;
    let mut n_other = 0u64;
    let mut n_gate_skip = 0u64;
    let mut n_snapshot_none = 0u64;
    let mut first_parse_err: Option<String> = None;
    for line in rdr.lines() {
        n_lines += 1;
        let line = match line { Ok(l) => l, Err(_) => continue };
        if line.is_empty() { continue; }
        let msg: BybitBookMsg = match serde_json::from_str(&line) {
            Ok(m) => { n_parsed += 1; m },
            Err(e) => {
                n_parse_err += 1;
                if first_parse_err.is_none() { first_parse_err = Some(format!("{e}")); }
                continue;
            }
        };
        match msg.msg_type.as_str() {
            "snapshot" => { n_snap += 1; book.apply_snapshot(&msg.data) },
            "delta"    => { n_delta += 1; book.apply_delta(&msg.data) },
            _          => { n_other += 1; continue },
        }
        // Downsample gate: only emit when the WS clock has advanced past
        // last_emit + downsample_ms. The first event always emits.
        if msg.ts - last_emit_ms < downsample_ms as i64 { n_gate_skip += 1; continue; }
        let ts_ns = msg.ts * 1_000_000;
        match book.snapshot(ts_ns, depth) {
            Some((ts, bb, ba, sp, md, bv, av, im)) => {
                col_ts.push(ts);
                col_best_bid.push(bb);
                col_best_ask.push(ba);
                col_spread.push(sp);
                col_mid.push(md);
                col_bid_vol.push(bv);
                col_ask_vol.push(av);
                col_imbalance.push(im);
                last_emit_ms = msg.ts;
            }
            None => { n_snapshot_none += 1; }
        }
    }
    tracing::info!(
        n_lines, n_parsed, n_parse_err, n_snap, n_delta, n_other,
        n_gate_skip, n_snapshot_none,
        rows = col_ts.len(),
        bids_now = book.bids.len(),
        asks_now = book.asks.len(),
        first_parse_err = first_parse_err.as_deref().unwrap_or(""),
        "parse stats"
    );

    let rows = col_ts.len() as u64;
    if rows == 0 {
        return Err(anyhow!("zip parsed but no snapshot rows emitted — empty or malformed?"));
    }

    let schema = book_schema();
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            StdArc::new(Int64Array::from(col_ts)),
            StdArc::new(Float64Array::from(col_best_bid)),
            StdArc::new(Float64Array::from(col_best_ask)),
            StdArc::new(Float64Array::from(col_spread)),
            StdArc::new(Float64Array::from(col_mid)),
            StdArc::new(Float64Array::from(col_bid_vol)),
            StdArc::new(Float64Array::from(col_ask_vol)),
            StdArc::new(Float64Array::from(col_imbalance)),
        ],
    )?;

    let final_path = parquet_path_for(out_dir, date);
    let tmp_path = final_path.with_extension("parquet.partial");
    let f = File::create(&tmp_path)?;
    let props = WriterProperties::builder()
        .set_compression(Compression::ZSTD(parquet::basic::ZstdLevel::try_new(3)?))
        .build();
    let mut writer = ArrowWriter::try_new(f, schema, Some(props))?;
    writer.write(&batch)?;
    writer.close()?;
    std::fs::rename(&tmp_path, &final_path)?;
    Ok(rows)
}
