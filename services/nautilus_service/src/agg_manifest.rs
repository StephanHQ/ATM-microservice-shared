/// Aggregation manifest — written by historical_aggregator after a successful run,
/// read by backtest_runner to verify coverage and FSM hash before loading data.
use std::path::{Path, PathBuf};

use anyhow::Context as _;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

/// Hash of profile.rs + session.rs at the time the binary was compiled.
/// Embedded by build.rs via `cargo:rustc-env`.
const CURRENT_FSM_HASH: &str = env!("AGGREGATOR_FSM_HASH");

#[derive(Debug, Serialize, Deserialize)]
pub struct AggManifest {
    // ── required fields (must be present for coverage/hash checks) ────────
    pub instrument_id: String,
    pub covered_start: String,
    pub covered_end: String,
    pub session_kinds: String,
    pub price_tick: f64,
    pub fsm_hash: String,
    // ── optional fields (defaulted for backward-compat with older manifests) ──
    #[serde(default)]
    pub profile_interval_ms: i64,
    // ── event counts (diagnostic only, default 0) ─────────────────────────
    #[serde(default)]
    pub npocs_written: u64,
    #[serde(default)]
    pub npocs_invalidated: u64,
    #[serde(default)]
    pub npocs_active_eod: u64,
    #[serde(default)]
    pub uos_written: u64,
    #[serde(default)]
    pub uos_invalidated: u64,
    #[serde(default)]
    pub uos_active_eod: u64,
    #[serde(default)]
    pub sps_written: u64,
    #[serde(default)]
    pub sps_invalidated: u64,
    #[serde(default)]
    pub sps_active_eod: u64,
    #[serde(default)]
    pub profile_snapshots: u64,
    #[serde(default)]
    pub daily_profiles_written: u64,
}

// ─── Checkpoint types ─────────────────────────────────────────────────────────

/// Per-month checkpoint written by the aggregator at each monthly batch flush
/// and at end-of-run. Lets future incremental runs seed active NPOC/UO state
/// instead of re-processing from scratch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AggCheckpoint {
    /// FSM hash of the binary that wrote this checkpoint.
    pub fsm_hash: String,
    /// Last complete month covered, "YYYY-MM".
    pub month: String,
    pub active_pocs: Vec<CheckpointPoc>,
    pub active_uos: Vec<CheckpointUo>,
}

/// Serializable mirror of `TrackedPoc` in historical_aggregator/main.rs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointPoc {
    pub price: f64,
    pub kind: String,
    pub formed_ts: u64,
}

/// Serializable mirror of `TrackedUo` in historical_aggregator/main.rs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointUo {
    pub price: f64,
    pub kind: String,
    pub formed_ts: u64,
}

// ─── Path helpers ─────────────────────────────────────────────────────────────

/// Path for a per-month checkpoint:
/// `{catalog}/agg_meta/{instrument_id_safe}/{YYYY-MM}.checkpoint.json`
pub fn checkpoint_path(catalog: &Path, instrument_id: &str, month: &str) -> PathBuf {
    let safe = instrument_id.replace(['/', '.', ':'], "_");
    catalog
        .join("agg_meta")
        .join(&safe)
        .join(format!("{month}.checkpoint.json"))
}

fn manifest_path(catalog: &Path, instrument_id: &str) -> std::path::PathBuf {
    // Replace characters that are unsafe in filenames.
    let safe = instrument_id.replace(['/', '.', ':'], "_");
    catalog.join("agg_meta").join(format!("{safe}.json"))
}

/// Counts of events emitted during an aggregator run.
#[derive(Debug, Default)]
pub struct AggStats {
    pub npocs_written: u64,
    pub npocs_invalidated: u64,
    pub npocs_active_eod: u64,
    pub uos_written: u64,
    pub uos_invalidated: u64,
    pub uos_active_eod: u64,
    pub sps_written: u64,
    pub sps_invalidated: u64,
    pub sps_active_eod: u64,
    pub profile_snapshots: u64,
    pub daily_profiles_written: u64,
}

/// Write the manifest after a successful aggregator run.
pub fn write_manifest(
    catalog: &Path,
    instrument_id: &str,
    covered_start: NaiveDate,
    covered_end: NaiveDate,
    session_kinds: &str,
    price_tick: f64,
    profile_interval_ms: i64,
    stats: AggStats,
) -> anyhow::Result<()> {
    let dir = catalog.join("agg_meta");
    std::fs::create_dir_all(&dir)?;

    let meta = AggManifest {
        instrument_id: instrument_id.to_string(),
        covered_start: covered_start.format("%Y-%m-%d").to_string(),
        covered_end: covered_end.format("%Y-%m-%d").to_string(),
        session_kinds: session_kinds.to_string(),
        price_tick,
        profile_interval_ms,
        fsm_hash: CURRENT_FSM_HASH.to_string(),
        npocs_written: stats.npocs_written,
        npocs_invalidated: stats.npocs_invalidated,
        npocs_active_eod: stats.npocs_active_eod,
        uos_written: stats.uos_written,
        uos_invalidated: stats.uos_invalidated,
        uos_active_eod: stats.uos_active_eod,
        sps_written: stats.sps_written,
        sps_invalidated: stats.sps_invalidated,
        sps_active_eod: stats.sps_active_eod,
        profile_snapshots: stats.profile_snapshots,
        daily_profiles_written: stats.daily_profiles_written,
    };

    let path = manifest_path(catalog, instrument_id);
    std::fs::write(&path, serde_json::to_string_pretty(&meta)?)?;
    eprintln!("Manifest written: {}", path.display());
    Ok(())
}

/// Write a per-month checkpoint at each monthly batch flush and at end-of-run.
pub fn write_checkpoint(
    catalog: &Path,
    instrument_id: &str,
    month: &str,
    active_pocs: &[CheckpointPoc],
    active_uos: &[CheckpointUo],
) -> anyhow::Result<()> {
    let path = checkpoint_path(catalog, instrument_id, month);
    std::fs::create_dir_all(path.parent().unwrap())?;
    let ckpt = AggCheckpoint {
        fsm_hash: CURRENT_FSM_HASH.to_string(),
        month: month.to_string(),
        active_pocs: active_pocs.to_vec(),
        active_uos: active_uos.to_vec(),
    };
    std::fs::write(&path, serde_json::to_string_pretty(&ckpt)?)?;
    eprintln!("Checkpoint written: {}", path.display());
    Ok(())
}

/// Load and FSM-hash-validate a checkpoint. Returns `None` if the file does not exist.
/// Returns `Err` if the file is corrupt or has a stale FSM hash.
pub fn load_checkpoint(
    catalog: &Path,
    instrument_id: &str,
    month: &str,
) -> anyhow::Result<Option<AggCheckpoint>> {
    let path = checkpoint_path(catalog, instrument_id, month);
    if !path.exists() {
        return Ok(None);
    }
    let content = std::fs::read_to_string(&path)
        .with_context(|| format!("Cannot read checkpoint: {}", path.display()))?;
    let ckpt: AggCheckpoint = serde_json::from_str(&content)
        .with_context(|| format!("Corrupt checkpoint: {}", path.display()))?;
    if ckpt.fsm_hash != CURRENT_FSM_HASH {
        anyhow::bail!(
            "Checkpoint FSM hash mismatch at {}:\n  stored : {}\n  binary : {}\n\
             Delete the checkpoint or re-run the aggregator from scratch.",
            path.display(),
            ckpt.fsm_hash,
            CURRENT_FSM_HASH,
        );
    }
    Ok(Some(ckpt))
}

/// Read and parse the manifest without coverage/hash validation.
/// Returns `None` if the manifest does not exist or cannot be deserialized
/// (treats corrupt/old-format manifests as "no coverage", triggering re-aggregation).
pub fn read_manifest(
    catalog: &Path,
    instrument_id: &str,
) -> anyhow::Result<Option<AggManifest>> {
    let path = manifest_path(catalog, instrument_id);
    if !path.exists() {
        return Ok(None);
    }
    let content = std::fs::read_to_string(&path)
        .with_context(|| format!("Cannot read manifest: {}", path.display()))?;
    match serde_json::from_str::<AggManifest>(&content) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) => {
            eprintln!(
                "WARN: manifest at {} is unreadable ({}); treating as missing — \
                 aggregation will re-run from history_start.",
                path.display(), e
            );
            Ok(None)
        }
    }
}

/// Patch `covered_start` in the manifest after an incremental extension.
/// The aggregator writes `covered_start = its --start arg`; for incremental runs
/// the overall catalog starts earlier and must be preserved.
pub fn patch_manifest_covered_start(
    catalog: &Path,
    instrument_id: &str,
    original_start: NaiveDate,
) -> anyhow::Result<()> {
    let path = manifest_path(catalog, instrument_id);
    let content = std::fs::read_to_string(&path)
        .with_context(|| format!("Cannot read manifest for patching: {}", path.display()))?;
    let mut meta: AggManifest = serde_json::from_str(&content)
        .with_context(|| format!("Corrupt manifest: {}", path.display()))?;
    let stored = NaiveDate::parse_from_str(&meta.covered_start, "%Y-%m-%d")
        .with_context(|| format!("Invalid covered_start in manifest: {}", meta.covered_start))?;
    if original_start < stored {
        meta.covered_start = original_start.format("%Y-%m-%d").to_string();
        std::fs::write(&path, serde_json::to_string_pretty(&meta)?)?;
        eprintln!(
            "Manifest covered_start patched: {} → {}",
            stored, original_start,
        );
    }
    Ok(())
}

/// Check the manifest at backtest startup.  Fails fast with a human-readable
/// error message and the exact command to fix it.
pub fn check_manifest(
    catalog: &Path,
    instrument_id: &str,
    required_start: NaiveDate,
    required_end: NaiveDate,
) -> anyhow::Result<()> {
    let path = manifest_path(catalog, instrument_id);

    if !path.exists() {
        anyhow::bail!(
            "Aggregation catalog not found for '{}' (expected manifest at {}).\n\
             Run the aggregator first:\n\n\
             cargo run --bin historical_aggregator -- \\\n\
               --catalog {} \\\n\
               --instrument-id {} \\\n\
               --start <YYYY-MM-DD> --end <YYYY-MM-DD>",
            instrument_id,
            path.display(),
            catalog.display(),
            instrument_id,
        );
    }

    let content = std::fs::read_to_string(&path)
        .with_context(|| format!("Cannot read manifest: {}", path.display()))?;
    let meta: AggManifest = serde_json::from_str(&content)
        .with_context(|| format!("Corrupt manifest (delete and re-run aggregator): {}", path.display()))?;

    let covered_start = NaiveDate::parse_from_str(&meta.covered_start, "%Y-%m-%d")
        .with_context(|| format!("Invalid covered_start in manifest: {}", meta.covered_start))?;
    let covered_end = NaiveDate::parse_from_str(&meta.covered_end, "%Y-%m-%d")
        .with_context(|| format!("Invalid covered_end in manifest: {}", meta.covered_end))?;

    if required_start < covered_start || required_end > covered_end {
        anyhow::bail!(
            "Backtest range ({required_start} to {required_end}) exceeds aggregated coverage \
             ({covered_start} to {covered_end}).\n\
             Re-run the aggregator with at least:\n\n\
             --start {required_start} --end {required_end}",
        );
    }

    if meta.fsm_hash != CURRENT_FSM_HASH {
        anyhow::bail!(
            "Aggregator FSM code has changed since the catalog was built.\n\
             Manifest hash : {}\n\
             Binary hash   : {}\n\
             Re-run the aggregator to regenerate the catalog.",
            meta.fsm_hash,
            CURRENT_FSM_HASH,
        );
    }

    Ok(())
}
