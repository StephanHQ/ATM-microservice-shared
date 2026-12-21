use std::collections::HashSet;
use std::path::Path;
use chrono::NaiveDate;

/// Scan `{catalog}/data/trades/{instrument_id}/` for already-present days.
/// Nautilus filenames look like
/// `2019-10-01T13-37-14...Z_2019-10-01T23-59...Z.parquet`.
/// We extract the date prefix from the start timestamp.
pub fn covered_days(catalog_path: &Path, instrument_id: &str) -> HashSet<NaiveDate> {
    let dir = catalog_path
        .join("data")
        .join("trades")
        .join(instrument_id);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return HashSet::new();
    };
    let mut out = HashSet::new();
    for entry in entries.flatten() {
        let name = entry.file_name().into_string().unwrap_or_default();
        if !name.ends_with(".parquet") {
            continue;
        }
        let head = name.split('_').next().unwrap_or("");
        if head.len() < 10 {
            continue;
        }
        if let Ok(d) = NaiveDate::parse_from_str(&head[..10], "%Y-%m-%d") {
            out.insert(d);
        }
    }
    out
}
