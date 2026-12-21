//! Catalog integrity guards shared by `historical_aggregator` and `backtest_runner`.
//!
//! # Why this exists
//!
//! Both binaries assume a day's parquet files tile that day exactly once. Nothing
//! enforced it. `2019-10-01` shipped a counter-example that survived 6.7 years of runs:
//!
//! ```text
//! 2019-10-01T00-00-00-719213000Z_2019-10-01T13-37-14-046926000Z.parquet   50,000 rows
//! 2019-10-01T00-00-00-719213000Z_2019-10-01T23-59-56-557895000Z.parquet   93,598 rows
//! ```
//!
//! All 50,000 trade_ids in the first file also appear in the second, and their union is
//! exactly 93,598 — the smaller file is pure duplicate coverage. Consequences measured:
//!
//! - volume for that day: 1,427,955,376 vs Bybit's official 933,178,345 → **ratio 1.53**
//! - `cum_delta`/`obv` never reset, so it injected a permanent **+34,020,815** CVD offset
//!   across the entire 6.7y sample
//! - sorted by filename the ranges run `00:00→13:37` then `00:00→23:59`, so tick time
//!   runs **backwards** at the file boundary
//!
//! A catalog-wide scan found this to be the only such day out of 2,450 — but it was
//! invisible for 14 months, so the guard stays.
//!
//! # What this does NOT do
//!
//! It does not de-duplicate *ticks*. Rows sharing `(ts_event, price, size, aggressor_side)`
//! are legitimate in the 2025 window, where Bybit publishes per-unit fills — deduplicating
//! those would delete real volume. Duplication is only ever resolved at the *file* level,
//! where containment proves redundancy.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::NaiveDateTime;

/// Parse `YYYY-MM-DDTHH-MM-SS-NNNNNNNNNZ` into nanoseconds since the Unix epoch.
///
/// Nautilus replaces both the time `:` and the sub-second `.` with `-`, so the string
/// needs rebuilding into canonical ISO form before chrono will take it.
fn parse_dashed_ts(s: &str) -> Option<i64> {
    let s = s.strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let p: Vec<&str> = time.split('-').collect();
    if p.len() != 4 {
        return None;
    }
    let rebuilt = format!("{}T{}:{}:{}.{}", date, p[0], p[1], p[2], p[3]);
    NaiveDateTime::parse_from_str(&rebuilt, "%Y-%m-%dT%H:%M:%S%.f")
        .ok()?
        .and_utc()
        .timestamp_nanos_opt()
}

/// Parse `[start_ns, end_ns]` out of a catalog filename of the form
/// `<start>_<end>.parquet`. Accepts a bare filename or any path ending in one.
pub fn parse_file_range(path: &str) -> Option<(i64, i64)> {
    let name = Path::new(path).file_name()?.to_str()?;
    let stem = name.strip_suffix(".parquet")?;
    let (s, e) = stem.split_once('_')?;
    Some((parse_dashed_ts(s)?, parse_dashed_ts(e)?))
}

/// One day whose files cover overlapping tick ranges.
#[derive(Debug, Clone)]
pub struct Overlap {
    pub day: String,
    pub kept: String,
    pub other: String,
    /// True when `other`'s range lies entirely inside `kept`'s — i.e. recoverable by
    /// dropping `other`. False means partial overlap, which needs a human.
    pub contained: bool,
}

/// De-overlap one day's file list before replaying its ticks.
///
/// Returns the files in chronological order, with any file whose range is fully
/// contained in another's removed. Errors on *partial* overlap: that cannot be resolved
/// by dropping a file without losing trades, and silently replaying it would corrupt
/// `cum_delta`/`obv` for the rest of the run.
///
/// Files whose names don't parse are kept and reported — failing open is safer than
/// silently dropping a day, but the caller should know the check couldn't cover them.
pub fn dedup_day_files(files: Vec<String>, day: &str) -> anyhow::Result<Vec<String>> {
    let mut ranged: Vec<(i64, i64, String)> = Vec::with_capacity(files.len());
    let mut unparsed: Vec<String> = Vec::new();
    for f in files {
        match parse_file_range(&f) {
            Some((s, e)) => ranged.push((s, e, f)),
            None => unparsed.push(f),
        }
    }
    if !unparsed.is_empty() {
        eprintln!(
            "  WARN {day}: {} file(s) have unparseable names; cannot overlap-check them: {:?}",
            unparsed.len(),
            unparsed,
        );
    }

    // Sort by start ascending, then end DESCENDING so a container is visited before
    // anything it contains. `kept` then stays disjoint and its last element always
    // holds the greatest end seen so far.
    ranged.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));

    let mut kept: Vec<(i64, i64, String)> = Vec::with_capacity(ranged.len());
    for (s, e, f) in ranged {
        if let Some((ks, ke, kf)) = kept.last() {
            if s < *ke {
                if e <= *ke {
                    eprintln!(
                        "  WARN {day}: dropping {f} — range fully contained in {kf}; \
                         replaying it would double-count those trades and permanently \
                         offset cum_delta/obv",
                    );
                    continue;
                }
                anyhow::bail!(
                    "{day}: parquet files partially overlap and cannot be de-duplicated by \
                     range:\n  {kf}  [{ks}..{ke}]\n  {f}  [{s}..{e}]\nReplaying both would \
                     double-count the shared span and permanently offset cum_delta/obv. \
                     Fix the catalog before aggregating.",
                );
            }
        }
        kept.push((s, e, f));
    }

    let mut out: Vec<String> = Vec::with_capacity(kept.len() + unparsed.len());
    out.extend(kept.into_iter().map(|(_, _, f)| f));
    out.extend(unparsed);
    Ok(out)
}

/// Scan `{catalog}/data/trades/{instrument_id}` for days with overlapping file ranges.
///
/// Filename-only: a readdir plus string parsing, no parquet I/O. Cheap enough to run as
/// an unconditional pre-flight.
pub fn find_overlapping_days(catalog: &Path, instrument_id: &str) -> Vec<Overlap> {
    let dir = catalog.join("data").join("trades").join(instrument_id);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };

    let mut by_day: BTreeMap<String, Vec<(i64, i64, String)>> = BTreeMap::new();
    for e in entries.flatten() {
        let Ok(name) = e.file_name().into_string() else {
            continue;
        };
        if !name.ends_with(".parquet") || name.len() < 10 {
            continue;
        }
        if let Some((s, en)) = parse_file_range(&name) {
            by_day
                .entry(name[..10].to_string())
                .or_default()
                .push((s, en, name));
        }
    }

    let mut out = Vec::new();
    for (day, mut items) in by_day {
        items.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        let mut kept: Vec<(i64, i64, String)> = Vec::new();
        for (s, e, f) in items {
            if let Some((_, ke, kf)) = kept.last() {
                if s < *ke {
                    out.push(Overlap {
                        day: day.clone(),
                        kept: kf.clone(),
                        other: f,
                        contained: e <= *ke,
                    });
                    continue;
                }
            }
            kept.push((s, e, f));
        }
    }
    out
}

/// Pre-flight: refuse to run against a catalog whose day files overlap.
pub fn preflight_no_overlaps(catalog: &Path, instrument_id: &str) -> anyhow::Result<()> {
    let overlaps = find_overlapping_days(catalog, instrument_id);
    if overlaps.is_empty() {
        return Ok(());
    }
    for o in &overlaps {
        eprintln!(
            "  {} : {} overlaps {}{}",
            o.day,
            o.other,
            o.kept,
            if o.contained { " (fully contained — redundant)" } else { " (PARTIAL)" },
        );
    }
    anyhow::bail!(
        "{} day(s) have overlapping parquet files. Ticks in the shared span would be \
         replayed, inflating volume and permanently offsetting cum_delta/obv (they never \
         reset). Quarantine the redundant file(s) and re-run. See \
         scripts/verify_tape.py --checks reconcile to confirm the fix.",
        overlaps.len(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_canonical_filename() {
        let (s, e) = parse_file_range(
            "2019-10-01T00-00-00-719213000Z_2019-10-01T23-59-56-557895000Z.parquet",
        )
        .unwrap();
        assert!(e > s);
        assert_eq!(e - s, 86_395_838_682_000);
    }

    #[test]
    fn parses_full_path() {
        assert!(parse_file_range(
            "data/trades/BTCUSD-INVERSE.BYBIT/2024-06-15T00-00-03-624200000Z_2024-06-15T23-59-48-169700000Z.parquet"
        )
        .is_some());
    }

    #[test]
    fn rejects_malformed() {
        assert!(parse_file_range("2025-08-10T00-00-00.parquet").is_none());
        assert!(parse_file_range("not_a_parquet.csv").is_none());
    }

    /// The real 2019-10-01 case: the 13:37 file is contained in the 23:59 file.
    #[test]
    fn drops_contained_file() {
        let files = vec![
            "2019-10-01T00-00-00-719213000Z_2019-10-01T13-37-14-046926000Z.parquet".to_string(),
            "2019-10-01T00-00-00-719213000Z_2019-10-01T23-59-56-557895000Z.parquet".to_string(),
        ];
        let out = dedup_day_files(files, "2019-10-01").unwrap();
        assert_eq!(out.len(), 1);
        assert!(out[0].contains("23-59-56"));
    }

    #[test]
    fn keeps_disjoint_files_in_order() {
        let files = vec![
            "2025-08-14T00-33-17-457400000Z_2025-08-14T01-09-13-552700000Z.parquet".to_string(),
            "2025-08-14T00-00-00-735200000Z_2025-08-14T00-33-17-457400000Z.parquet".to_string(),
        ];
        let out = dedup_day_files(files, "2025-08-14").unwrap();
        assert_eq!(out.len(), 2);
        assert!(out[0].contains("00-00-00"), "must be chronological");
        assert!(out[1].contains("00-33-17"));
    }

    /// Adjacent files touching end-to-start are NOT an overlap.
    #[test]
    fn touching_ranges_are_not_overlap() {
        let files = vec![
            "2025-08-14T00-00-00-000000000Z_2025-08-14T12-00-00-000000000Z.parquet".to_string(),
            "2025-08-14T12-00-00-000000000Z_2025-08-14T23-59-59-000000000Z.parquet".to_string(),
        ];
        assert_eq!(dedup_day_files(files, "2025-08-14").unwrap().len(), 2);
    }

    #[test]
    fn partial_overlap_is_an_error() {
        let files = vec![
            "2020-01-01T00-00-00-000000000Z_2020-01-01T12-00-00-000000000Z.parquet".to_string(),
            "2020-01-01T06-00-00-000000000Z_2020-01-01T23-00-00-000000000Z.parquet".to_string(),
        ];
        let err = dedup_day_files(files, "2020-01-01").unwrap_err().to_string();
        assert!(err.contains("partially overlap"), "got: {err}");
    }

    #[test]
    fn unparseable_files_are_kept() {
        let files = vec!["weird-name.parquet".to_string()];
        assert_eq!(dedup_day_files(files, "2020-01-01").unwrap().len(), 1);
    }
}
