use std::path::Path;
use anyhow::Result;
use nautilus_model::data::TradeTick;
use nautilus_persistence::backend::catalog::ParquetDataCatalog;

/// Write a chunk to the catalog.
///
/// Uses `skip_disjoint_check = Some(true)` to allow appending overlapping
/// ranges, matching the existing bootstrap.rs behaviour.
///
/// TODO(atomic): catalog writes aren't atomic. A killed process can leave a
/// partial parquet file. Discovery currently treats any *.parquet with a
/// recognisable date prefix as "covered". Fix by writing to a `.staging/`
/// sidecar dir + atomic rename, once we settle on a strategy that doesn't
/// fight nautilus's internal naming.
pub fn write_chunk(catalog: &ParquetDataCatalog, mut ticks: Vec<TradeTick>) -> Result<()> {
    ticks.sort_unstable_by_key(|t| (t.ts_event, t.ts_init));
    catalog.write_to_parquet(&ticks, None, None, Some(true))?;
    Ok(())
}

pub fn open_catalog(path: &Path) -> ParquetDataCatalog {
    ParquetDataCatalog::new(path, None, None, None, None)
}
