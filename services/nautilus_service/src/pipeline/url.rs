use chrono::NaiveDate;

pub fn symbol_earliest(symbol: &str) -> NaiveDate {
    match symbol.to_uppercase().as_str() {
        "BTCUSD" => NaiveDate::from_ymd_opt(2019, 10, 1).unwrap(),
        _        => NaiveDate::from_ymd_opt(2020, 1, 1).unwrap(),
    }
}

pub fn bybit_url(symbol: &str, date: NaiveDate) -> String {
    format!(
        "https://public.bybit.com/trading/{symbol}/{symbol}{date}.csv.gz",
        date = date.format("%Y-%m-%d"),
    )
}

/// Derive the Bybit symbol (e.g. "BTCUSD") from a Nautilus instrument id
/// ("BTCUSD-INVERSE.BYBIT").
pub fn derive_symbol(instrument_id: &str) -> String {
    for suffix in ["-INVERSE", "-LINEAR", "-SPOT"] {
        if let Some(pos) = instrument_id.find(suffix) {
            return instrument_id[..pos].to_string();
        }
    }
    instrument_id
        .split('.')
        .next()
        .unwrap_or(instrument_id)
        .to_string()
}
