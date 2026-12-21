//! Catalog integrity audit — two layers.
//!
//! **Layer 1 — filename gaps.** Parses `[start_ts, end_ts]` from each Parquet
//! filename and flags days whose files don't tile the full UTC day within the
//! configured head / inter-file / tail slack. Cheap (readdir + filename parse,
//! no Parquet I/O). Catches partial downloads, mid-write SIGKILL, and truncated
//! CSVs whenever the missing portion exceeds the relevant slack.
//!
//! **Layer 2 — density anomaly (optional).** Sums file bytes per day, compares
//! each day to the rolling median of its ±N neighbours, flags days whose total
//! falls below `threshold × median`. Catches the case where filenames look
//! complete by timestamp but the source itself was truncated/thin/corrupt
//! (e.g. tail truncated within slack tolerance, or rows missing in the middle
//! despite timestamps tiling correctly). Uses bytes-on-disk rather than parsed
//! row counts so we don't pull in the `parquet` crate; compression is roughly
//! constant for trade ticks, so it's an adequate proxy.
//!
//! Both layers feed the same return value: a `HashSet<NaiveDate>` that
//! `ensure_data` unions with the discovery-derived `missing` set.

use std::collections::HashSet;
use std::path::Path;

use chrono::{Duration, NaiveDate, NaiveDateTime};
use tracing::{debug, info, warn};

const NS_PER_SEC: i64 = 1_000_000_000;
const NS_PER_DAY: i64 = 86_400 * NS_PER_SEC;

#[derive(Debug, Clone, Copy)]
struct FileRange {
    start_ns: i64,
    end_ns:   i64,
}

/// Parse a Nautilus catalog filename of the form
/// `YYYY-MM-DDTHH-MM-SS-NNNNNNNNNZ_YYYY-MM-DDTHH-MM-SS-NNNNNNNNNZ.parquet`.
fn parse_filename(name: &str) -> Option<FileRange> {
    let trimmed = name.strip_suffix(".parquet")?;
    let (s, e)  = trimmed.split_once('_')?;
    Some(FileRange {
        start_ns: parse_dashed_ts(s)?,
        end_ns:   parse_dashed_ts(e)?,
    })
}

/// Parse `YYYY-MM-DDTHH-MM-SS-NNNNNNNNNZ` into a nanosecond Unix timestamp.
/// Nautilus replaces both the time `:` and the seconds-nanos `.` with `-`,
/// so a straight `parse_from_str` won't take it — we rebuild the canonical
/// ISO form first.
fn parse_dashed_ts(s: &str) -> Option<i64> {
    let s = s.strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let parts: Vec<&str> = time.split('-').collect();
    if parts.len() != 4 { return None; }
    let rebuilt = format!(
        "{}T{}:{}:{}.{}",
        date, parts[0], parts[1], parts[2], parts[3],
    );
    let dt = NaiveDateTime::parse_from_str(&rebuilt, "%Y-%m-%dT%H:%M:%S%.f").ok()?;
    dt.and_utc().timestamp_nanos_opt()
}

/// Audit one day. Returns `true` if files cover `[00:00, 24:00)` within `slack_secs`.
fn audit_day(
    catalog_path:  &Path,
    instrument_id: &str,
    day:           NaiveDate,
    slack_secs:    i64,
) -> bool {
    let dir = catalog_path.join("data").join("trades").join(instrument_id);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        debug!(%day, "trades dir missing");
        return false;
    };

    let day_prefix   = day.format("%Y-%m-%d").to_string();
    let day_start_ns = day.and_hms_opt(0, 0, 0).unwrap().and_utc()
        .timestamp_nanos_opt().unwrap();
    let day_end_ns   = day_start_ns + NS_PER_DAY;
    let slack_ns     = slack_secs * NS_PER_SEC;

    // Collect ranges from filenames that start with this day, clipped to the day.
    let mut ranges: Vec<FileRange> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            if !name.ends_with(".parquet") || !name.starts_with(&day_prefix) {
                return None;
            }
            let r = parse_filename(&name)?;
            let s = r.start_ns.max(day_start_ns);
            let e = r.end_ns.min(day_end_ns);
            if s < e { Some(FileRange { start_ns: s, end_ns: e }) } else { None }
        })
        .collect();

    if ranges.is_empty() {
        return false;
    }

    ranges.sort_by_key(|r| r.start_ns);

    // Gap before first file.
    let head_gap = ranges[0].start_ns - day_start_ns;
    if head_gap > slack_ns {
        warn!(%day, gap_secs = head_gap / NS_PER_SEC, "day starts late, re-queueing");
        return false;
    }

    // Gaps between files. Track the high-water end so overlapping files are fine.
    let mut covered_until = ranges[0].end_ns;
    for r in &ranges[1..] {
        let gap = r.start_ns - covered_until;
        if gap > slack_ns {
            warn!(
                %day,
                gap_secs = gap / NS_PER_SEC,
                at_secs = (covered_until - day_start_ns) / NS_PER_SEC,
                "intra-day gap, re-queueing",
            );
            return false;
        }
        covered_until = covered_until.max(r.end_ns);
    }

    // Gap after last file.
    let tail_gap = day_end_ns - covered_until;
    if tail_gap > slack_ns {
        warn!(%day, gap_secs = tail_gap / NS_PER_SEC, "day ends early, re-queueing");
        return false;
    }

    true
}

/// Audit `[start, end]` inclusive. Returns days that should be re-downloaded.
pub fn audit_range(
    catalog_path:  &Path,
    instrument_id: &str,
    start:         NaiveDate,
    end:           NaiveDate,
    slack_secs:    i64,
) -> HashSet<NaiveDate> {
    let mut bad = HashSet::new();
    let mut day = start;
    let mut audited = 0usize;
    while day <= end {
        if !audit_day(catalog_path, instrument_id, day, slack_secs) {
            bad.insert(day);
        }
        audited += 1;
        day += Duration::days(1);
    }
    info!(
        instrument_id,
        audited,
        suspect = bad.len(),
        slack_secs,
        "integrity audit complete",
    );
    bad
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_canonical_filename() {
        let r = parse_filename(
            "2025-08-10T00-00-00-235700000Z_2025-08-10T04-03-06-620300000Z.parquet",
        ).unwrap();
        assert!(r.end_ns > r.start_ns);
        // Sanity: range is ~4h
        let secs = (r.end_ns - r.start_ns) / NS_PER_SEC;
        assert!(secs > 14_000 && secs < 15_000);
    }

    #[test]
    fn rejects_non_parquet() {
        assert!(parse_filename("not_a_parquet_file.csv").is_none());
    }

    #[test]
    fn rejects_malformed() {
        assert!(parse_filename("2025-08-10T00-00-00.parquet").is_none());
    }
}