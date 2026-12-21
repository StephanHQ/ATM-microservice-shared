use std::{env, fs, path::PathBuf};

use historical_events::FundingRateEvent;
use nautilus_core::UnixNanos;
use nautilus_model::data::Data;
use nautilus_persistence::backend::catalog::ParquetDataCatalog;
use nautilus_serialization::arrow::custom::ensure_custom_data_registered;

fn read_rates(
    catalog: &mut ParquetDataCatalog,
    instrument: &str,
    first_ns: u64,
    last_ns: u64,
) -> anyhow::Result<Vec<(u64, f64)>> {
    let ids = [instrument.to_string()];
    let start = Some(UnixNanos::from(first_ns));
    let end = Some(UnixNanos::from(last_ns));
    let files = catalog.list_parquet_files_with_criteria(
        "custom/FundingRateEvent", Some(&ids), start, end,
    )?;
    let mut rates = Vec::new();
    for file in files {
        for row in catalog.query_custom_data_dynamic(
            "FundingRateEvent", Some(&ids), start, end, None, Some(vec![file]), false,
        )? {
            let Data::Custom(row) = row else {
                anyhow::bail!("catalog returned unexpected data type");
            };
            let event = row.data.as_any().downcast_ref::<FundingRateEvent>().unwrap();
            assert_eq!(event.instrument_id.to_string(), instrument);
            assert_eq!(event.ts_event, event.ts_init);
            assert_eq!(event.mark_price, 0.0);
            rates.push((event.ts_event.as_u64(), event.rate));
        }
    }
    rates.sort_by_key(|row| row.0);
    Ok(rates)
}

fn main() -> anyhow::Result<()> {
    let mut args = env::args_os().skip(1).map(PathBuf::from);
    let catalog_path = args.next().expect("catalog path");
    let funding_csv = args.next().expect("verified funding CSV path");
    let instrument = "BTCUSD-INVERSE.BYBIT";
    let rates = fs::read_to_string(funding_csv)?;
    let expected: Vec<(u64, f64)> = rates
        .lines()
        .skip(1)
        .map(|line| {
            let (timestamp, rate) = line.split_once(',').expect("CSV record");
            (timestamp.parse::<u64>().unwrap() * 1_000_000, rate.parse().unwrap())
        })
        .collect();
    ensure_custom_data_registered::<FundingRateEvent>();
    let mut catalog = ParquetDataCatalog::new(&catalog_path, None, None, None, None);
    let loaded = read_rates(&mut catalog, instrument, expected[0].0, expected.last().unwrap().0)?;
    anyhow::ensure!(loaded.len() == expected.len(), "unexpected funding row count {}", loaded.len());
    anyhow::ensure!(loaded == expected, "loaded rates differ from Bybit API records");

    // 31 October to 1 November exercises both adjacent UTC boundaries and
    // adjacent files when using the archived monthly fixture.
    const DAY_NS: u64 = 24 * 60 * 60 * 1_000_000_000;
    let mut adjacent = Vec::new();
    for day in [30, 31] {
        let start_ns = expected[0].0 + day * DAY_NS;
        let day_rates = read_rates(&mut catalog, instrument, start_ns, start_ns + DAY_NS - 1)?;
        anyhow::ensure!(day_rates.len() == 3, "expected exactly three UTC-day settlements");
        adjacent.extend(day_rates);
    }
    anyhow::ensure!(adjacent == expected[90..96], "a slice dropped or repeated a settlement");
    println!("Nautilus verified {} exact funding records and adjacent UTC slices", loaded.len());
    Ok(())
}
