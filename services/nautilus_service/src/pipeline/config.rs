use std::time::Duration;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct PipelineConfig {
    /// Max concurrent in-flight HTTP downloads.
    pub max_download_concurrency: usize,
    /// Max concurrent CPU-bound parse workers (spawn_blocking).
    pub max_parse_concurrency: usize,
    /// Total in-memory budget for decoded TradeTick chunks (bytes).
    pub mem_budget_bytes: usize,
    /// Approximate target byte size of one parsed-tick chunk before flushing to writer.
    ///
    /// Each flushed chunk becomes its own Parquet file under the catalog. Setting this
    /// too small produces many tiny files per day (high IOPS, large metadata overhead,
    /// slow DataFusion scans). 256 MiB packs a heavy BTCUSD day (~10M ticks ≈ 1.2 GiB
    /// of TradeTicks in RAM) into ~4–5 files instead of 30–40.
    pub chunk_size_bytes: usize,
    /// Tempfile spool directory for streamed gz bodies.
    pub spool_dir: Option<std::path::PathBuf>,
    pub retry: RetryPolicy,
    pub http_connect_timeout: Duration,
    pub http_request_timeout: Duration,
    /// Minimum tick count for a day to be considered valid (skip otherwise).
    pub min_ticks_per_day: usize,
    /// Run a filename-based gap audit at startup. Days whose Parquet files don't
    /// tile the full UTC day within `integrity_slack_secs` are re-queued.
    pub integrity_check: bool,
    /// Tolerance for inter-file gaps. BTCUSD has legitimate minute-long no-trade
    /// windows in low-volume hours; 300s is conservative.
    pub integrity_slack_secs: i64,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            max_download_concurrency: 8,
            max_parse_concurrency:    num_cpus::get().max(2) / 2,
            // Sized so the writer's per-chunk Parquet files cover meaningful spans of a
            // day rather than 4-minute slivers. Must be ≥ a small multiple of
            // chunk_size_bytes to keep download/parse pipelines from stalling on the
            // mem budget; with chunk_size_bytes = 256 MiB and 8 in-flight chunks, the
            // worst case is ~2 GiB.
            mem_budget_bytes:         4 * 1024 * 1024 * 1024, // 4 GiB
            chunk_size_bytes:         256 * 1024 * 1024,      // 256 MiB
            spool_dir:                None,
            retry:                    RetryPolicy::default(),
            http_connect_timeout:     Duration::from_secs(10),
            http_request_timeout:     Duration::from_secs(600),
            min_ticks_per_day:        10,
            integrity_check:          true,
            integrity_slack_secs:     300,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub initial:      Duration,
    pub max:          Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 4,
            initial:      Duration::from_millis(250),
            max:          Duration::from_secs(30),
        }
    }
}