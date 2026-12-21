use serde::Deserialize;
use serde_json::Value as JsonValue;

#[derive(Deserialize)]
pub struct NodeConfig {
    pub bybit: BybitConfig,
    pub redis: RedisConfig,
    #[serde(default)]
    pub catalog: CatalogConfig,
    #[serde(default)]
    pub logging: LoggingConfig,
    #[serde(default)]
    pub node: NodeMeta,
    #[serde(default)]
    pub risk: RiskConfig,
    #[serde(default)]
    pub actors: ActorsConfig,
    #[serde(default = "defaults::metrics_port")]
    pub metrics_port: u16,
}

#[derive(Deserialize, Clone)]
pub struct RiskConfig {
    #[serde(default = "defaults::risk_submit_rate")]
    pub max_order_submit_rate: u32,
    #[serde(default = "defaults::risk_modify_rate")]
    pub max_order_modify_rate: u32,
    #[serde(default = "defaults::risk_notional_usd")]
    pub max_notional_per_order_usd: f64,
    #[serde(default = "defaults::risk_max_position")]
    pub max_position_per_instrument: u32,
    #[serde(default = "defaults::bypass_in_backtest")]
    pub bypass_in_backtest: bool,
}

impl Default for RiskConfig {
    fn default() -> Self {
        Self {
            max_order_submit_rate:       defaults::risk_submit_rate(),
            max_order_modify_rate:       defaults::risk_modify_rate(),
            max_notional_per_order_usd:  defaults::risk_notional_usd(),
            max_position_per_instrument: defaults::risk_max_position(),
            bypass_in_backtest:          defaults::bypass_in_backtest(),
        }
    }
}

#[derive(Deserialize)]
pub struct CatalogConfig {
    #[serde(default = "defaults::catalog_path")]
    pub path: String,
    /// Automatically download missing historical days on startup.
    #[serde(default = "defaults::bootstrap")]
    pub bootstrap: bool,
    #[serde(default = "defaults::price_prec")]
    pub price_prec: u8,
    #[serde(default = "defaults::size_prec")]
    pub size_prec: u8,
}

impl Default for CatalogConfig {
    fn default() -> Self {
        Self {
            path:       defaults::catalog_path(),
            bootstrap:  defaults::bootstrap(),
            price_prec: defaults::price_prec(),
            size_prec:  defaults::size_prec(),
        }
    }
}

#[derive(Deserialize)]
pub struct BybitConfig {
    pub symbols: Vec<String>,
    pub product_type: String,
    #[serde(default)]
    pub is_testnet: bool,
    #[serde(default)]
    pub bar_types: Vec<BarTypeSpec>,
}

#[derive(Deserialize)]
pub struct BarTypeSpec {
    pub step: u32,
    pub aggregation: String,
}

#[derive(Deserialize)]
pub struct RedisConfig {
    #[serde(default = "defaults::redis_host")]
    pub host: String,
    #[serde(default = "defaults::redis_port")]
    pub port: u16,
    #[serde(default = "defaults::streams_prefix")]
    pub streams_prefix: String,
}

impl RedisConfig {
    pub fn url(&self) -> String {
        format!("redis://{}:{}", self.host, self.port)
    }
}

impl Default for RedisConfig {
    fn default() -> Self {
        Self {
            host: defaults::redis_host(),
            port: defaults::redis_port(),
            streams_prefix: defaults::streams_prefix(),
        }
    }
}

#[derive(Deserialize, Default)]
pub struct LoggingConfig {
    #[serde(default = "defaults::log_level")]
    pub level: String,
    #[serde(default = "defaults::log_level_file")]
    pub level_file: String,
    #[serde(default)]
    pub log_colors: bool,
}

#[derive(Deserialize)]
pub struct NodeMeta {
    #[serde(default = "defaults::trader_id")]
    pub trader_id: String,
    #[serde(default)]
    pub instance_id: String,
}

impl Default for NodeMeta {
    fn default() -> Self {
        Self {
            trader_id: defaults::trader_id(),
            instance_id: String::new(),
        }
    }
}

#[derive(Deserialize, Clone)]
pub struct TickFanoutActorConfig {
    pub instrument_id: String,
}

#[derive(Deserialize, Clone)]
pub struct OrderBookActorConfig {
    pub instrument_id: String,
    #[serde(default = "defaults::book_depth")]
    pub depth: usize,
    #[serde(default = "defaults::book_max_hz")]
    pub max_publish_hz: u32,
}

#[derive(Deserialize, Default)]
pub struct ActorsConfig {
    #[serde(default)]
    pub tick_fanout: Vec<TickFanoutActorConfig>,
    #[serde(default)]
    pub order_book: Vec<OrderBookActorConfig>,
    #[serde(default)]
    pub cvd_obv: Vec<CvdObvActorConfig>,
    #[serde(default)]
    pub market_profile: Vec<MarketProfileActorConfig>,
    #[serde(default)]
    pub trend_reversal: Vec<TrendReversalActorConfig>,
    #[serde(default)]
    pub indicator: Vec<IndicatorActorConfig>,
    #[serde(default)]
    pub pivot_indicator: Vec<PivotActorConfig>,
    #[serde(default)]
    pub strategy: Vec<StrategyActorConfig>,
    #[serde(default)]
    pub bar_publisher: Vec<BarPublisherActorConfig>,
    #[serde(default)]
    pub portfolio_stats: Vec<PortfolioStatsActorConfig>,
    #[serde(default)]
    pub tr_strategy: Vec<TrStrategyActorConfig>,
    #[serde(default)]
    pub cctr_tr: Vec<CctrStrategyConfig>,
    #[serde(default)]
    pub bar_strategy: Vec<BarOrderStrategyConfig>,
    #[serde(default)]
    pub risk_guard: Vec<RiskGuardActorConfig>,
    #[serde(default)]
    pub bracket_watchdog: Vec<BracketWatchdogConfig>,
    #[serde(default)]
    pub session_template: Vec<SessionTemplateActorConfig>,
}

#[derive(Deserialize, Clone)]
pub struct CvdObvActorConfig {
    pub instrument_id: String,
    #[serde(default = "defaults::cvd_interval_ms")]
    pub interval_ms: i64,
}

#[derive(Deserialize, Clone)]
pub struct MarketProfileActorConfig {
    pub instrument_id: String,
    #[serde(default = "defaults::mp_interval_ms")]
    pub interval_ms: i64,
    #[serde(default = "defaults::price_tick")]
    pub price_tick: f64,
}

#[derive(Deserialize, Clone)]
pub struct SessionTemplateActorConfig {
    pub instrument_id: String,
    /// Session window length in hours. 24 = classic UTC day; use 4 for 4H,
    /// 6 for half-day, etc.
    #[serde(default = "defaults::session_template_hours")]
    pub session_hours: u32,
    /// Rolling-window size for the 5m/10m ACR trackers.
    #[serde(default = "defaults::session_template_acr_period")]
    pub acr_period: usize,
}

#[derive(Deserialize, Clone)]
pub struct TrendReversalActorConfig {
    pub instrument_id: String,
    #[serde(default = "defaults::tick_trend")]
    pub tick_trend: f64,
    #[serde(default = "defaults::tick_reversal")]
    pub tick_reversal: f64,
    /// Minimum price increment for the instrument (e.g. 0.5 for BTCUSD-INVERSE).
    /// Used to round wick high/low values, eliminating f64 noise from raw tick prices.
    #[serde(default = "defaults::price_tick")]
    pub price_tick: f64,
}

#[derive(Deserialize, Clone)]
pub struct BarPublisherActorConfig {
    pub instrument_id: String,
    pub bar_step: u32,
    pub bar_aggregation: String,
}

#[derive(Deserialize, Clone)]
pub struct StrategyActorConfig {
    pub instrument_id: String,
    pub bar_step: u32,
    pub bar_aggregation: String,
    pub strategy_id: String,
    pub label: Option<String>,
    #[serde(default = "defaults::empty_object")]
    pub params: JsonValue,
}

#[derive(Deserialize, Clone)]
pub struct IndicatorSpec {
    pub name: String,
    pub label: Option<String>,
    #[serde(default = "defaults::empty_object")]
    pub params: JsonValue,
}

#[derive(Deserialize, Clone)]
pub struct IndicatorActorConfig {
    pub instrument_id: String,
    pub bar_step: u32,
    pub bar_aggregation: String,
    #[serde(default)]
    pub indicators: Vec<IndicatorSpec>,
}

#[derive(Deserialize, Clone)]
pub struct PivotActorConfig {
    pub instrument_id: String,
    pub bar_step: u32,
    pub bar_aggregation: String,
    pub indicator_name: String,
    pub label: Option<String>,
    #[serde(default = "defaults::empty_object")]
    pub params: JsonValue,
}

#[derive(Deserialize, Clone)]
pub struct TrStrategyActorConfig {
    pub instrument_id: String,
    pub tick_trend: f64,
    pub tick_reversal: f64,
    pub strategy_id: String,
    pub label: Option<String>,
    #[serde(default = "defaults::empty_object")]
    pub params: JsonValue,
}

#[derive(Deserialize, Clone)]
pub struct PortfolioStatsActorConfig {
    pub instrument_id: String,
    /// Full NautilusTrader StrategyId to filter on (must contain a dash, e.g.
    /// "CctrStrategy-BTCUSD-INVERSE.BYBIT-44x26-cctr_tr44x26").
    /// If omitted, subscribes to all position events for this instrument.
    pub strategy_id: Option<String>,
    #[serde(default = "defaults::publish_interval_s")]
    pub publish_interval_s: u64,
}

#[derive(Deserialize, Clone)]
pub struct CctrStrategyConfig {
    pub instrument_id: String,
    pub strategy_id: String,
    pub tick_trend: f64,
    pub tick_reversal: f64,
    pub label: Option<String>,
    #[serde(default = "defaults::trade_size")]
    pub trade_size: String,
    #[serde(default = "defaults::empty_object")]
    pub params: serde_json::Value,
    /// Override bracket-order behaviour. None = infer from constructor (live→true, backtest→false).
    pub use_bracket_orders: Option<bool>,
    /// When false: emit Redis signals only, no order submission. Mirrors StrategyActor behaviour.
    #[serde(default = "defaults::submit_orders")]
    pub submit_orders: bool,
    /// Decimal places used when converting stop_loss/take_profit f64 to Price.
    #[serde(default = "defaults::price_precision")]
    pub price_precision: u8,
    /// Interval (seconds) between cache-vs-state divergence checks. Default 60.
    #[serde(default = "defaults::state_check_interval_s")]
    pub state_check_interval_s: u64,
    /// Persist Pos state to Redis for crash recovery. Default false (safe for backtest).
    #[serde(default)]
    pub enable_state_persistence: bool,
    /// Order execution algorithm. Default = market (single order). Set "twap" to slice.
    #[serde(default)]
    pub execution: ExecutionConfig,
    /// Decimal places used when creating order/position quantities.
    /// Must match the instrument's size_precision in the catalog.
    #[serde(default)]
    pub size_precision: u8,
    /// Fraction of account equity to risk per trade (e.g. 0.01 = 1%).
    /// When > 0, overrides `trade_size` with a dynamically computed quantity.
    /// When = 0 (default), falls back to fixed `trade_size`.
    #[serde(default)]
    pub risk_pct: f64,
    /// Product type for position-sizing math:
    ///   - "inverse" (default): contract face is in quote (USD); P&L in
    ///     base (BTC). `effective_qty` uses `balance × risk_pct × entry² /
    ///     sl_dist`.
    ///   - "linear":  contract face is in base; P&L in quote (USDT).
    ///     `effective_qty` uses `balance × risk_pct / sl_dist`.
    /// Must match the instrument's actual product type. Propagated from
    /// the `[instrument]` section by `backtest_runner`/`main.rs`.
    #[serde(default = "defaults::product_type_inverse")]
    pub product_type: String,
    /// Optional in-strategy circuit-breaker thresholds. Suppresses new entry
    /// signals for the rest of the UTC day once any threshold trips; daily
    /// counters reset on day rollover.
    pub circuit_breaker: Option<CircuitBreakerConfig>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct CircuitBreakerConfig {
    /// Pause new entries after N losing round-trips in a row.
    #[serde(default = "defaults::cb_max_consecutive_losses")]
    pub max_consecutive_losses: u32,
    /// Pause new entries when cumulative day P&L breaches this USD loss.
    #[serde(default = "defaults::cb_max_daily_loss_usd")]
    pub max_daily_loss_usd: f64,
    /// Hard cap on closed round-trips per day (runaway-FSM safety).
    #[serde(default = "defaults::cb_max_trades_per_day")]
    pub max_trades_per_day: u32,
}

/// How the strategy submits entry orders.
///
/// algorithm = "market" (default) — single market order.
/// algorithm = "twap"             — slice into `twap_slices` pieces sent `twap_interval_secs` apart.
#[derive(Deserialize, Clone, Default)]
pub struct ExecutionConfig {
    #[serde(default = "defaults::exec_algorithm")]
    pub algorithm: String,
    /// Number of equal-size slices for TWAP. Default 5.
    #[serde(default = "defaults::twap_slices")]
    pub twap_slices: u32,
    /// Seconds between TWAP slice submissions. Default 6.
    #[serde(default = "defaults::twap_interval_secs")]
    pub twap_interval_secs: u64,
}

#[derive(Deserialize, Clone)]
pub struct BarOrderStrategyConfig {
    pub instrument_id: String,
    pub bar_step: u32,
    pub bar_aggregation: String,
    pub strategy_id: String,
    #[serde(default = "defaults::empty_object")]
    pub params: JsonValue,
    #[serde(default = "defaults::trade_size")]
    pub trade_size: String,
    pub label: Option<String>,
    /// Subscribe to trade ticks and enrich bars with CVD/delta/buy-sell volume.
    /// Required for strategies that use order-flow fields (e.g. `range_trading`).
    pub with_tick_enrichment: Option<bool>,
    /// Override bracket-order behaviour. None = infer from constructor (live→true, backtest→false).
    pub use_bracket_orders: Option<bool>,
    /// When false: emit Redis signals only, no order submission. Mirrors StrategyActor behaviour.
    #[serde(default = "defaults::submit_orders")]
    pub submit_orders: bool,
    /// Decimal places used when converting stop_loss/take_profit f64 to Price.
    #[serde(default = "defaults::price_precision")]
    pub price_precision: u8,
    /// Interval (seconds) between cache-vs-state divergence checks. Default 60.
    #[serde(default = "defaults::state_check_interval_s")]
    pub state_check_interval_s: u64,
    /// Persist Pos state to Redis for crash recovery. Default false (safe for backtest).
    #[serde(default)]
    pub enable_state_persistence: bool,
    /// Where to write the Parquet sweep census (`SfpSweepEvent`). None = disabled.
    ///
    /// **Must be a fresh, run-scoped directory** — e.g. `exports/sfp_census/<run_id>/`.
    /// Never point this at `data.catalog_path`: `write_custom_data_batch` SKIPS the
    /// write and returns Ok if the target file already exists, logging only at
    /// `info!` — which both launchers filter out via `RUST_LOG=warn`. Re-running a
    /// fixed strategy over the same window would then silently keep the STALE
    /// census and report success. A fresh dir per run makes that unrepresentable.
    #[serde(default)]
    pub census_path: Option<String>,
}

#[derive(Deserialize, Clone)]
pub struct BracketWatchdogConfig {
    pub instrument_ids: Vec<String>,
    #[serde(default = "defaults::bw_check_interval_s")]
    pub check_interval_s: u64,
    #[serde(default)]
    pub auto_repair: bool,
    #[serde(default = "defaults::bw_emergency_sl_pct")]
    pub emergency_sl_pct: f64,
    #[serde(default = "defaults::bw_emergency_tp_pct")]
    pub emergency_tp_pct: f64,
    #[serde(default = "defaults::bw_orphan_cancel_grace_s")]
    pub orphan_cancel_grace_s: u64,
    #[serde(default = "defaults::price_precision")]
    pub price_precision: u8,
}

#[derive(Deserialize, Clone)]
pub struct RiskGuardActorConfig {
    pub instrument_ids: Vec<String>,
    #[serde(default = "defaults::rg_max_daily_loss_btc")]
    pub max_daily_loss_btc: f64,
    #[serde(default = "defaults::rg_max_daily_loss_usd")]
    pub max_daily_loss_usd: f64,
    #[serde(default = "defaults::rg_max_concurrent_positions")]
    pub max_concurrent_positions: usize,
    #[serde(default = "defaults::rg_max_consecutive_losses")]
    pub max_consecutive_losses: u32,
    #[serde(default = "defaults::rg_max_trades_per_day")]
    pub max_trades_per_day: u32,
    // ── Portfolio kill rules ──────────────────────────────────────────
    /// B1: Halt all trading when peak-to-trough account drawdown exceeds
    /// this fraction. Requires manual reset (does not auto-reset on day
    /// rollover) — see `drawdown_requires_manual_reset`.
    #[serde(default = "defaults::rg_max_account_dd_pct")]
    pub max_account_drawdown_pct: f64,
    /// Whether breaching `max_account_drawdown_pct` requires an operator
    /// to publish `risk_guard:reset` on Redis to resume. Default true.
    #[serde(default = "defaults::rg_dd_manual_reset")]
    pub drawdown_requires_manual_reset: bool,
    /// B2: Halt for the remainder of the UTC day if cumulative day P&L
    /// drops below `-pct × day_start_equity`. Auto-resets on rollover.
    #[serde(default = "defaults::rg_max_daily_loss_pct_eq")]
    pub max_daily_loss_pct_of_equity: f64,
    /// B3: Strategies clamp new-entry quantity so notional / equity does
    /// not exceed this fraction. Defense against position-sizing bugs.
    #[serde(default = "defaults::rg_max_pos_pct_eq")]
    pub max_position_pct_of_equity: f64,
    /// B4: Strategies skip new entries when sum of gross notional across
    /// all open positions / equity already exceeds this fraction.
    #[serde(default = "defaults::rg_max_gross_pct_eq")]
    pub max_gross_exposure_pct: f64,
    /// B5: Periodic account-margin auto-check interval (seconds).
    #[serde(default = "defaults::rg_margin_check_secs")]
    pub margin_check_interval_secs: u64,
    /// B5: When equity / initial_margin < this fraction, the actor force-
    /// closes part of the largest position via reduce-only market order.
    #[serde(default = "defaults::rg_margin_force_close_threshold")]
    pub margin_force_close_threshold_pct: f64,
    /// B5: Fraction of the largest position to close per margin-check tick
    /// when the threshold is breached.
    #[serde(default = "defaults::rg_margin_force_close_size")]
    pub margin_force_close_size_pct: f64,
    /// A3: Position-reconciler check interval (seconds). 0 disables.
    #[serde(default = "defaults::rg_reconcile_interval")]
    pub reconcile_interval_secs: u64,
    /// A3: Trip the kill switch when |cache_qty - broker_qty| /
    /// max(|cache_qty|, |broker_qty|) > this ratio. Default 0.001 (0.1%).
    #[serde(default = "defaults::rg_reconcile_alarm")]
    pub reconcile_alarm_pct: f64,
}

/// Configuration for the WebSocket silence watchdog actor.
/// Catches WS connections that have logically gone dead even when the
/// vendored Bybit client thinks they're alive (no tick for N seconds).
#[derive(Deserialize, Clone)]
pub struct WsWatchdogConfig {
    pub instrument_ids: Vec<String>,
    /// Periodic check interval (seconds). Default 30s.
    #[serde(default = "defaults::ws_check_interval_s")]
    pub check_interval_s: u64,
    /// Log warn + emit Redis alert when silence exceeds this many seconds.
    #[serde(default = "defaults::ws_silence_warn_s")]
    pub silence_warn_secs: u64,
    /// Trigger a process exit (and rely on systemd `Restart=always` to
    /// reconnect) when silence exceeds this many seconds.
    #[serde(default = "defaults::ws_silence_reconnect_s")]
    pub silence_reconnect_secs: u64,
}

/// Configuration for the weekly cold-wallet sweeper actor. Disabled by
/// default — must be opted in via `enabled = true` plus address
/// whitelisting in Bybit's UI.
#[derive(Deserialize, Clone)]
pub struct ColdWalletConfig {
    /// Master switch. Default false (must opt in).
    #[serde(default)]
    pub enabled: bool,
    /// Whitelisted destination address in Bybit's withdraw allow-list.
    #[serde(default)]
    pub cold_address: String,
    /// Blockchain to withdraw on (e.g. "BTC", "ERC20", "ARBI").
    #[serde(default = "defaults::cw_chain")]
    pub chain: String,
    /// Keep this much working capital on exchange (BTC equivalent).
    /// Typically `2 × max_position_size_btc`.
    #[serde(default = "defaults::cw_working_capital_btc")]
    pub working_capital_btc: f64,
    /// Only sweep when excess > this threshold (avoid dust withdrawals).
    #[serde(default = "defaults::cw_min_sweep_threshold")]
    pub min_sweep_threshold_btc: f64,
    /// Interval between sweeps in days. Default 7.
    #[serde(default = "defaults::cw_sweep_interval_days")]
    pub sweep_interval_days: u32,
}

/// Parameters forwarded to `historical_aggregator` when `backtest_runner` auto-triggers it.
/// Mirrors the CLI flags of the aggregator binary exactly.
#[derive(Deserialize, Clone)]
pub struct AggregatorConfig {
    #[serde(default = "defaults::agg_session_kinds")]
    pub session_kinds: String,
    #[serde(default = "defaults::agg_profile_interval_ms")]
    pub profile_interval_ms: i64,
    #[serde(default = "defaults::agg_price_tick")]
    pub price_tick: f64,
}

impl Default for AggregatorConfig {
    fn default() -> Self {
        Self {
            session_kinds:       defaults::agg_session_kinds(),
            profile_interval_ms: defaults::agg_profile_interval_ms(),
            price_tick:          defaults::agg_price_tick(),
        }
    }
}

mod defaults {
    pub fn redis_host() -> String { "redis".to_string() }
    pub fn redis_port() -> u16 { 6379 }
    pub fn streams_prefix() -> String { "nautilus".to_string() }
    pub fn catalog_path() -> String { "/data/catalog".to_string() }
    pub fn bootstrap() -> bool { true }
    pub fn price_prec() -> u8 { 1 }
    pub fn size_prec() -> u8 { 0 }
    pub fn log_level() -> String { "INFO".to_string() }
    pub fn log_level_file() -> String { "DEBUG".to_string() }
    pub fn trader_id() -> String { "ATM-001".to_string() }
    pub fn cvd_interval_ms() -> i64 { 60_000 }
    pub fn mp_interval_ms() -> i64 { 86_400_000 }
    pub fn price_tick() -> f64 { 0.5 }
    pub fn tick_trend() -> f64 { 50.0 }
    pub fn tick_reversal() -> f64 { 50.0 }
    pub fn session_template_hours() -> u32 { 24 }
    pub fn session_template_acr_period() -> usize { 14 }
    pub fn empty_object() -> serde_json::Value { serde_json::Value::Object(Default::default()) }
    pub fn publish_interval_s() -> u64 { 60 }
    pub fn trade_size() -> String { "100".to_string() }
    pub fn risk_submit_rate() -> u32 { 10 }
    pub fn risk_modify_rate() -> u32 { 10 }
    pub fn risk_notional_usd() -> f64 { 100_000.0 }
    pub fn risk_max_position() -> u32 { 10_000 }
    pub fn bypass_in_backtest() -> bool { true }
    pub fn price_precision() -> u8 { 1 }
    pub fn state_check_interval_s() -> u64 { 60 }
    pub fn submit_orders() -> bool { true }
    pub fn rg_max_daily_loss_btc() -> f64 { 0.01 }
    pub fn rg_max_daily_loss_usd() -> f64 { 1000.0 }
    pub fn rg_max_concurrent_positions() -> usize { 5 }
    pub fn rg_max_consecutive_losses() -> u32 { 10 }
    pub fn rg_max_trades_per_day() -> u32 { 200 }
    pub fn cb_max_consecutive_losses() -> u32 { 10 }
    pub fn cb_max_daily_loss_usd() -> f64 { 100000.0 }
    pub fn cb_max_trades_per_day() -> u32 { 500 }

    // ── Portfolio kill rules (B1-B5) ──────────────────────────────
    pub fn rg_max_account_dd_pct() -> f64           { 0.15 }
    pub fn rg_dd_manual_reset() -> bool             { true }
    pub fn rg_max_daily_loss_pct_eq() -> f64        { 0.03 }
    pub fn rg_max_pos_pct_eq() -> f64               { 0.05 }
    pub fn rg_max_gross_pct_eq() -> f64             { 0.50 }
    pub fn rg_margin_check_secs() -> u64            { 60 }
    pub fn rg_margin_force_close_threshold() -> f64 { 0.80 }
    pub fn rg_margin_force_close_size() -> f64      { 0.20 }
    pub fn rg_reconcile_interval() -> u64           { 60 }
    pub fn rg_reconcile_alarm() -> f64              { 0.001 }

    // ── WS watchdog ────────────────────────────────────────────────
    pub fn ws_check_interval_s() -> u64     { 30 }
    pub fn ws_silence_warn_s() -> u64       { 60 }
    pub fn ws_silence_reconnect_s() -> u64  { 180 }

    // ── Cold wallet sweep ──────────────────────────────────────────
    pub fn cw_chain() -> String              { "BTC".to_string() }
    pub fn cw_working_capital_btc() -> f64   { 2.0 }
    pub fn cw_min_sweep_threshold() -> f64   { 0.05 }
    pub fn cw_sweep_interval_days() -> u32   { 7 }

    pub fn product_type_inverse() -> String  { "inverse".to_string() }
    pub fn bw_check_interval_s() -> u64 { 30 }
    pub fn bw_emergency_sl_pct() -> f64 { 0.005 }
    pub fn bw_emergency_tp_pct() -> f64 { 0.01 }
    pub fn bw_orphan_cancel_grace_s() -> u64 { 60 }
    pub fn metrics_port() -> u16 { 9090 }
    pub fn book_depth() -> usize { 10 }
    pub fn book_max_hz() -> u32 { 10 }
    pub fn exec_algorithm() -> String { "market".to_string() }
    pub fn twap_slices() -> u32 { 5 }
    pub fn twap_interval_secs() -> u64 { 6 }
    pub fn agg_session_kinds() -> String { "DAILY,4H,RTH,GLOBEX".to_string() }
    pub fn agg_profile_interval_ms() -> i64 { 30_000 }
    pub fn agg_price_tick() -> f64 { 0.5 }
}
