//! Per-actor sink that accumulates `CustomData` events and flushes them
//! to a `ParquetDataCatalog` on month-boundary crossings (matching the
//! historical_aggregator's monthly partition layout) and on a size
//! backstop to bound in-memory growth in live mode.
//!
//! Each actor owns its own `CatalogSink` writing to a distinct
//! `data/custom/<TypeName>/` directory, so no cross-actor coordination
//! is required.

use std::path::PathBuf;

use chrono::{DateTime, Datelike, Utc};
use nautilus_model::data::CustomData;
use nautilus_persistence::backend::catalog::ParquetDataCatalog;

const BATCH_FLUSH_THRESHOLD: usize = 4096;

pub struct CatalogSink {
    catalog: Option<ParquetDataCatalog>,
    batch: Vec<CustomData>,
    last_month: Option<(i32, u32)>,
}

impl CatalogSink {
    pub fn new(path: Option<PathBuf>) -> Self {
        let catalog = path.map(|p| ParquetDataCatalog::new(&p, None, None, None, None));
        Self {
            catalog,
            batch: Vec::new(),
            last_month: None,
        }
    }

    pub fn disabled() -> Self {
        Self::new(None)
    }

    pub fn is_enabled(&self) -> bool {
        self.catalog.is_some()
    }

    /// Push an event. Flushes the buffer if `ts_ns` crosses a calendar
    /// month boundary from the previously pushed event, or if the
    /// in-memory batch exceeds [`BATCH_FLUSH_THRESHOLD`].
    pub fn push(&mut self, event: CustomData, ts_ns: i64) -> anyhow::Result<()> {
        if self.catalog.is_none() {
            return Ok(());
        }
        let month = month_of_ns(ts_ns);
        let crossed = matches!(self.last_month, Some(prev) if prev != month);
        if crossed {
            self.flush()?;
        }
        self.batch.push(event);
        self.last_month = Some(month);
        if self.batch.len() >= BATCH_FLUSH_THRESHOLD {
            self.flush()?;
        }
        Ok(())
    }

    /// Flush the in-memory batch (if any). Safe to call when disabled —
    /// becomes a no-op.
    pub fn flush(&mut self) -> anyhow::Result<()> {
        let Some(catalog) = self.catalog.as_mut() else {
            return Ok(());
        };
        if self.batch.is_empty() {
            return Ok(());
        }
        let taken = std::mem::take(&mut self.batch);
        catalog.write_custom_data_batch(taken, None, None, Some(true))?;
        Ok(())
    }
}

impl Drop for CatalogSink {
    fn drop(&mut self) {
        if let Err(e) = self.flush() {
            eprintln!("[catalog_sink] flush on drop failed: {e}");
        }
    }
}

fn month_of_ns(ts_ns: i64) -> (i32, u32) {
    let secs = ts_ns / 1_000_000_000;
    let nsec = (ts_ns.rem_euclid(1_000_000_000)) as u32;
    let dt = DateTime::<Utc>::from_timestamp(secs, nsec).unwrap_or_else(|| Utc::now());
    (dt.year(), dt.month())
}

#[cfg(not(test))]
const _: Option<PathBuf> = None; // silence unused-import lint when feature-gated
