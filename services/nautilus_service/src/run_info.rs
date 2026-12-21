//! Says which strategy and which version of the code produced a backtest result.
//!
//! Every result CSV ends with the columns in [`RunInfo::COLUMNS`], and every run leaves a
//! `run_<run_id>.json` manifest with its settings and the list of files it wrote.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use chrono::{DateTime, Utc};

use crate::{BacktestConfig, BacktestStats};

/// Both are set by build.rs at compile time, so they describe the code inside this binary
/// and not whatever happens to be checked out when it runs.
pub const STRATEGY_VERSION: &str = env!("STRATEGY_CODE_VERSION");
pub const ENGINE_VERSION: &str = env!("NAUTILUS_ENGINE_VERSION");

pub struct RunInfo {
    pub run_id: String,
    /// `cctr`, `cctr_zone_fib`, `range_trading`, …
    pub strategy: String,
    /// Config label. Part of every result file name and Redis stream key.
    pub label: String,
    /// `44x26` for trend-reversal bars, `1-MINUTE` for time bars.
    pub bars: String,
    pub started_at: DateTime<Utc>,
}

impl RunInfo {
    /// Always the last columns, so readers that go by position keep working.
    pub const COLUMNS: &'static str = "run_id,strategy,strategy_version,engine_version";

    pub fn new(cfg: &BacktestConfig, run_id: Option<String>) -> anyhow::Result<Self> {
        // `[bar_strategy]` replaces `[strategy]` when it is present.
        let (strategy, label, bars) = match &cfg.bar_strategy {
            Some(bar) => (
                &bar.strategy_id,
                &bar.label,
                format!("{}-{}", bar.bar_step, bar.bar_aggregation.to_uppercase()),
            ),
            None => (
                &cfg.strategy.strategy_id,
                &cfg.strategy.label,
                format!("{:.0}x{:.0}", cfg.strategy.tick_trend, cfg.strategy.tick_reversal),
            ),
        };
        let label = label.as_ref().unwrap_or(strategy);

        let started_at = Utc::now();
        let allowed = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
        let run_id = match run_id {
            Some(id) => {
                anyhow::ensure!(
                    !id.is_empty() && id.chars().all(allowed),
                    "--run-id may only contain letters, digits, '-', '_' and '.', got {id:?}"
                );
                id
            }
            None => format!(
                "adhoc-{}-{}",
                started_at.format("%Y%m%d-%H%M%S"),
                label.replace(|c| !allowed(c), "_")
            ),
        };

        Ok(Self { run_id, strategy: strategy.clone(), label: label.clone(), bars, started_at })
    }

    /// Values for [`Self::COLUMNS`].
    pub fn values(&self) -> String {
        format!("{},{},{STRATEGY_VERSION},{ENGINE_VERSION}", self.run_id, self.strategy)
    }

    /// Writes `run_<run_id>.json` next to the results and returns its path.
    #[allow(clippy::too_many_arguments)]
    pub fn write_manifest(
        &self,
        csv_dir: &str,
        cfg: &BacktestConfig,
        config_path: &str,
        config_toml: &str,
        stats: &BacktestStats,
        files: &[PathBuf],
        problems: &[String],
    ) -> anyhow::Result<PathBuf> {
        // The full settings, minus [output]: it has no effect on results, and a Redis URL
        // can contain a password.
        let mut config: serde_json::Value = toml::from_str(config_toml)?;
        if let Some(tables) = config.as_object_mut() {
            tables.remove("output");
        }
        let file_names: Vec<_> = files
            .iter()
            .filter_map(|f| f.file_name().map(|n| n.to_string_lossy()))
            .collect();

        let manifest = serde_json::json!({
            "run_id": self.run_id,
            "strategy": self.strategy,
            "label": self.label,
            "strategy_version": STRATEGY_VERSION,
            "engine_version": ENGINE_VERSION,
            "instrument": cfg.instrument.instrument_id,
            "bars": self.bars,
            "period_start": cfg.data.start_date,
            "period_end": cfg.data.end_date,
            "open_interest_readings": stats.open_interest_readings,
            "started_at": self.started_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "finished_at": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "stats": {
                "total_pnl_usd": stats.pnl_total_usd,
                "funding_usd": stats.cumulative_funding_usd,
                "round_trips": stats.n_round_trips,
                "max_dd_usd": stats.max_drawdown_usd,
                "max_dd_pct": stats.max_drawdown_pct,
                "calmar": stats.calmar,
            },
            "files": file_names,
            "problems": problems,
            "config_path": shown_path(config_path),
            "config": config,
        });

        let path = Path::new(csv_dir).join(format!("run_{}.json", self.run_id));
        std::fs::write(&path, serde_json::to_string_pretty(&manifest)? + "\n")
            .with_context(|| format!("cannot write {}", path.display()))?;
        println!("Run manifest: {}", path.display());
        Ok(path)
    }
}

/// Top of the repository this binary was compiled in, if it still exists.
fn repo_root() -> Option<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().ok()
}

/// Relative paths in a config start at the repository root, so the same config works on
/// every machine and from any folder. Absolute paths stay as they are.
pub fn resolve_path(path: &str) -> String {
    match repo_root() {
        Some(root) => root.join(path).to_string_lossy().into_owned(),
        None => path.to_string(),
    }
}

/// Path inside the repository, or only the file name for configs kept elsewhere: the
/// manifest is committed, and folders outside the repository mean nothing to others.
fn shown_path(path: &str) -> String {
    let full = Path::new(path).canonicalize().unwrap_or_else(|_| PathBuf::from(path));
    repo_root()
        .and_then(|root| full.strip_prefix(root).ok().map(Path::to_path_buf))
        .or_else(|| full.file_name().map(PathBuf::from))
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
