use std::time::Duration;
use anyhow::Context;

pub fn build_client(connect: Duration, request: Duration) -> anyhow::Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 \
             (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36",
        )
        .connect_timeout(connect)
        .timeout(request)
        .pool_max_idle_per_host(16)
        // Disable auto-decompression: we spool the raw gz body to tempfile
        // and let GzDecoder in parse.rs handle decompression.
        .gzip(false)
        .build()
        .context("Failed to build HTTP client")
}
