//! Bybit funding rate history → NautilusTrader catalog.
//!
//! Stores one `FundingRateEvent` per settlement, every 8 hours. Only asks Bybit for what the
//! catalog does not have yet, so run it again after adding new trades:
//!
//!   funding_fetcher --catalog /Volumes/ATM_project/nautilus_catalog

mod pipeline;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, ensure};
use chrono::{DateTime, Days, NaiveDate, NaiveTime, Utc};
use clap::Parser;
use nautilus_core::UnixNanos;
use nautilus_model::data::{CustomData, DataType};
use nautilus_model::identifiers::InstrumentId;
use nautilus_persistence::backend::catalog::ParquetDataCatalog;
use nautilus_serialization::arrow::custom::ensure_custom_data_registered;
use serde::Deserialize;

use historical_events::FundingRateEvent;
use pipeline::url::derive_symbol;

const STEP_MS: i64 = 8 * 3_600_000;
const NS_PER_MS: u64 = 1_000_000;
/// Most rates Bybit returns per request.
const PAGE: i64 = 200;
/// Far above what Bybit ever charges for 8 hours, so anything higher is a broken answer.
const MAX_RATE: f64 = 0.05;

#[derive(Parser)]
#[command(about = "Fetch Bybit funding rates into a NautilusTrader catalog")]
struct Cli {
    #[arg(long, default_value = "BTCUSD-INVERSE.BYBIT")]
    instrument_id: String,

    #[arg(long, default_value = "2019-10-01", help = "First day")]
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

    ensure_custom_data_registered::<FundingRateEvent>();
    let catalog = ParquetDataCatalog::new(&cli.catalog, None, None, None, None);
    let missing = catalog.get_missing_intervals_for_request(
        midnight_ms(cli.start) as u64 * NS_PER_MS,
        midnight_ms(end + Days::new(1)) as u64 * NS_PER_MS - 1,
        "custom/FundingRateEvent",
        Some(&cli.instrument_id),
    )?;

    // The catalog starts its own runtime and panics inside another one, so only the
    // requests run in here.
    let runtime = tokio::runtime::Runtime::new()?;
    let client = reqwest::Client::builder()
        .user_agent("Mozilla/5.0")
        .timeout(Duration::from_secs(30))
        .build()?;
    let mut total = 0;
    for (first, last) in missing.into_iter().filter_map(|(from, to)| settlements(from, to)) {
        let rates = runtime.block_on(rates(&client, &cli.instrument_id, first, last))?;
        let expected = (last - first) / STEP_MS + 1;
        println!("{} to {}: {} of {expected} rates", show(first), show(last), rates.len());
        total += rates.len();
        catalog.write_custom_data_batch(events(&cli.instrument_id, &rates), None, None, None)?;
    }
    println!("{total} new rates stored in {}", cli.catalog.display());
    Ok(())
}

fn events(instrument_id: &str, rates: &[(i64, f64)]) -> Vec<CustomData> {
    let iid = InstrumentId::from(instrument_id);
    // The identifier becomes the folder name, which the backtest selects by.
    let data_type = DataType::new("FundingRateEvent", None, Some(instrument_id.to_string()));
    rates
        .iter()
        .map(|&(ts_ms, rate)| {
            let ts = UnixNanos::from(ts_ms as u64 * NS_PER_MS);
            // Bybit's history has no mark price. Zero means: use the last traded price.
            let event = FundingRateEvent { instrument_id: iid, rate, mark_price: 0.0, ts_event: ts, ts_init: ts };
            CustomData::new(Arc::new(event), data_type.clone())
        })
        .collect()
}

// ─── Bybit ───────────────────────────────────────────────────────────────────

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
    list: Vec<Settlement>,
}

#[derive(Deserialize)]
struct Settlement {
    #[serde(rename = "fundingRateTimestamp")]
    timestamp: String,
    #[serde(rename = "fundingRate")]
    rate: String,
}

/// Time (ms) and rate of every settlement from `first` to `last`, both included.
async fn rates(
    client: &reqwest::Client,
    instrument_id: &str,
    first: i64,
    last: i64,
) -> anyhow::Result<Vec<(i64, f64)>> {
    let category = if instrument_id.contains("INVERSE") { "inverse" } else { "linear" };
    let symbol = derive_symbol(instrument_id);
    let mut rates = Vec::new();
    for start in (first..=last).step_by((PAGE * STEP_MS) as usize) {
        let end = last.min(start + (PAGE - 1) * STEP_MS);
        let url = format!(
            "https://api.bybit.com/v5/market/funding/history?category={category}&symbol={symbol}\
             &limit={PAGE}&startTime={start}&endTime={end}",
        );
        let body = client.get(&url).send().await?.error_for_status()?.bytes().await?;
        let response: Response = serde_json::from_slice(&body)
            .with_context(|| format!("unexpected answer for {}", show(start)))?;
        ensure!(response.ret_code == 0, "Bybit error {}: {}", response.ret_code, response.ret_msg);
        for settlement in response.result.list {
            rates.push((settlement.timestamp.parse()?, settlement.rate.parse()?));
        }
    }
    checked(rates, first, last)
}

/// Sorts the rates and refuses anything that is not a clean 8-hour series. Missing rates are
/// fine.
fn checked(mut rates: Vec<(i64, f64)>, first: i64, last: i64) -> anyhow::Result<Vec<(i64, f64)>> {
    rates.sort_by_key(|r| r.0);
    for (i, &(ts, rate)) in rates.iter().enumerate() {
        let at = show(ts);
        ensure!((first..=last).contains(&ts) && ts % STEP_MS == 0, "unexpected settlement at {at}");
        ensure!(rate.abs() <= MAX_RATE, "funding rate {rate} at {at}");
        ensure!(i == 0 || rates[i - 1].0 < ts, "two rates at {at}");
    }
    Ok(rates)
}

// ─── Time ────────────────────────────────────────────────────────────────────

/// First and last settlement (ms) between two times (ns), if there is one.
fn settlements(from_ns: u64, to_ns: u64) -> Option<(i64, i64)> {
    let step_ns = STEP_MS as u64 * NS_PER_MS;
    let first = from_ns.div_ceil(step_ns) as i64 * STEP_MS;
    let last = (to_ns / step_ns) as i64 * STEP_MS;
    (first <= last).then_some((first, last))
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
    fn finds_the_settlements_in_a_period() {
        assert_eq!(
            settlements(ns("2021-12-01 00:01"), ns("2021-12-03 00:00") - 1),
            Some((ms("2021-12-01 08:00"), ms("2021-12-02 16:00")))
        );
        assert_eq!(settlements(ns("2021-12-01 16:00") + 1, ns("2021-12-02 00:00") - 1), None);
    }

    #[test]
    fn sorts_rates_and_refuses_bad_ones() {
        let (a, b) = (ms("2021-12-01 00:00"), ms("2021-12-01 08:00"));
        let check = |rates: &[(i64, f64)]| checked(rates.to_vec(), a, b);

        assert_eq!(check(&[(b, -0.0002), (a, 0.0001)]).unwrap(), [(a, 0.0001), (b, -0.0002)]);
        assert!(check(&[(a, 0.0001), (a, 0.0001)]).is_err());
        assert!(check(&[(a, f64::NAN)]).is_err());
        assert!(check(&[(a, 0.5)]).is_err());
        assert!(check(&[(a + 4 * 3_600_000, 0.0001)]).is_err());
        assert!(check(&[(b + STEP_MS, 0.0001)]).is_err());
    }
}
