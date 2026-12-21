pub mod budget;
pub mod config;
pub mod discovery;
pub mod download;
pub mod http;
pub mod integrity;
pub mod parse;
pub mod url;
pub mod write;

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use chrono::{Duration, NaiveDate, Utc};
use nautilus_model::data::TradeTick;
use nautilus_model::identifiers::InstrumentId;
use tokio::sync::{mpsc, Semaphore};
use tracing::{error, info};

use self::config::PipelineConfig;
use self::download::{fetch_day, FetchOutcome};

pub struct WorkSpec {
    pub catalog_path:  PathBuf,
    pub instrument_id: String,
    pub symbol:        String,
    pub start:         NaiveDate,
    pub end:           NaiveDate,
    pub price_prec:    u8,
    pub size_prec:     u8,
}

#[derive(Debug, Default)]
pub struct Stats {
    pub days_written:  usize,
    pub days_missing:  usize,
    pub days_failed:   usize,
    pub ticks_written: usize,
    pub bytes_dl:      u64,
}

/// Single entry point: ensure the catalog has every available day in
/// `[spec.start, spec.end]`.
pub async fn ensure_data(spec: WorkSpec, cfg: PipelineConfig) -> Result<Stats> {
    let today = Utc::now().date_naive();
    let end   = spec.end.min(today - Duration::days(1));
    if spec.start > end {
        return Ok(Stats::default());
    }

    let have = discovery::covered_days(&spec.catalog_path, &spec.instrument_id);

    // Re-queue any "covered" days whose Parquet files don't tile the full UTC day
    // within the configured slack. Skipped if integrity_check is off.
    let suspect: HashSet<NaiveDate> = if cfg.integrity_check {
        integrity::audit_range(
            &spec.catalog_path,
            &spec.instrument_id,
            spec.start,
            end,
            cfg.integrity_slack_secs,
        )
    } else {
        HashSet::new()
    };

    let missing: VecDeque<NaiveDate> = {
        let mut v = VecDeque::new();
        let mut day = spec.start;
        while day <= end {
            if !have.contains(&day) || suspect.contains(&day) {
                v.push_back(day);
            }
            day += Duration::days(1);
        }
        v
    };

    if missing.is_empty() {
        info!(symbol = %spec.symbol, "catalog up to date");
        return Ok(Stats::default());
    }

    let total = missing.len();
    info!(
        symbol = %spec.symbol, total,
        start = %spec.start, end = %end,
        dl = cfg.max_download_concurrency,
        parse = cfg.max_parse_concurrency,
        mem_mb = cfg.mem_budget_bytes / (1024 * 1024),
        "starting pipeline",
    );

    // ── Resources ─────────────────────────────────────────────────────────
    let client    = http::build_client(cfg.http_connect_timeout, cfg.http_request_timeout)?;
    let dl_sem    = Arc::new(Semaphore::new(cfg.max_download_concurrency));
    let parse_sem = Arc::new(Semaphore::new(cfg.max_parse_concurrency));
    let cfg       = Arc::new(cfg);
    let iid       = InstrumentId::from(spec.instrument_id.as_str());
    let price_prec = spec.price_prec;
    let size_prec  = spec.size_prec;

    // ── Channels ──────────────────────────────────────────────────────────
    // The parse→download channel stays async (producers are tokio tasks).
    // The parse→write channel uses a *std* sync_channel so the write callback
    // inside spawn_blocking can send without needing Handle::block_on, and the
    // writer thread can run completely outside any tokio runtime context.
    // This avoids "Cannot start a runtime from within a runtime" when
    // write_chunk → execute_async → get_runtime().block_on() is called from
    // a thread that already has a tokio runtime context set.
    let (parse_tx, mut parse_rx) =
        mpsc::channel::<(NaiveDate, tempfile::NamedTempFile)>(cfg.max_download_concurrency * 2);
    let (write_tx, write_rx) =
        std::sync::mpsc::sync_channel::<(NaiveDate, Vec<TradeTick>)>(cfg.max_parse_concurrency * 2);

    // ── Stage 1: download orchestrator ────────────────────────────────────
    let dl_handle = {
        let client   = client.clone();
        let dl_sem   = dl_sem.clone();
        let cfg      = cfg.clone();
        let symbol   = spec.symbol.clone();
        let parse_tx = parse_tx.clone();
        let mut missing = missing;
        tokio::spawn(async move {
            let mut tasks = tokio::task::JoinSet::new();
            while let Some(day) = missing.pop_front() {
                let permit   = dl_sem.clone().acquire_owned().await.expect("dl sem closed");
                let client   = client.clone();
                let cfg      = cfg.clone();
                let symbol   = symbol.clone();
                let parse_tx = parse_tx.clone();
                tasks.spawn(async move {
                    let _permit = permit;
                    let result = fetch_day(
                        &client,
                        &symbol,
                        day,
                        &cfg.retry,
                        cfg.spool_dir.as_ref(),
                    )
                    .await;
                    match result {
                        Ok(FetchOutcome::Spooled { tmp, compressed_bytes }) => {
                            tracing::debug!(%day, bytes = compressed_bytes, "downloaded");
                            let _ = parse_tx.send((day, tmp)).await;
                            DayResult::Downloaded(compressed_bytes)
                        }
                        Ok(FetchOutcome::NotAvailable) => DayResult::NotAvailable(day),
                        Err(e) => {
                            error!(symbol = %symbol, %day, error = %e, "download failed");
                            DayResult::Failed(day)
                        }
                    }
                });
            }
            let mut bytes_dl     = 0u64;
            let mut days_missing = 0usize;
            let mut days_failed  = 0usize;
            while let Some(res) = tasks.join_next().await {
                match res {
                    Ok(DayResult::Downloaded(b))   => { bytes_dl     += b; }
                    Ok(DayResult::NotAvailable(_))  => { days_missing += 1; }
                    Ok(DayResult::Failed(_))        => { days_failed  += 1; }
                    Err(e) => {
                        error!(error = %e, "download task panicked");
                        days_failed += 1;
                    }
                }
            }
            drop(parse_tx);
            (bytes_dl, days_missing, days_failed)
        })
    };
    drop(parse_tx);

    // ── Stage 2: parse orchestrator ───────────────────────────────────────
    let parse_handle = {
        let parse_sem = parse_sem.clone();
        let cfg       = cfg.clone();
        let write_tx  = write_tx.clone();
        tokio::spawn(async move {
            let mut tasks = tokio::task::JoinSet::new();
            while let Some((day, tmp)) = parse_rx.recv().await {
                let permit   = parse_sem.clone().acquire_owned().await.expect("parse sem closed");
                let cfg      = cfg.clone();
                let write_tx = write_tx.clone();
                tasks.spawn(async move {
                    let _permit = permit;
                    let path   = tmp.path().to_path_buf();
                    let cfg2   = cfg.clone();
                    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<usize> {
                        parse::parse_stream(
                            &path,
                            iid,
                            price_prec,
                            size_prec,
                            cfg2.chunk_size_bytes,
                            day,
                            |day, chunk| {
                                // SyncSender::send blocks when the channel is full,
                                // providing backpressure without needing a runtime.
                                let _ = write_tx.send((day, chunk));
                                Ok(())
                            },
                        )
                    })
                    .await;
                    drop(tmp); // tempfile deleted here
                    match result {
                        Ok(Ok(n))  => Ok((day, n)),
                        Ok(Err(e)) => { error!(%day, error = %e, "parse failed"); Err(day) }
                        Err(e)     => { error!(%day, error = %e, "parse panicked"); Err(day) }
                    }
                });
            }
            let mut total_ticks  = 0usize;
            let mut parse_failed = 0usize;
            while let Some(res) = tasks.join_next().await {
                match res {
                    Ok(Ok((_d, n))) => total_ticks  += n,
                    Ok(Err(_d))     => parse_failed += 1,
                    Err(e) => {
                        error!(error = %e, "parse joinset");
                        parse_failed += 1;
                    }
                }
            }
            drop(write_tx);
            (total_ticks, parse_failed)
        })
    };
    drop(write_tx);

    // ── Stage 3: writer (plain OS thread, no tokio runtime context) ──────────
    // write::write_chunk → catalog.write_to_parquet → execute_async → get_runtime().block_on().
    // That call chain creates (or reuses) Nautilus's own static multi-thread runtime.
    // It panics if any other runtime context is active on the calling thread, so the
    // writer must run on a thread that has never entered a tokio runtime.
    let catalog_path  = spec.catalog_path.clone();
    let writer_handle = std::thread::Builder::new()
        .name("pipeline-writer".into())
        .spawn(move || -> Result<usize> {
            let catalog = write::open_catalog(&catalog_path);
            let mut written_chunks = 0usize;
            while let Ok((day, chunk)) = write_rx.recv() {
                let n = chunk.len();
                match write::write_chunk(&catalog, chunk) {
                    Ok(()) => {
                        written_chunks += 1;
                        if written_chunks % 8 == 0 {
                            info!(%day, chunks = written_chunks, last_n = n, "writer progress");
                        }
                    }
                    Err(e) => error!(%day, error = %e, "write failed"),
                }
            }
            Ok(written_chunks)
        })?;

    // ── Join all stages ───────────────────────────────────────────────────
    let (bytes_dl, days_missing, days_failed) = dl_handle
        .await
        .map_err(|e| anyhow::anyhow!("download orchestrator: {e}"))?;
    let (ticks_written, parse_failed) = parse_handle
        .await
        .map_err(|e| anyhow::anyhow!("parse orchestrator: {e}"))?;
    let _written_chunks = writer_handle
        .join()
        .map_err(|_| anyhow::anyhow!("writer thread panicked"))??;

    let stats = Stats {
        days_written:  total - days_missing - days_failed - parse_failed,
        days_missing,
        days_failed:   days_failed + parse_failed,
        ticks_written,
        bytes_dl,
    };
    info!(symbol = %spec.symbol, ?stats, "pipeline complete");
    Ok(stats)
}

enum DayResult {
    Downloaded(u64),
    NotAvailable(NaiveDate),
    Failed(NaiveDate),
}
