use metrics_exporter_prometheus::PrometheusBuilder;

// ── Metric name constants ─────────────────────────────────────────────────────

pub const ORDERS_SUBMITTED:    &str = "orders_submitted_total";
pub const ORDERS_REJECTED:     &str = "orders_rejected_total";
pub const ORDERS_CANCELED:     &str = "orders_canceled_total";
pub const FILL_LATENCY_MS:     &str = "fill_latency_ms";
pub const DECISION_LATENCY_US: &str = "decision_latency_us";
pub const POSITIONS_OPEN:      &str = "positions_open_count";
pub const EQUITY_BTC:          &str = "equity_btc";
pub const EQUITY_USD:          &str = "equity_usd";
pub const DRAWDOWN_PCT:        &str = "drawdown_pct";
pub const SIGNAL_EMISSIONS:    &str = "signal_emissions_total";
pub const SIGNAL_SUPPRESSIONS: &str = "signal_suppressions_total";
pub const KILL_SWITCH_ACTIVE:  &str = "kill_switch_active";
pub const BRACKET_LATENCY_MS:  &str = "bracket_latency_ms";

/// Install the Prometheus HTTP exporter on `port`.
/// Must be called once at startup, before any actor registers metrics.
pub fn init(port: u16) -> anyhow::Result<()> {
    PrometheusBuilder::new()
        .with_http_listener(([0, 0, 0, 0], port))
        .install()?;
    tracing::info!(port, "metrics: Prometheus exporter listening");
    Ok(())
}
