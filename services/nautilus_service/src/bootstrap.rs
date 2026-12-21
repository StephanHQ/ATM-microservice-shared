use std::path::Path;
use anyhow::Result;
use chrono::{Duration, Utc};

use crate::pipeline::{self, config::PipelineConfig, url::symbol_earliest, WorkSpec};

pub async fn ensure_catalog(
    catalog_path: &Path,
    symbols:      &[String],
    product_type: &str,
    venue:        &str,
    price_prec:   u8,
    size_prec:    u8,
) -> Result<()> {
    let suffix = match product_type.to_lowercase().as_str() {
        "inverse" => "INVERSE",
        "spot"    => "SPOT",
        _         => "LINEAR",
    };
    let cfg = PipelineConfig::default();

    for symbol in symbols {
        let instrument_id = format!("{symbol}-{suffix}.{venue}");
        let spec = WorkSpec {
            catalog_path:  catalog_path.to_path_buf(),
            instrument_id,
            symbol:        symbol.clone(),
            start:         symbol_earliest(symbol),
            end:           Utc::now().date_naive() - Duration::days(1),
            price_prec,
            size_prec,
        };
        match pipeline::ensure_data(spec, cfg.clone()).await {
            Ok(stats)  => tracing::info!(symbol, ?stats, "bootstrap done"),
            Err(e)     => tracing::error!(symbol, error = %e, "bootstrap failed"),
        }
    }
    Ok(())
}
