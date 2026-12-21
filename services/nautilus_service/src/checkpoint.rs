//! Crash-safe checkpoint for the streaming backtest.
//!
//! Records the last-completed day so a re-run after a crash or graceful
//! interrupt can pick up where it left off. The BacktestEngine itself
//! cannot be serialized — positions, cash, indicator state, jitter RNG,
//! etc. only live in memory — so resume works via *replay*: the
//! consumer loop iterates from `start_date` as usual, but the strategy
//! suppresses Redis publishes for days `<= last_completed_day` (those
//! were already published in the prior run), and the signal stream from
//! the prior run is preserved instead of being DEL'd at startup.
//!
//! The file is a single JSON object written atomically via tempfile +
//! rename. One write per completed day; sub-millisecond cost.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const CHECKPOINT_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    pub version: u32,
    pub run_id: String,
    pub config_fingerprint: String,
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
    pub last_completed_day: Option<NaiveDate>,
    pub chunks_processed: u64,
    pub total_ticks: u64,
    pub completed_at_utc: DateTime<Utc>,
    pub process_pid: u32,
    pub host: String,
}

#[derive(Debug)]
pub enum LoadResult {
    /// No checkpoint exists, or the file was unreadable / corrupt.
    Fresh,
    /// Checkpoint matches; resume by replaying days `start_date..=last_completed_day` silently.
    Resume { last_completed_day: NaiveDate, chunks_processed: u64, total_ticks: u64 },
    /// Checkpoint says `last_completed_day >= end_date` — the run is already done.
    Complete,
    /// A checkpoint exists but the config fingerprint differs — caller should treat as Fresh.
    ConfigMismatch { existing_fingerprint: String },
}

impl Checkpoint {
    pub fn new(
        run_id: String,
        config_fingerprint: String,
        start_date: NaiveDate,
        end_date: NaiveDate,
    ) -> Self {
        Self {
            version: CHECKPOINT_VERSION,
            run_id,
            config_fingerprint,
            start_date,
            end_date,
            last_completed_day: None,
            chunks_processed: 0,
            total_ticks: 0,
            completed_at_utc: Utc::now(),
            process_pid: std::process::id(),
            host: hostname().unwrap_or_else(|| "unknown".to_string()),
        }
    }

    /// Atomically write the checkpoint to `path` via tempfile + rename.
    pub fn write_atomic(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("Cannot create checkpoint dir: {}", dir.display()))?;
        }
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        let mut tmp = tempfile::NamedTempFile::new_in(dir)
            .with_context(|| format!("Cannot create tempfile in {}", dir.display()))?;
        serde_json::to_writer_pretty(&mut tmp, self)
            .context("Cannot serialize checkpoint to tempfile")?;
        use std::io::Write as _;
        tmp.as_file_mut().flush().context("Cannot flush checkpoint tempfile")?;
        tmp.as_file().sync_all().context("Cannot fsync checkpoint tempfile")?;
        tmp.persist(path)
            .with_context(|| format!("Cannot rename checkpoint into place: {}", path.display()))?;
        Ok(())
    }

    pub fn delete(path: &Path) -> Result<()> {
        if path.exists() {
            std::fs::remove_file(path)
                .with_context(|| format!("Cannot delete checkpoint: {}", path.display()))?;
        }
        Ok(())
    }

    pub fn try_load(
        path: &Path,
        expected_run_id: &str,
        expected_fingerprint: &str,
    ) -> LoadResult {
        let raw = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return LoadResult::Fresh,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "checkpoint: read failed, treating as fresh");
                return LoadResult::Fresh;
            }
        };
        let cp: Self = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "checkpoint: JSON parse failed, treating as fresh");
                return LoadResult::Fresh;
            }
        };
        if cp.version != CHECKPOINT_VERSION {
            tracing::warn!(
                path = %path.display(),
                file_version = cp.version,
                expected = CHECKPOINT_VERSION,
                "checkpoint: version mismatch, treating as fresh",
            );
            return LoadResult::Fresh;
        }
        if cp.run_id != expected_run_id || cp.config_fingerprint != expected_fingerprint {
            return LoadResult::ConfigMismatch { existing_fingerprint: cp.config_fingerprint };
        }
        match cp.last_completed_day {
            Some(d) if d >= cp.end_date => LoadResult::Complete,
            Some(d) => LoadResult::Resume {
                last_completed_day: d,
                chunks_processed: cp.chunks_processed,
                total_ticks: cp.total_ticks,
            },
            None => LoadResult::Fresh,
        }
    }
}

/// Slugify a string for use in a filename. Replaces anything non-alphanumeric
/// (other than `-` and `_`) with `_`. Keeps the result readable.
fn slug(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

/// `{strategy_id}_{label}_{instrument_id}_{start}_{end}` slugified.
/// Uniquely identifies a configured run; a config change produces a different run_id.
pub fn compute_run_id(
    strategy_id: &str,
    label: &str,
    instrument_id: &str,
    start_date: NaiveDate,
    end_date: NaiveDate,
) -> String {
    slug(&format!(
        "{strategy_id}_{label}_{instrument_id}_{start_date}_{end_date}"
    ))
}

/// Default checkpoint path: `{csv_dir}/checkpoint_{run_id}.json`.
pub fn default_checkpoint_path(csv_dir: &str, run_id: &str) -> PathBuf {
    PathBuf::from(csv_dir).join(format!("checkpoint_{run_id}.json"))
}

/// SHA256 over a canonicalised key=value list. Determinism-affecting fields only —
/// `redis_url`, `csv_path`, `chunk_days` are intentionally excluded.
pub fn compute_config_fingerprint(parts: &[(&str, &str)]) -> String {
    let mut sorted: Vec<(&str, &str)> = parts.to_vec();
    sorted.sort_by_key(|(k, _)| *k);
    let mut h = Sha256::new();
    for (k, v) in &sorted {
        h.update(k.as_bytes());
        h.update(b"=");
        h.update(v.as_bytes());
        h.update(b"\n");
    }
    format!("{:x}", h.finalize())
}

fn hostname() -> Option<String> {
    std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::env::var("HOST").ok())
}
