use anyhow::Result;
use chrono::NaiveDate;

use crate::pipeline::{self, config::PipelineConfig, url::derive_symbol, WorkSpec};

pub async fn ensure_data(
    catalog_path:  &str,
    instrument_id: &str,
    start:         NaiveDate,
    end:           NaiveDate,
) -> Result<()> {
    let symbol = derive_symbol(instrument_id);
    let spec = WorkSpec {
        catalog_path:  catalog_path.into(),
        instrument_id: instrument_id.to_string(),
        symbol,
        start,
        end,
        price_prec: 1,
        size_prec:  0,
    };
    let stats = pipeline::ensure_data(spec, PipelineConfig::default()).await?;
    tracing::info!(?stats, "prefetch done");
    Ok(())
}
