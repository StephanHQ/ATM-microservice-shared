//! Bybit open interest history → NautilusTrader catalog.
//!
//! Stores one `OpenInterestEvent` per 5 minutes, one file per month. Only asks Bybit for
//! what the catalog does not have yet, so run it again after adding new trades:
//!
//!   open_interest_fetcher --catalog /Volumes/ATM_project/nautilus_catalog

mod pipeline;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use chrono::{DateTime, Datelike, Days, Months, NaiveDate, NaiveTime, Utc};
use clap::Parser;
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use nautilus_core::UnixNanos;
use nautilus_model::data::{CustomData, DataType};
use nautilus_model::identifiers::InstrumentId;
use nautilus_persistence::backend::catalog::ParquetDataCatalog;
use nautilus_serialization::arrow::custom::ensure_custom_data_registered;
use serde::Deserialize;

use historical_events::OpenInterestEvent;
use pipeline::url::derive_symbol;

const STEP_MS: i64 = 5 * 60_000;
const NS_PER_MS: u64 = 1_000_000;
/// Most readings Bybit returns per request.
const PAGE: i64 = 200;
/// Requests at the same time. Bybit allows 600 per 5 seconds.
const PARALLEL: usize = 10;
const ATTEMPTS: u32 = 5;

#[derive(Parser)]
#[command(about = "Fetch Bybit open interest history into a NautilusTrader catalog")]
struct Cli {
    #[arg(long, default_value = "BTCUSD-INVERSE.BYBIT")]
    instrument_id: String,

    #[arg(long, default_value = "2020-08-03", help = "First day. Bybit's history for BTCUSD starts on 2020-08-03")]
    start: NaiveDate,

    #[arg(long, help = "Last day, at most yesterday [default: yesterday, UTC]")]
    end: Option<NaiveDate>,

    #[arg(long, env = "CATALOG_PATH", default_value = "/data/catalog")]
    catalog: PathBuf,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let yesterday = Utc::now().date_naive() - Days::new(1);
    let end = cli.end.unwrap_or(yesterday).min(yesterday);
    ensure!(cli.start <= end, "--start {} is after {end}", cli.start);
    ensure!(cli.catalog.join("data").is_dir(), "no catalog at {}", cli.catalog.display());

    ensure_custom_data_registered::<OpenInterestEvent>();
    let catalog = ParquetDataCatalog::new(&cli.catalog, None, None, None, None);
    let missing = catalog.get_missing_intervals_for_request(
        midnight_ms(cli.start) as u64 * NS_PER_MS,
        midnight_ms(end + Days::new(1)) as u64 * NS_PER_MS - 1,
        "custom/OpenInterestEvent",
        Some(&cli.instrument_id),
    )?;

    // The catalog starts its own runtime and panics inside another one, so only the
    // requests run in here.
    let runtime = tokio::runtime::Runtime::new()?;
    let bybit = Bybit::new(&cli.instrument_id)?;
    let mut total = 0;
    for (first, last) in missing.into_iter().flat_map(|(from, to)| months(from, to)) {
        let readings = runtime.block_on(bybit.readings(first, last))?;
        let expected = (last - first) / STEP_MS + 1;
        println!(
            "{} to {}: {} of {expected} readings",
            show(first), show(last), readings.len(),
        );
        total += readings.len();
        catalog.write_custom_data_batch(events(&cli.instrument_id, &readings), None, None, None)?;
    }
    println!("{total} new readings stored in {}", cli.catalog.display());
    Ok(())
}

fn events(instrument_id: &str, readings: &[(i64, f64)]) -> Vec<CustomData> {
    let iid = InstrumentId::from(instrument_id);
    // The identifier becomes the folder name, which the backtest selects by.
    let data_type = DataType::new("OpenInterestEvent", None, Some(instrument_id.to_string()));
    readings
        .iter()
        .map(|&(ts_ms, open_interest)| {
            // Bybit takes each reading at its timestamp, so it is known from then on.
            let ts = UnixNanos::from(ts_ms as u64 * NS_PER_MS);
            let event = OpenInterestEvent { instrument_id: iid, open_interest, ts_event: ts, ts_init: ts };
            CustomData::new(Arc::new(event), data_type.clone())
        })
        .collect()
}

// ─── Bybit ───────────────────────────────────────────────────────────────────

struct Bybit {
    client: reqwest::Client,
    category: &'static str,
    symbol: String,
}

#[derive(Deserialize)]
struct Response {
    #[serde(rename = "retCode")]
    ret_code: i64,
    #[serde(rename = "retMsg")]
    ret_msg: String,
    result: Page,
}

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    list: Vec<Reading>,
}

#[derive(Deserialize)]
struct Reading {
    timestamp: String,
    #[serde(rename = "openInterest")]
    open_interest: String,
}

impl Bybit {
    fn new(instrument_id: &str) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .user_agent("Mozilla/5.0")
            .timeout(Duration::from_secs(30))
            .build()?;
        let category = if instrument_id.contains("INVERSE") { "inverse" } else { "linear" };
        Ok(Self { client, category, symbol: derive_symbol(instrument_id) })
    }

    /// Time (ms) and value of every reading from `first` to `last`, both included.
    async fn readings(&self, first: i64, last: i64) -> anyhow::Result<Vec<(i64, f64)>> {
        let pages = (first..=last).step_by((PAGE * STEP_MS) as usize).map(|start| {
            let end = last.min(start + (PAGE - 1) * STEP_MS);
            self.page(start, end)
        });
        let pages: Vec<_> = stream::iter(pages).buffered(PARALLEL).try_collect().await?;
        checked(pages.concat(), first, last)
    }

    async fn page(&self, start: i64, end: i64) -> anyhow::Result<Vec<(i64, f64)>> {
        let mut attempt = 1;
        loop {
            match self.request(start, end).await {
                Ok(readings) => return Ok(readings),
                Err(e) if attempt < ATTEMPTS => {
                    eprintln!("{}: {e:#}, trying again", show(start));
                    tokio::time::sleep(Duration::from_secs(1 << attempt)).await;
                    attempt += 1;
                }
                Err(e) => return Err(e.context(format!("no answer for {}", show(start)))),
            }
        }
    }

    async fn request(&self, start: i64, end: i64) -> anyhow::Result<Vec<(i64, f64)>> {
        let url = format!(
            "https://api.bybit.com/v5/market/open-interest?category={}&symbol={}\
             &intervalTime=5min&limit={PAGE}&startTime={start}&endTime={end}",
            self.category, self.symbol,
        );
        let body = self.client.get(&url).send().await?.error_for_status()?.bytes().await?;
        let response: Response = serde_json::from_slice(&body).context("unexpected answer")?;
        ensure!(response.ret_code == 0, "Bybit error {}: {}", response.ret_code, response.ret_msg);
        response
            .result
            .list
            .iter()
            .map(|r| Ok((r.timestamp.parse()?, r.open_interest.parse()?)))
            .collect()
    }
}

/// Sorts the readings and refuses anything that is not a clean 5-minute series. Missing
/// readings are fine. Zeros count as missing: BTCUSD has one, on 2021-11-30 17:15, between
/// readings of 2 billion.
fn checked(mut readings: Vec<(i64, f64)>, first: i64, last: i64) -> anyhow::Result<Vec<(i64, f64)>> {
    readings.retain(|&(ts, value)| {
        if value == 0.0 {
            println!("{}: left out, Bybit reports 0", show(ts));
        }
        value != 0.0
    });
    readings.sort_by_key(|r| r.0);
    for (i, &(ts, value)) in readings.iter().enumerate() {
        let at = show(ts);
        ensure!((first..=last).contains(&ts) && ts % STEP_MS == 0, "unexpected reading at {at}");
        ensure!(value.is_finite() && value > 0.0, "open interest {value} at {at}");
        ensure!(i == 0 || readings[i - 1].0 < ts, "two readings at {at}");
    }
    Ok(readings)
}

// ─── Time ────────────────────────────────────────────────────────────────────

/// First and last 5-minute mark (ms) per calendar month between two times (ns).
fn months(from_ns: u64, to_ns: u64) -> Vec<(i64, i64)> {
    let step_ns = STEP_MS as u64 * NS_PER_MS;
    let mut first = from_ns.div_ceil(step_ns) as i64 * STEP_MS;
    let last = (to_ns / step_ns) as i64 * STEP_MS;
    let mut months = Vec::new();
    while first <= last {
        let day = DateTime::from_timestamp_millis(first).expect("valid time").date_naive();
        let next = midnight_ms(day.with_day(1).expect("every month has a day 1") + Months::new(1));
        months.push((first, last.min(next - STEP_MS)));
        first = next;
    }
    months
}

fn midnight_ms(day: NaiveDate) -> i64 {
    day.and_time(NaiveTime::MIN).and_utc().timestamp_millis()
}

fn show(ts_ms: i64) -> String {
    match DateTime::from_timestamp_millis(ts_ms) {
        Some(t) => t.format("%Y-%m-%d %H:%M").to_string(),
        None => format!("{ts_ms} ms"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(text: &str) -> i64 {
        let time = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap();
        time.and_utc().timestamp_millis()
    }

    fn ns(text: &str) -> u64 {
        ms(text) as u64 * NS_PER_MS
    }

    #[test]
    fn splits_a_period_into_months() {
        assert_eq!(
            months(ns("2020-11-30 12:01"), ns("2021-01-01 00:00") + 1),
            [
                (ms("2020-11-30 12:05"), ms("2020-11-30 23:55")),
                (ms("2020-12-01 00:00"), ms("2020-12-31 23:55")),
                (ms("2021-01-01 00:00"), ms("2021-01-01 00:00")),
            ]
        );
    }

    #[test]
    fn nothing_is_missing_between_two_neighbouring_files() {
        assert_eq!(months(ns("2020-11-30 23:55") + 1, ns("2020-12-01 00:00") - 1), []);
    }

    #[test]
    fn sorts_readings_and_refuses_bad_ones() {
        let (a, b) = (ms("2024-08-01 00:00"), ms("2024-08-01 00:05"));
        let check = |readings: &[(i64, f64)]| checked(readings.to_vec(), a, b);

        assert_eq!(check(&[(b, 2.0), (a, 1.0)]).unwrap(), [(a, 1.0), (b, 2.0)]);
        assert_eq!(check(&[(a, 0.0), (b, 2.0)]).unwrap(), [(b, 2.0)]);
        assert!(check(&[(a, 1.0), (a, 2.0)]).is_err());
        assert!(check(&[(a, -1.0)]).is_err());
        assert!(check(&[(a, f64::NAN)]).is_err());
        assert!(check(&[(a + 1, 1.0)]).is_err());
        assert!(check(&[(b + STEP_MS, 1.0)]).is_err());
    }
}
