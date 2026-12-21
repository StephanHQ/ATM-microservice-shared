/// Bybit CSV.gz → NautilusTrader ParquetDataCatalog converter.
///
/// Usage:
///   catalog_builder --symbol BTCUSD --category inverse --start 2023-01-01 --end 2024-12-31
///   catalog_builder --symbol BTCUSD --category inverse --source-dir /Volumes/ATM_project
///   catalog_builder --symbol BTCUSD --category inverse   # full history from earliest

mod pipeline;

use std::path::PathBuf;

use anyhow::bail;
use chrono::{Duration, NaiveDate, Utc};
use clap::Parser;
use nautilus_model::identifiers::InstrumentId;

use pipeline::{config::PipelineConfig, url::symbol_earliest, write, WorkSpec};

#[derive(Parser)]
#[command(name = "catalog_builder", about = "Convert Bybit CSV trades to NautilusTrader Parquet catalog")]
struct Cli {
    #[arg(long, default_value = "BTCUSD")]
    symbol: String,

    #[arg(long, default_value = "inverse", help = "inverse | linear | spot")]
    category: String,

    #[arg(long, default_value = "BYBIT")]
    venue: String,

    #[arg(long, help = "Start date YYYY-MM-DD (default: earliest available)")]
    start: Option<NaiveDate>,

    #[arg(long, help = "End date YYYY-MM-DD inclusive (default: yesterday)")]
    end: Option<NaiveDate>,

    #[arg(long, help = "Process last N days instead of --start/--end")]
    last_days: Option<i64>,

    #[arg(long, help = "Local directory of .csv.gz files (omit to download)")]
    source_dir: Option<PathBuf>,

    #[arg(long, env = "CATALOG_PATH", default_value = "/data/catalog")]
    catalog: PathBuf,

    #[arg(long, default_value_t = 1)]
    price_prec: u8,

    #[arg(long, default_value_t = 0)]
    size_prec: u8,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,catalog_builder=info".into()),
        )
        .init();

    let cli = Cli::parse();

    let today     = Utc::now().date_naive();
    let yesterday = today - Duration::days(1);

    let (start, end) = if let Some(days) = cli.last_days {
        (today - Duration::days(days), yesterday)
    } else {
        let s = cli.start.unwrap_or_else(|| symbol_earliest(&cli.symbol));
        let e = cli.end.unwrap_or(yesterday);
        (s, e)
    };

    let suffix = match cli.category.to_lowercase().as_str() {
        "inverse" => "INVERSE",
        "linear"  => "LINEAR",
        "spot"    => "SPOT",
        other => bail!("Unknown category: {other}"),
    };

    let instrument_id = format!("{}-{}.{}", cli.symbol, suffix, cli.venue);

    tracing::info!(
        symbol = %cli.symbol, category = %cli.category,
        start = %start, end = %end,
        catalog = %cli.catalog.display(),
        "catalog_builder starting",
    );

    if let Some(ref src) = cli.source_dir {
        // ── Local file ingestion ───────────────────────────────────────────
        ingest_local(&cli.symbol, &instrument_id, src, &cli.catalog, start, end,
                     cli.price_prec, cli.size_prec)?;
    } else {
        // ── Download + pipeline ────────────────────────────────────────────
        let spec = WorkSpec {
            catalog_path:  cli.catalog.clone(),
            instrument_id: instrument_id.clone(),
            symbol:        cli.symbol.clone(),
            start,
            end,
            price_prec:    cli.price_prec,
            size_prec:     cli.size_prec,
        };
        let stats = pipeline::ensure_data(spec, PipelineConfig::default()).await?;
        tracing::info!(?stats, "catalog_builder done");
    }

    Ok(())
}

/// Ingest pre-downloaded `.csv.gz` files from a local directory.
fn ingest_local(
    symbol:        &str,
    instrument_id: &str,
    source_dir:    &PathBuf,
    catalog_path:  &PathBuf,
    start:         NaiveDate,
    end:           NaiveDate,
    price_prec:    u8,
    size_prec:     u8,
) -> anyhow::Result<()> {
    let iid = InstrumentId::from(instrument_id);
    let catalog = write::open_catalog(catalog_path);
    let mut day = start;
    let mut days_written = 0usize;
    let mut ticks_total  = 0usize;

    while day <= end {
        let gz_path = source_dir.join(format!("{}{}.csv.gz", symbol, day.format("%Y-%m-%d")));
        if !gz_path.exists() {
            tracing::debug!(%day, "no local file, skipping");
            day += Duration::days(1);
            continue;
        }

        let mut day_ticks = 0usize;
        let result = pipeline::parse::parse_stream(
            &gz_path, iid, price_prec, size_prec, 32 * 1024 * 1024, day,
            |_day, chunk| {
                day_ticks += chunk.len();
                write::write_chunk(&catalog, chunk)
            },
        );

        match result {
            Ok(n) if n < 10 => tracing::warn!(%day, ticks = n, "too few ticks, skipping"),
            Ok(n) => {
                days_written += 1;
                ticks_total  += n;
                tracing::info!(%day, ticks = n, "written");
            }
            Err(e) => tracing::error!(%day, error = %e, "parse error"),
        }

        day += Duration::days(1);
    }

    tracing::info!(days_written, ticks_total, catalog = %catalog_path.display(), "local ingest done");
    Ok(())
}
