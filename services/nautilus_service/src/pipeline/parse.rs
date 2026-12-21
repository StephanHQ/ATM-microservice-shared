use std::fs::File;
use std::io::BufReader;
use std::mem::size_of;

use anyhow::Result;
use chrono::NaiveDate;
use flate2::read::GzDecoder;
use nautilus_core::UnixNanos;
use nautilus_model::data::TradeTick;
use nautilus_model::enums::AggressorSide;
use nautilus_model::identifiers::{InstrumentId, TradeId};
use nautilus_model::types::{Price, Quantity};

pub fn parse_ts_ns(ts_str: &str) -> Result<i64> {
    if let Some(dot) = ts_str.find('.') {
        let secs: i64 = ts_str[..dot].parse()?;
        let frac      = &ts_str[dot + 1..];
        let frac_padded = format!("{:0<9}", &frac[..frac.len().min(9)]);
        let nanos: i64 = frac_padded.parse()?;
        Ok(secs * 1_000_000_000 + nanos)
    } else {
        Ok(ts_str.parse::<i64>()? * 1_000_000_000)
    }
}

/// Stream-parse a gz tempfile, calling `on_chunk` whenever the in-memory
/// chunk crosses `chunk_size_bytes`. Returns total ticks parsed.
///
/// Designed to run inside `spawn_blocking`.
pub fn parse_stream<P, F>(
    gz_path:          P,
    iid:              InstrumentId,
    price_prec:       u8,
    size_prec:        u8,
    chunk_size_bytes: usize,
    day:              NaiveDate,
    mut on_chunk:     F,
) -> Result<usize>
where
    P: AsRef<std::path::Path>,
    F: FnMut(NaiveDate, Vec<TradeTick>) -> Result<()>,
{
    let f   = File::open(gz_path.as_ref())?;
    let gz  = GzDecoder::new(BufReader::with_capacity(1 << 20, f));
    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(true)
        .from_reader(gz);

    let tick_size = size_of::<TradeTick>().max(1);
    let approx_ticks = chunk_size_bytes / tick_size;
    let mut chunk: Vec<TradeTick> = Vec::with_capacity(approx_ticks);
    let mut total = 0usize;

    // Bybit CSV columns:
    //   pre-2025-06: timestamp, symbol, side, size, price, tickDirection, trdMatchID,
    //                grossValue, homeNotional, foreignNotional
    //   2025-06 +:   …all of the above… , RPI  ← column 10 (binary 0/1).
    // RPI = "Retail Price Improvement" — flags trades that filled against
    // Bybit's institutional-LP retail-only liquidity tier. RPI=1 trades are
    // empirically ~3000× larger than median and behave like forced/sweep
    // flow; we expose this flag downstream as ParsedTick.rpi.
    for (i, rec) in rdr.records().enumerate() {
        let rec = match rec { Ok(r) => r, Err(_) => continue };
        if rec.len() < 5 { continue; }

        let ts_str       = rec.get(0).unwrap_or("");
        let side_str     = rec.get(2).unwrap_or("");
        let size_str     = rec.get(3).unwrap_or("");
        let price_str    = rec.get(4).unwrap_or("");
        let trade_id_raw = rec.get(6).unwrap_or("").trim();
        let rpi_raw      = rec.get(10).unwrap_or("").trim();
        let is_rpi       = rpi_raw == "1";

        let ts_ns      = match parse_ts_ns(ts_str)  { Ok(v) => v, Err(_) => continue };
        let price: f64 = match price_str.parse()    { Ok(v) => v, Err(_) => continue };
        let size:  f64 = match size_str.parse()     { Ok(v) => v, Err(_) => continue };
        // Skip non-positive sizes and sub-tick dust (size < 10^-size_prec):
        // Nautilus' Quantity::new panics on size==0 after precision rounding.
        // Observed in XRPUSDT-LINEAR CSV starting 2025-09-22 where some rows
        // are dust trades below the configured lot precision.
        if size <= 0.0 || size * 10f64.powi(size_prec as i32) < 1.0 { continue; }

        let aggressor = if side_str.trim().eq_ignore_ascii_case("buy") {
            AggressorSide::Buyer
        } else {
            AggressorSide::Seller
        };
        let base_id = if trade_id_raw.is_empty() {
            format!("{}-{}", ts_ns, i)
        } else {
            trade_id_raw.to_string()
        };
        // Encode RPI flag as a non-hex sentinel ('R') in the LAST byte of the
        // trade_id. Bybit UUIDs are exactly 36 chars (StackStr's hard limit),
        // so we can't prepend or append — we overwrite. Decoder lives in
        // `TickFanoutActor::on_trade` (checks `trade_id.ends_with('R')`).
        // Non-RPI trade_ids always end in [0-9a-f] (UUID hex) or [0-9] (synthetic),
        // so 'R' is unambiguous. Collision risk within RPI cohort: ~1/16 on
        // the displaced char, but rest of UUID retains ~130 bits of entropy.
        let trade_id = if is_rpi {
            let mut bytes = base_id.into_bytes();
            if let Some(last) = bytes.last_mut() { *last = b'R'; } else { bytes.push(b'R'); }
            // Safe: we only replace a single ASCII byte → still valid UTF-8.
            unsafe { String::from_utf8_unchecked(bytes) }
        } else {
            base_id
        };

        chunk.push(TradeTick::new(
            iid,
            Price::new(price, price_prec),
            Quantity::new(size, size_prec),
            aggressor,
            TradeId::new(trade_id.as_str()),
            UnixNanos::from(ts_ns as u64),
            UnixNanos::from(ts_ns as u64),
        ));

        if chunk.len() * tick_size >= chunk_size_bytes {
            debug_assert!(chunk.windows(2).all(|w| w[0].ts_event <= w[1].ts_event));
            total += chunk.len();
            on_chunk(day, std::mem::replace(&mut chunk, Vec::with_capacity(approx_ticks)))?;
        }
    }

    if !chunk.is_empty() {
        debug_assert!(chunk.windows(2).all(|w| w[0].ts_event <= w[1].ts_event));
        total += chunk.len();
        on_chunk(day, chunk)?;
    }

    Ok(total)
}
