use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use chrono::NaiveDate;
use futures_util::StreamExt;
use rand::Rng;
use tempfile::NamedTempFile;
use tokio::io::AsyncWriteExt;
use tracing::{debug, warn};

use super::config::RetryPolicy;
use super::url::bybit_url;

pub enum FetchOutcome {
    /// Body streamed to a tempfile.
    Spooled { tmp: NamedTempFile, compressed_bytes: u64 },
    /// 404 — day not on archive (e.g. weekend/holiday/before listing).
    NotAvailable,
}

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("permanent: {0}")]
    Permanent(String),
    #[error("transient: {0}")]
    Transient(String),
}

impl FetchError {
    fn is_permanent(&self) -> bool {
        matches!(self, Self::Permanent(_))
    }
}

/// Download one day's CSV.gz with retry+backoff, spooling to a tempfile.
pub async fn fetch_day(
    client:    &reqwest::Client,
    symbol:    &str,
    date:      NaiveDate,
    retry:     &RetryPolicy,
    spool_dir: Option<&PathBuf>,
) -> Result<FetchOutcome> {
    let url = bybit_url(symbol, date);
    let mut attempt = 0u32;
    let mut delay   = retry.initial;

    loop {
        match try_fetch(client, &url, spool_dir).await {
            Ok(outcome)                                       => return Ok(outcome),
            Err(e) if e.is_permanent()                        => return Err(anyhow::anyhow!("{e}")),
            Err(e) if attempt + 1 >= retry.max_attempts       => {
                return Err(anyhow::anyhow!("{e} after {} attempts", attempt + 1));
            }
            Err(e) => {
                attempt += 1;
                warn!(symbol, %date, attempt, %e, "transient fetch error, retrying");
                let jitter: f64 = rand::thread_rng().gen_range(-0.25..=0.25);
                let sleep = mul_dur(delay, 1.0 + jitter);
                tokio::time::sleep(sleep).await;
                delay = (delay * 2).min(retry.max);
            }
        }
    }
}

fn mul_dur(d: Duration, f: f64) -> Duration {
    let ns = (d.as_nanos() as f64 * f).max(0.0) as u128;
    Duration::from_nanos(ns.min(u64::MAX as u128) as u64)
}

async fn try_fetch(
    client:    &reqwest::Client,
    url:       &str,
    spool_dir: Option<&PathBuf>,
) -> Result<FetchOutcome, FetchError> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| classify_reqwest(&e))?;

    let status = resp.status();
    if status.as_u16() == 404 {
        return Ok(FetchOutcome::NotAvailable);
    }
    // 403 from CloudFront is rate-limit / WAF block — NOT "day not on archive".
    // Treat as transient so the retry loop backs off and tries again.
    if status.is_server_error() || status.as_u16() == 429 || status.as_u16() == 403 {
        return Err(FetchError::Transient(format!("HTTP {status}")));
    }
    if !status.is_success() {
        return Err(FetchError::Permanent(format!("HTTP {status} for {url}")));
    }

    let mut tmp = match spool_dir {
        Some(d) => NamedTempFile::new_in(d)
            .map_err(|e| FetchError::Transient(format!("tempfile: {e}")))?,
        None => NamedTempFile::new()
            .map_err(|e| FetchError::Transient(format!("tempfile: {e}")))?,
    };

    let path  = tmp.path().to_path_buf();
    let std_f = tmp
        .as_file_mut()
        .try_clone()
        .map_err(|e| FetchError::Transient(format!("tempfile clone: {e}")))?;
    let mut f = tokio::fs::File::from_std(std_f);

    let mut total: u64 = 0;
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| classify_reqwest(&e))?;
        total += chunk.len() as u64;
        f.write_all(&chunk)
            .await
            .map_err(|e| FetchError::Transient(format!("write tempfile: {e}")))?;
    }
    f.flush()
        .await
        .map_err(|e| FetchError::Transient(format!("flush: {e}")))?;
    drop(f);

    debug!(%url, bytes = total, "spooled to {}", path.display());
    Ok(FetchOutcome::Spooled { tmp, compressed_bytes: total })
}

fn classify_reqwest(e: &reqwest::Error) -> FetchError {
    if e.is_timeout() || e.is_connect() || e.is_request() {
        FetchError::Transient(e.to_string())
    } else {
        FetchError::Permanent(e.to_string())
    }
}
