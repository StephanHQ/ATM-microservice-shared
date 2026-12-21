#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

/// Backtest runner — feeds trade ticks from the ParquetDataCatalog through CctrStrategy
/// using BacktestEngine in **streaming mode** (month-by-month), then publishes
/// per-round-trip BTC and USD PnL statistics to Redis + CSV.
///
/// Position model: OmsType::Hedging
///   Every entry signal opens an isolated Position; the matching exit closes it.
///   total_positions == round-trip count, and the analyzer's per-position stats
///   reflect actual per-trade outcomes rather than one continuously-held netted
///   position.
///
/// USD conversion: inverse perpetual, USD PnL of a closed position
///   pnl_usd = pnl_btc * avg_px_close
///   Equivalent to qty * (1 - entry/exit) for long (sign-flipped for short).
///   Each round-trip uses its own close price, so multi-month runs convert
///   correctly without a single global BTC price misrepresenting per-trade PnL.
///
/// Streaming mode keeps peak memory at ~1–2 GB per monthly chunk instead of
/// loading the entire 100+ GB dataset at once. A dedicated loader thread reads
/// each month's data while the engine processes the previous month, capped by
/// a sync_channel(2) for backpressure.
///
/// Usage: backtest_runner --config /app/config/backtest.toml
mod actors;
mod agg_manifest;
mod catalog_integrity;
mod checkpoint;
mod config;
#[cfg(test)]
mod engine_tests;
mod indicators;
mod metrics;
mod pipeline;
mod prefetch;
mod redis_publisher;
mod run_info;
mod strategies;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};

use anyhow::Context as _;
use chrono::{Datelike, NaiveDate};
use clap::Parser;
use tracing::info;

use nautilus_backtest::{
    config::{BacktestEngineConfig, SimulatedVenueConfig},
    engine::BacktestEngine,
};
use nautilus_common::cache::CacheConfig;
use nautilus_risk::engine::config::RiskEngineConfig;
use nautilus_core::UnixNanos;
use rust_decimal::Decimal;
use std::str::FromStr as _;
use nautilus_model::{
    data::{Data, HasTsInit as _},
    enums::{AccountType, BookType, OmsType},
    identifiers::{InstrumentId, Symbol, Venue},
    instruments::{CryptoPerpetual, Instrument, InstrumentAny},
    types::{Currency, Money, Price, Quantity},
};
use nautilus_execution::models::{
    fill::{FillModelAny, OneTickSlippageFillModel, ProbabilisticFillModel, ThreeTierFillModel},
    latency::{LatencyModel, StaticLatencyModel},
};
use nautilus_persistence::backend::catalog::ParquetDataCatalog;
use nautilus_serialization::arrow::custom::ensure_custom_data_registered;
use serde::Deserialize;

use historical_events::{
    FundingRateEvent, MarketProfileSnapshot, NakedPocEvent, NakedPocInvalidatedEvent,
    OpenInterestEvent, SinglePrintEvent, SinglePrintInvalidatedEvent, UntouchedOpenEvent,
    UntouchedOpenInvalidatedEvent,
};
use checkpoint::{Checkpoint, LoadResult, compute_config_fingerprint, compute_run_id, default_checkpoint_path};
use redis_publisher::run_publisher_loop;
use run_info::{ENGINE_VERSION, RunInfo, STRATEGY_VERSION, resolve_path};
use strategies::cctr::CctrStrategy;
use strategies::bar_strategy::BarOrderStrategy;
use actors::funding_rate::{FundingPayment, FundingRateActor};
use actors::liquidation_guard::LiquidationGuardActor;
use actors::session_template::SessionTemplateActor;
use actors::tick_fanout::TickFanoutActor;

// ─── CLI ─────────────────────────────────────────────────────────────────────

#[derive(Parser)]
#[command(version = concat!(
    env!("STRATEGY_CODE_VERSION"), " nautilus ", env!("NAUTILUS_ENGINE_VERSION")
))]
struct Cli {
    #[arg(long, default_value = "/app/config/backtest.toml")]
    config: String,
    /// Name of this run in the result files, e.g. `run023`. `bt.sh run` sets it.
    /// Default: `adhoc-<UTC time>-<label>`.
    #[arg(long)]
    run_id: Option<String>,
    /// Ignore any existing checkpoint and start the run from scratch.
    /// The checkpoint file (if any) is deleted before the run begins.
    #[arg(long)]
    no_resume: bool,
    /// Override the checkpoint directory. Defaults to `output.csv_path`.
    #[arg(long)]
    checkpoint_dir: Option<String>,
    /// If set, enables the L2 BookSnapshot replay path. Points at the
    /// orderbook catalog root (`.../data/book/`). When provided, the
    /// backtest constructs a `BookReplayActor` that streams per-day
    /// Parquet snapshots into the same `book_tx` channel the live actor
    /// fills, making `check_*_absorption_book` operate on real L2
    /// instead of falling back to candle-delta absorption.
    /// Example: --book-catalog /Volumes/ATM_project/nautilus_catalog
    #[arg(long)]
    book_catalog: Option<String>,
}

// ─── Config ──────────────────────────────────────────────────────────────────

#[derive(Deserialize, Default)]
#[serde(default)]
struct BacktestSimCfg {
    /// Mark price approximation source for SL checks.
    /// "midpoint" (default) — (high+low)/2 + mark_basis; conservative, backtest-safe.
    /// "ticker" — use live mark subscription; no-op in backtest, falls back to bar extremes.
    /// "funding_snap" — use FundingRateEvent.mark_price when non-zero, else midpoint.
    #[serde(default = "default_mark_price_source")]
    mark_price_source: String,
    /// Additive basis applied to midpoint estimate (price units). Default 0.0.
    mark_basis: f64,
    /// OMS type for the simulated venue.
    /// "hedging" (default) — every entry opens an isolated Position; per-trade P&L exact.
    /// "netting" — mirrors live Bybit behaviour; positions_closed() gives net-position rolls.
    #[serde(default = "default_oms_type")]
    oms_type: String,
    /// Extra prob_slippage added per $100k notional (BTCUSD-INVERSE: 1 contract = $1 face).
    /// Applied only when slippage.model = "probabilistic". Default 0.5.
    #[serde(default = "default_size_slippage_factor")]
    size_slippage_factor_per_100k: f64,
    /// Maintenance margin ratio below which a position is force-closed (e.g. 0.005 = 0.5%).
    #[serde(default = "default_maintenance_margin_pct")]
    maintenance_margin_pct: f64,
    /// Tick buffer applied below the bankruptcy price when submitting the liquidation close.
    #[serde(default = "default_liq_buffer_ticks")]
    liq_buffer_ticks: f64,
}

fn default_mark_price_source() -> String { "midpoint".to_string() }
fn default_oms_type() -> String { "hedging".to_string() }
fn default_size_slippage_factor() -> f64 { 0.5 }
fn default_maintenance_margin_pct() -> f64 { 0.005 }
fn default_liq_buffer_ticks() -> f64 { 1.0 }

#[derive(Deserialize)]
struct BacktestConfig {
    instrument: InstrumentCfg,
    strategy: StrategyCfg,
    /// Optional OHLCV bar strategy (e.g. `range_trading`). When present, the
    /// backtest runs this via `BarOrderStrategy` on engine-aggregated bars and
    /// skips the TR-bar `CctrStrategy` from `[strategy]`.
    #[serde(default)]
    bar_strategy: Option<config::BarOrderStrategyConfig>,
    data: DataCfg,
    output: OutputCfg,
    #[serde(default)]
    slippage: SlippageCfg,
    #[serde(default)]
    latency: LatencyCfg,
    #[serde(default)]
    backtest: BacktestSimCfg,
    #[serde(default)]
    aggregator: config::AggregatorConfig,
}

#[derive(Deserialize)]
struct InstrumentCfg {
    instrument_id: String,
    #[serde(default = "default_product_type")]
    product_type: String,
    /// Size precision (decimal places) matching the catalog ingestion --size-prec.
    /// Default 0 suits BTC/ETH/XRP/DOGE inverse/linear. Set to 1 for SOLUSDT, 2 for BNBUSDT.
    #[serde(default)]
    size_precision: u8,
    /// Bybit VIP-0 taker fee rate (0.055%). Applied to all market-order fills via MakerTakerFeeModel.
    #[serde(default = "default_taker_fee_pct")]
    taker_fee_pct: f64,
    /// Bybit VIP-0 maker fee rate (0.020%). Applied to limit-order fills.
    #[serde(default = "default_maker_fee_pct")]
    maker_fee_pct: f64,
}
fn default_taker_fee_pct() -> f64 { 0.00055 }
fn default_maker_fee_pct() -> f64 { 0.00020 }

#[derive(Deserialize)]
struct StrategyCfg {
    strategy_id: String,
    tick_trend: f64,
    tick_reversal: f64,
    #[serde(default)]
    label: Option<String>,
    #[serde(default = "default_trade_size")]
    trade_size: String,
    #[serde(default = "default_params")]
    params: serde_json::Value,
    #[serde(default)]
    execution: Option<config::ExecutionConfig>,
    #[serde(default)]
    risk_pct: f64,
    /// Optional in-strategy circuit breaker. When present, the strategy
    /// tracks consecutive losses + daily P&L itself and pauses new entries
    /// until the next UTC day rollover if any threshold is breached.
    #[serde(default)]
    circuit_breaker: Option<config::CircuitBreakerConfig>,
}

#[derive(Deserialize)]
struct DataCfg {
    catalog_path: String,
    start_date: String,
    end_date: String,
    /// Earliest date from which the aggregator should build the pivot catalog.
    /// Should be the first day of available tick data for the instrument.
    /// Defaults to start_date if omitted (backward-compatible, but means no
    /// historical NPOC/UO levels from before the backtest window).
    #[serde(default)]
    catalog_start_date: Option<String>,
    #[serde(default = "default_model_funding")]
    model_funding: bool,
    /// Give the strategy Bybit's open interest. Turn off to compare with live trading, which
    /// has none, or with results from before 2026-12-19.
    #[serde(default = "default_open_interest")]
    open_interest: bool,
    /// Number of days per streaming chunk. Lower values reduce peak memory;
    /// 7 (one week) is safe for the 2021 bull-run peak (~2.55 GB/week decompressed).
    #[serde(default = "default_chunk_days")]
    chunk_days: u32,
}

fn default_model_funding() -> bool { true }
fn default_open_interest() -> bool { true }
fn default_chunk_days() -> u32 { 7 }

#[derive(Deserialize)]
struct OutputCfg {
    redis_url: String,
    csv_path: String,
}

#[derive(Deserialize, Clone)]
#[serde(default)]
struct SlippageCfg {
    /// "none" | "fixed_ticks" | "probabilistic" | "three_tier"
    /// "three_tier" uses ThreeTierFillModel: 50 contracts at best, 30 at +1 tick, 20 at +2 ticks.
    model:        String,
    fixed_ticks:  u32,
    prob_no_slip: f64,
    prob_1_tick:  f64,
    // prob_2_tick / prob_3_tick removed: FillModelAny::Probabilistic caps fills at 1 tick via
    // is_slipped() -> bool. The 2/3-tick values were never applied to actual fills and inflated
    // cumulative_slippage_btc. Use model = "three_tier" for genuine multi-tick simulation.
}

impl Default for SlippageCfg {
    fn default() -> Self {
        Self {
            model:        "none".into(),
            fixed_ticks:  1,
            prob_no_slip: 1.0,
            prob_1_tick:  0.0,
        }
    }
}

#[derive(Deserialize, Clone)]
#[serde(default)]
struct LatencyCfg {
    /// "none" | "fixed" | "jitter"
    /// "jitter" uses a log-normal model: latency_ms = exp(mu + sigma * N(0,1)).
    model:            String,
    submit_to_ack_ms: u64,
    ack_to_fill_ms:   u64,
    /// Log-normal mu (ln-ms). e^3.9 ≈ 49ms median. Used when model = "jitter".
    jitter_mu:        f64,
    /// Log-normal sigma. Higher values widen the tail. 0.6 → P99 ≈ 200ms.
    jitter_sigma:     f64,
    /// Optional seed for the jitter RNG. None → non-deterministic.
    jitter_seed:      Option<u64>,
}

impl Default for LatencyCfg {
    fn default() -> Self {
        Self {
            model:            "none".into(),
            submit_to_ack_ms: 0,
            ack_to_fill_ms:   0,
            jitter_mu:        3.9,
            jitter_sigma:     0.6,
            jitter_seed:      None,
        }
    }
}

fn default_product_type() -> String {
    "inverse".to_string()
}
fn default_trade_size() -> String {
    "100".to_string()
}
fn default_params() -> serde_json::Value {
    serde_json::Value::Object(Default::default())
}

// ─── Slippage / latency model builders ───────────────────────────────────────

/// Returns the fill model for this backtest run.
/// "none"        → perfect fills, zero slippage.
/// "fixed_ticks" → always 1 tick of slippage.
/// "probabilistic" → binary 0/1-tick via is_slipped(); prob_slippage adjusted for order size.
/// "three_tier"  → 50 contracts at best, 30 at +1 tick, 20 at +2 ticks (ThreeTierFillModel).
fn build_fill_model(
    cfg: &SlippageCfg,
    trade_qty: f64,
    size_slippage_factor: f64,
) -> anyhow::Result<FillModelAny> {
    match cfg.model.as_str() {
        "none" => Ok(FillModelAny::default()),
        "fixed_ticks" => Ok(FillModelAny::OneTickSlippage(
            OneTickSlippageFillModel::default(),
        )),
        "probabilistic" => {
            // FillModelAny::Probabilistic models slippage as binary (0 or 1 tick) via
            // is_slipped()->bool. prob_2_tick/prob_3_tick were removed — use "three_tier"
            // for genuine multi-tick simulation.
            let base_prob = (1.0 - cfg.prob_no_slip).clamp(0.0, 1.0);
            // BTCUSD-INVERSE: 1 contract = $1 USD face value.
            let notional_usd = trade_qty * 1.0;
            let size_adj = (notional_usd / 100_000.0) * size_slippage_factor;
            let prob_slippage = (base_prob + size_adj).clamp(0.0, 1.0);
            let seed = derive_slippage_seed(cfg);
            Ok(FillModelAny::Probabilistic(
                ProbabilisticFillModel::new(1.0, prob_slippage, Some(seed))?,
            ))
        }
        "three_tier" => {
            let seed = derive_slippage_seed(cfg);
            Ok(FillModelAny::ThreeTier(
                ThreeTierFillModel::new(1.0, 0.0, Some(seed))?,
            ))
        }
        other => anyhow::bail!(
            "Unknown slippage.model={other:?}. Valid values: none, fixed_ticks, probabilistic, three_tier"
        ),
    }
}

/// Returns the latency model, or `None` for zero-latency simulation.
///
/// StaticLatencyModel adds `base_latency` to every operation, so we set
/// base=0 and put the full round-trip cost on `insert_latency` (used for
/// market/stop order submissions). Update/delete latency covers only
/// `submit_to_ack_ms` (order modify/cancel round-trip).
fn build_latency_model(cfg: &LatencyCfg) -> Option<Box<dyn LatencyModel>> {
    match cfg.model.as_str() {
        "none" | "" => None,
        "fixed" => {
            let total_ns = (cfg.submit_to_ack_ms + cfg.ack_to_fill_ms) * 1_000_000;
            let ack_ns   = cfg.submit_to_ack_ms * 1_000_000;
            Some(Box::new(StaticLatencyModel::new(
                UnixNanos::from(0u64),
                UnixNanos::from(total_ns),
                UnixNanos::from(ack_ns),
                UnixNanos::from(ack_ns),
            )))
        }
        "jitter" => {
            let base_ns = cfg.submit_to_ack_ms * 1_000_000;
            Some(Box::new(JitterLatencyModel::new(
                base_ns,
                cfg.jitter_mu,
                cfg.jitter_sigma,
                cfg.jitter_seed,
            )))
        }
        other => {
            tracing::warn!("Unknown latency.model={other:?}; defaulting to none");
            None
        }
    }
}

// ─── JitterLatencyModel ───────────────────────────────────────────────────────

/// Log-normal jitter latency model. Each call to get_insert_latency() samples
/// independently, producing bursty tail behaviour like real Bybit latency.
/// Uses Box-Muller transform to avoid requiring the rand_distr crate.
#[derive(Debug)]
struct JitterLatencyModel {
    /// Base (minimum) latency added to all sampled values, in nanoseconds.
    base_ns: u64,
    /// Log-normal mu parameter (ln-milliseconds). e^3.9 ≈ 49ms median.
    mu: f64,
    /// Log-normal sigma. 0.6 → P99 ≈ 200ms.
    sigma: f64,
    rng: std::cell::RefCell<rand::rngs::StdRng>,
}

impl JitterLatencyModel {
    fn new(base_ns: u64, mu: f64, sigma: f64, seed: Option<u64>) -> Self {
        use rand::SeedableRng as _;
        let rng = match seed {
            Some(s) => rand::rngs::StdRng::seed_from_u64(s),
            None    => rand::rngs::StdRng::from_entropy(),
        };
        Self { base_ns, mu, sigma, rng: std::cell::RefCell::new(rng) }
    }

    fn sample_ns(&self) -> u64 {
        use rand::Rng as _;
        let mut rng = self.rng.borrow_mut();
        // Box-Muller: two uniform samples → standard normal z.
        let u1: f64 = rng.gen_range(1e-15_f64..1.0_f64);
        let u2: f64 = rng.gen_range(0.0_f64..1.0_f64);
        let z = (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos();
        let latency_ms = (self.mu + self.sigma * z).exp().max(0.0);
        self.base_ns + (latency_ms * 1_000_000.0) as u64
    }
}

impl LatencyModel for JitterLatencyModel {
    fn get_insert_latency(&self) -> UnixNanos { UnixNanos::from(self.sample_ns()) }
    fn get_update_latency(&self) -> UnixNanos { UnixNanos::from(self.base_ns) }
    fn get_delete_latency(&self) -> UnixNanos { UnixNanos::from(self.base_ns) }
    fn get_base_latency(&self)   -> UnixNanos { UnixNanos::from(self.base_ns) }
}

/// Deterministic seed from probability values — same config → same RNG sequence.
fn derive_slippage_seed(cfg: &SlippageCfg) -> u64 {
    ((cfg.prob_no_slip * 1e9) as u64)
        .wrapping_add((cfg.prob_1_tick * 1e9) as u64)
        ^ 0xdead_beef_cafe_babe
}

// ─── Helpers ─────────────────────────────────────────────────────────────────

fn parse_date_to_nanos(date: &str) -> anyhow::Result<UnixNanos> {
    let nd = NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .with_context(|| format!("Invalid date: {date}"))?;
    let ts_secs = nd.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp();
    Ok(UnixNanos::from(ts_secs as u64 * 1_000_000_000))
}

fn date_to_nanos(d: NaiveDate) -> UnixNanos {
    let ts_secs = d.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp();
    UnixNanos::from(ts_secs as u64 * 1_000_000_000)
}

/// Advance to the 1st of the next calendar month.
fn first_of_next_month(d: NaiveDate) -> NaiveDate {
    if d.month() == 12 {
        NaiveDate::from_ymd_opt(d.year() + 1, 1, 1).unwrap()
    } else {
        NaiveDate::from_ymd_opt(d.year(), d.month() + 1, 1).unwrap()
    }
}

/// Split `[start, end)` into fixed-day `(chunk_start, chunk_end)` intervals.
/// Default `days=7` keeps peak Vec<Data> memory under ~2.55 GB even for the
/// high-volume 2021 bull-run months. The last interval is clamped to `end`.
fn chunk_intervals(start: NaiveDate, end: NaiveDate, days: u32) -> Vec<(NaiveDate, NaiveDate)> {
    use chrono::Duration;
    let mut intervals = Vec::new();
    let mut cursor = start;
    while cursor < end {
        let next = (cursor + Duration::days(days as i64)).min(end);
        intervals.push((cursor, next));
        cursor = next;
    }
    intervals
}

/// Build a `CryptoPerpetual` instrument definition from the TOML config.
///
/// Supports inverse perps (settle in base, e.g. BTCUSD / ETHUSD) and linear
/// USDT perps (settle in USDT, e.g. SOLUSDT / XRPUSDT). The symbol is parsed
/// from the `instrument_id` string; currencies are resolved via Nautilus'
/// built-in constructors. `price_tick` drives price precision and increment.
fn build_instrument(
    instrument_id:  &str,
    product_type:   &str,
    price_tick:     f64,
    size_precision: u8,
    taker_fee_pct:  f64,
    maker_fee_pct:  f64,
) -> anyhow::Result<InstrumentAny> {
    let iid = InstrumentId::from(instrument_id);
    // instrument_id format: "{SYMBOL}-{TYPE}.{VENUE}", e.g. "BTCUSD-INVERSE.BYBIT"
    let raw_sym = instrument_id.split('-').next().unwrap_or("BTCUSD");
    let sym = Symbol::from(raw_sym);

    let is_inverse = !product_type.eq_ignore_ascii_case("linear");

    // Derive base currency from symbol string.
    // Inverse:  "BTCUSD"  → "BTC"  (strip trailing "USD")
    // Linear:   "SOLUSDT" → "SOL"  (strip trailing "USDT")
    let base_str = if is_inverse {
        raw_sym.strip_suffix("USD").unwrap_or(raw_sym)
    } else {
        raw_sym.strip_suffix("USDT").unwrap_or(raw_sym)
    };
    let base = match base_str {
        "BTC"  => Currency::BTC(),
        "ETH"  => Currency::ETH(),
        "SOL"  => Currency::SOL(),
        "BNB"  => Currency::BNB(),
        "XRP"  => Currency::XRP(),
        "DOGE" => Currency::DOGE(),
        other  => anyhow::bail!("unsupported base currency '{other}' in instrument_id '{instrument_id}'"),
    };
    let (quote, settlement) = if is_inverse {
        (Currency::USD(), base.clone())
    } else {
        (Currency::USDT(), Currency::USDT())
    };

    // Price precision = number of decimal places in price_tick.
    let price_prec = if price_tick >= 1.0 {
        0u8
    } else {
        (-price_tick.log10().floor()) as u8
    };
    let price_inc_str = format!("{price_tick:.prec$}", prec = price_prec as usize);

    let inst = CryptoPerpetual::new(
        iid,
        sym,
        base,
        quote,
        settlement,
        is_inverse,
        price_prec,
        size_precision,
        Price::from(price_inc_str.as_str()),
        Quantity::new(1.0, size_precision),
        None, None, None, None, None, None, None, None,
        None, None,
        Decimal::from_str(&format!("{maker_fee_pct}")).ok(),
        Decimal::from_str(&format!("{taker_fee_pct}")).ok(),
        None,
        None,
        UnixNanos::default(),
        UnixNanos::default(),
    );
    Ok(InstrumentAny::CryptoPerpetual(inst))
}

// ─── Stats ───────────────────────────────────────────────────────────────────

struct BacktestStats {
    // Engine-level counts / timing.
    trader_id: String,
    backtest_start_ns: u64,
    backtest_end_ns: u64,
    elapsed_secs: f64,
    iterations: u64,
    total_events: u64,
    total_orders: u64,
    total_positions: u64,

    // Pass-through from Nautilus auto-registered analyzer. BTreeMap gives
    // stable key ordering for CSV / Redis emission.
    stats_pnls_btc: BTreeMap<String, f64>,
    stats_returns: BTreeMap<String, f64>,
    stats_general: BTreeMap<String, f64>,

    // USD aggregates — inverse perp close-price conversion (no xrate feed needed).
    pnl_total_usd: f64,
    avg_winner_usd: f64,
    avg_loser_usd: f64,
    max_winner_usd: f64,
    max_loser_usd: f64,
    expectancy_usd: f64,
    n_round_trips: u64,

    // Derived portfolio metrics (computed from equity curve, not auto-registered).
    max_drawdown_usd: f64,
    max_drawdown_pct: f64,
    cagr: f64,
    calmar: f64,

    // Slippage / latency model applied.
    slippage_model_used:     String,
    latency_model_used:      String,
    avg_slippage_ticks:      f64,
    cumulative_slippage_btc: f64,

    // Funding cost (positive = paid by strategy, negative = received).
    // Zero when model_funding = false.
    cumulative_funding_btc: f64,
    cumulative_funding_usd: f64,

    // Zero when open_interest = false or the catalog has none for the period.
    open_interest_readings: u64,

    // Mark price diagnostics — exits where mark price (not last price) crossed SL.
    mark_triggered_exits: u64,

    // Liquidations — positions force-closed by LiquidationGuardActor when
    // equity dropped below maintenance_margin_pct * notional.
    liquidations: u64,

    // Equity curve: (ts_closed_ms, cum_pnl_usd, cum_pnl_btc) per closed position.
    equity_curve: Vec<(i64, f64, f64)>,

    // Per-trade position records for trade_entries/trade_exits CSV output.
    per_trade: Vec<PositionRecord>,
}

struct PositionRecord {
    ts_opened_ms: i64,
    ts_closed_ms: i64,
    avg_px_open:  f64,
    avg_px_close: f64,
    pnl_btc:      f64,
    pnl_usd:      f64,
    is_long:      bool,
    peak_qty:     f64,
}

/// Decoded chunk envelope sent loader → consumer through the bounded channel.
struct LoadedChunk {
    idx: usize,
    chunk_start: NaiveDate,
    /// End nanos passed as `end` to engine.run(). For full-day chunks this is
    /// midnight of (chunk_start + 1 day); for sub-day chunks it is the slice
    /// boundary. Storing it directly (rather than as a NaiveDate) lets a single
    /// day be split into several engine.run() windows.
    chunk_end_ns: UnixNanos,
    data: Vec<Data>,
    tick_count: usize,
    /// Start time passed to engine.run(). For chunk 0 this is epoch-0 so that
    /// historical NPOC/UO/invalidation events (ts_event < chunk_start) are
    /// dispatched to actors and the strategy starts with correct active-level state.
    run_start_ns: UnixNanos,
    /// Number of data items whose ts_event precedes chunk_start. Logged as
    /// "warmup_state_replay" to confirm historical events were replayed.
    warmup_count: usize,
    /// True on the last sub-chunk of the calendar day. The consumer only
    /// advances `Checkpoint::last_completed_day` when this is true so multiple
    /// sub-chunks for the same day don't rewrite the checkpoint repeatedly.
    is_last_subchunk_in_day: bool,
}

// ─── Aggregator auto-trigger ─────────────────────────────────────────────────

/// Locate the `historical_aggregator` binary.
/// 1. Same directory as the running backtest_runner binary (Docker: both under /usr/local/bin/).
/// 2. Each directory on $PATH.
fn find_aggregator_binary() -> anyhow::Result<std::path::PathBuf> {
    if let Ok(self_path) = std::env::current_exe() {
        if let Some(dir) = self_path.parent() {
            let candidate = dir.join("historical_aggregator");
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in path_var.split(':') {
            let candidate = std::path::Path::new(dir).join("historical_aggregator");
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    anyhow::bail!(
        "Cannot find historical_aggregator binary. \
         Ensure it is in the same directory as backtest_runner or on PATH."
    );
}

/// Ensure the aggregation catalog covers [required_start, required_end] with the current FSM hash.
/// Auto-triggers the aggregator as a subprocess when data is missing or stale, using per-month
/// checkpoints to extend coverage incrementally without re-processing old data.
///
/// `history_start` is the earliest date from which the catalog should be built on a full run
/// (typically the first day of available tick data). This ensures NPOC/UO levels formed long
/// before the backtest window are present in the catalog for warmup replay.
fn ensure_aggregated(
    catalog: &std::path::Path,
    instrument_id: &str,
    history_start: NaiveDate,
    required_start: NaiveDate,
    required_end: NaiveDate,
    agg_cfg: &config::AggregatorConfig,
) -> anyhow::Result<()> {
    use anyhow::Context as _;

    let existing = agg_manifest::read_manifest(catalog, instrument_id)?;

    let (run_start, initial_state_path): (NaiveDate, Option<std::path::PathBuf>) = match &existing {
        None => {
            info!(%history_start, "No aggregation manifest found; running full aggregation.");
            (history_start, None)
        }
        Some(meta) => {
            let covered_start = NaiveDate::parse_from_str(&meta.covered_start, "%Y-%m-%d")
                .with_context(|| format!("Invalid covered_start in manifest: {}", meta.covered_start))?;
            let covered_end = NaiveDate::parse_from_str(&meta.covered_end, "%Y-%m-%d")
                .with_context(|| format!("Invalid covered_end in manifest: {}", meta.covered_end))?;

            if meta.fsm_hash != env!("AGGREGATOR_FSM_HASH") {
                info!(
                    stored_hash = %meta.fsm_hash,
                    current_hash = env!("AGGREGATOR_FSM_HASH"),
                    %history_start,
                    "FSM hash changed; re-running full aggregation.",
                );
                (history_start, None)
            } else if history_start < covered_start {
                // history_start was extended further back — must rebuild from the new origin.
                info!(
                    %history_start, %covered_start,
                    "history_start precedes covered range; re-running full aggregation.",
                );
                (history_start, None)
            } else if required_end <= covered_end {
                // Already fully covered and hash matches.
                return Ok(());
            } else {
                // Partial coverage — extend from covered_end+1.
                // Scan for the latest checkpoint in the agg_meta directory; a prior run that
                // was killed mid-extension may have written checkpoints beyond covered_end.
                // Using the latest available checkpoint avoids re-processing those months.
                let safe_id = instrument_id.replace(['/', '.', ':'], "_");
                let ckpt_dir = catalog.join("agg_meta").join(&safe_id);
                let latest_ckpt: Option<(NaiveDate, std::path::PathBuf)> = {
                    let mut entries: Vec<(NaiveDate, std::path::PathBuf)> = Vec::new();
                    if let Ok(dir) = std::fs::read_dir(&ckpt_dir) {
                        for entry in dir.flatten() {
                            let name = entry.file_name();
                            let name_str = name.to_string_lossy();
                            if name_str.ends_with(".checkpoint.json") {
                                let month = name_str.trim_end_matches(".checkpoint.json");
                                if let Ok(d) = NaiveDate::parse_from_str(
                                    &format!("{month}-01"), "%Y-%m-%d",
                                ) {
                                    entries.push((d, entry.path()));
                                }
                            }
                        }
                    }
                    entries.sort_by_key(|(d, _)| *d);
                    entries.into_iter().last()
                };

                let (extension_start, state_path) = if let Some((ckpt_month_start, ckpt_path)) = latest_ckpt {
                    // The checkpoint covers through the last day of ckpt_month_start's month.
                    // The next unprocessed day is the first day of the following month.
                    let next_month = if ckpt_month_start.month() == 12 {
                        NaiveDate::from_ymd_opt(ckpt_month_start.year() + 1, 1, 1).unwrap()
                    } else {
                        NaiveDate::from_ymd_opt(ckpt_month_start.year(), ckpt_month_start.month() + 1, 1).unwrap()
                    };
                    let start = next_month.max(covered_end + chrono::Duration::days(1));
                    info!(checkpoint = %ckpt_path.display(), resume_from = %start,
                          "Resuming from latest checkpoint (may be ahead of manifest covered_end).");
                    (start, Some(ckpt_path))
                } else {
                    let start = covered_end + chrono::Duration::days(1);
                    info!("No checkpoint found; extending from {}.", start);
                    (start, None)
                };

                info!(%extension_start, %required_end, "Extending aggregation catalog.");
                (extension_start, state_path)
            }
        }
    };

    let aggregator = find_aggregator_binary()?;
    let mut cmd = std::process::Command::new(&aggregator);
    cmd.arg("--catalog").arg(catalog)
       .arg("--instrument-id").arg(instrument_id)
       .arg("--start").arg(run_start.format("%Y-%m-%d").to_string())
       .arg("--end").arg(required_end.format("%Y-%m-%d").to_string())
       .arg("--session-kinds").arg(&agg_cfg.session_kinds)
       .arg("--profile-interval-ms").arg(agg_cfg.profile_interval_ms.to_string())
       .arg("--price-tick").arg(agg_cfg.price_tick.to_string());
    if let Some(ref state_path) = initial_state_path {
        cmd.arg("--initial-state").arg(state_path);
    }
    // Inherit stdout/stderr so the user sees aggregator progress in the terminal.
    cmd.stdin(std::process::Stdio::null())
       .stdout(std::process::Stdio::inherit())
       .stderr(std::process::Stdio::inherit());

    info!(
        binary = %aggregator.display(),
        start = %run_start,
        end = %required_end,
        incremental = initial_state_path.is_some(),
        "Launching historical_aggregator subprocess...",
    );

    let status = cmd.status()
        .with_context(|| format!("Failed to launch {}", aggregator.display()))?;
    if !status.success() {
        anyhow::bail!(
            "historical_aggregator exited with status {}. Check the output above for errors.",
            status,
        );
    }

    // If this was an incremental extension, patch covered_start back to the original value —
    // the aggregator writes covered_start = its --start arg, which is the extension start.
    if let Some(ref meta) = existing {
        if run_start > required_start {
            let original_start = NaiveDate::parse_from_str(&meta.covered_start, "%Y-%m-%d")
                .with_context(|| format!("Invalid covered_start: {}", meta.covered_start))?;
            agg_manifest::patch_manifest_covered_start(catalog, instrument_id, original_start)?;
        }
    }

    // Final verification — ensures the manifest now satisfies the full required range.
    agg_manifest::check_manifest(catalog, instrument_id, required_start, required_end)?;

    info!("Aggregation complete and validated.");
    Ok(())
}

fn append_catalog_events(
    catalog: &mut ParquetDataCatalog,
    events: &mut Vec<Data>,
    event_type: &str,
    identifiers: Option<&[String]>,
    start: Option<UnixNanos>,
    last: UnixNanos,
) -> anyhow::Result<()> {
    // NautilusTrader 0.56 reuses one DataFusion table name for every file in a
    // dynamic custom data query. Query each file separately so all matching
    // files are read, including when warming up from multiple months.
    let files = catalog.list_parquet_files_with_criteria(
        &format!("custom/{event_type}"),
        identifiers,
        start,
        Some(last),
    )?;
    for file in files {
        events.extend(catalog.query_custom_data_dynamic(
            event_type,
            identifiers,
            start,
            Some(last),
            None,
            Some(vec![file]),
            false,
        )?);
    }
    Ok(())
}

/// Says which days of a run from `start` to before `end` have no open interest or funding
/// (`what`), if any. The run does without it on those days, and its trades don't show that.
/// `files` holds the first and last time of every stored file, sorted. All times in ns.
fn history_gap(what: &str, files: &[(u64, u64)], start: u64, end: u64) -> Option<String> {
    let (Some(first), Some(last)) = (files.first(), files.last()) else {
        return Some(format!("The catalog has no {what}, so this run does without it."));
    };
    let day = |ns: u64| UnixNanos::from(ns).to_datetime_utc().format("%Y-%m-%d").to_string();
    let (from, to) = (day(first.0), day(last.1));
    if from <= day(start) && day(end - 1) <= to {
        return None;
    }
    Some(format!("The catalog has {what} from {from} to {to}. Other days run without it."))
}

// ─── Main ────────────────────────────────────────────────────────────────────
//
// NOTE: We do NOT use #[tokio::main] here. BacktestEngine::run() and
// ParquetDataCatalog::trade_ticks() both call get_runtime().block_on(),
// which uses Nautilus's static global tokio runtime. That panics if any
// other runtime context is active on the calling thread.
//
// The pipelined backtest runs on two cooperating OS threads, neither with
// a tokio context of its own.
fn main() -> anyhow::Result<()> {
    use tracing_subscriber::layer::SubscriberExt;
    let _ = tracing::subscriber::set_global_default(
        tracing_subscriber::registry()
            .with(tracing_subscriber::fmt::layer())
            .with(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
            ),
    );

    let cli = Cli::parse();
    let toml_str = std::fs::read_to_string(&cli.config)
        .with_context(|| format!("Cannot read config: {}", cli.config))?;
    let mut cfg: BacktestConfig = toml::from_str(&toml_str)?;
    cfg.output.csv_path = resolve_path(&cfg.output.csv_path);
    if let Some(census) = cfg.bar_strategy.as_mut().and_then(|b| b.census_path.as_mut()) {
        if !census.is_empty() {
            *census = resolve_path(census);
        }
    }
    let cfg = cfg;

    let run = RunInfo::new(&cfg, cli.run_id.clone())?;
    println!("Run id:        {}", run.run_id);
    println!("Strategy:      {} (label {}, bars {})", run.strategy, run.label, run.bars);
    println!("Version:       {STRATEGY_VERSION} on nautilus {ENGINE_VERSION}");
    if STRATEGY_VERSION.ends_with("-dirty") || STRATEGY_VERSION == "unknown" {
        tracing::warn!(
            "this build contains code that is not committed, so nobody can check out the \
             exact version behind these results"
        );
    }

    let start_date = NaiveDate::parse_from_str(&cfg.data.start_date, "%Y-%m-%d")
        .with_context(|| format!("Invalid start_date: {}", cfg.data.start_date))?;
    let end_date = NaiveDate::parse_from_str(&cfg.data.end_date, "%Y-%m-%d")
        .with_context(|| format!("Invalid end_date: {}", cfg.data.end_date))?;
    // catalog_start_date: when set, the aggregator builds pivot history from this date so
    // NPOC/UO levels formed before the backtest window are present for warmup replay.
    // Falls back to start_date if omitted (backward-compatible, no pre-backtest history).
    let history_start = match &cfg.data.catalog_start_date {
        Some(s) => NaiveDate::parse_from_str(s, "%Y-%m-%d")
            .with_context(|| format!("Invalid catalog_start_date: {s}"))?,
        None => start_date,
    };

    // ── Checkpoint setup (must happen before any heavy work so signal handlers fire early) ──
    let label_str = cfg
        .strategy
        .label
        .clone()
        .unwrap_or_else(|| cfg.strategy.strategy_id.clone());
    let run_id = compute_run_id(
        &cfg.strategy.strategy_id,
        &label_str,
        &cfg.instrument.instrument_id,
        start_date,
        end_date,
    );
    let config_fingerprint = compute_config_fingerprint(&[
        ("instrument_id", cfg.instrument.instrument_id.as_str()),
        ("product_type", cfg.instrument.product_type.as_str()),
        ("strategy_id", cfg.strategy.strategy_id.as_str()),
        ("label", label_str.as_str()),
        ("tick_trend", &format!("{}", cfg.strategy.tick_trend)),
        ("tick_reversal", &format!("{}", cfg.strategy.tick_reversal)),
        ("trade_size", cfg.strategy.trade_size.as_str()),
        ("risk_pct", &format!("{}", cfg.strategy.risk_pct)),
        ("params", &cfg.strategy.params.to_string()),
        ("model_funding", &format!("{}", cfg.data.model_funding)),
        ("open_interest", &format!("{}", cfg.data.open_interest)),
        ("oms_type", cfg.backtest.oms_type.as_str()),
        ("mark_price_source", cfg.backtest.mark_price_source.as_str()),
        ("mark_basis", &format!("{}", cfg.backtest.mark_basis)),
        ("size_slippage", &format!("{}", cfg.backtest.size_slippage_factor_per_100k)),
        ("maintenance_margin_pct", &format!("{}", cfg.backtest.maintenance_margin_pct)),
        ("liq_buffer_ticks", &format!("{}", cfg.backtest.liq_buffer_ticks)),
        ("slippage_model", cfg.slippage.model.as_str()),
        ("slippage_fixed_ticks", &format!("{}", cfg.slippage.fixed_ticks)),
        ("slippage_prob_no_slip", &format!("{}", cfg.slippage.prob_no_slip)),
        ("slippage_prob_1_tick", &format!("{}", cfg.slippage.prob_1_tick)),
        ("latency_model", cfg.latency.model.as_str()),
        ("latency_submit_to_ack_ms", &format!("{}", cfg.latency.submit_to_ack_ms)),
        ("latency_ack_to_fill_ms", &format!("{}", cfg.latency.ack_to_fill_ms)),
        ("latency_jitter_mu", &format!("{}", cfg.latency.jitter_mu)),
        ("latency_jitter_sigma", &format!("{}", cfg.latency.jitter_sigma)),
        ("latency_jitter_seed", &format!("{:?}", cfg.latency.jitter_seed)),
    ]);
    let checkpoint_dir = cli
        .checkpoint_dir
        .clone()
        .unwrap_or_else(|| cfg.output.csv_path.clone());
    let checkpoint_path: PathBuf = default_checkpoint_path(&checkpoint_dir, &run_id);

    if cli.no_resume {
        if checkpoint_path.exists() {
            info!(path = %checkpoint_path.display(), "--no-resume: deleting existing checkpoint");
            Checkpoint::delete(&checkpoint_path)?;
        }
    }

    let load = Checkpoint::try_load(&checkpoint_path, &run_id, &config_fingerprint);
    let (resume_from_day_excl, replay_until_ts_ms, mut checkpoint, prior_chunks, prior_ticks) =
        match load {
            LoadResult::Fresh => (
                None,
                None,
                Checkpoint::new(run_id.clone(), config_fingerprint.clone(), start_date, end_date),
                0u64,
                0u64,
            ),
            LoadResult::Resume {
                last_completed_day,
                chunks_processed,
                total_ticks,
            } => {
                // The strategy stores ts_ms (UTC ms). Convert: end of last_completed_day = midnight
                // UTC of (last_completed_day + 1 day) - 1 ms. Anything ≤ that is "already published".
                let next_day = last_completed_day + chrono::Duration::days(1);
                let until_ts_ms = next_day
                    .and_hms_opt(0, 0, 0)
                    .unwrap()
                    .and_utc()
                    .timestamp_millis()
                    - 1;
                tracing::warn!(
                    last_completed_day = %last_completed_day,
                    chunks_processed,
                    total_ticks,
                    "RESUMING from checkpoint — replay days {start_date}..={last_completed_day} silently, then continue from {next_day}",
                );
                tracing::warn!(
                    "NOTE: resume requires replaying days 1..N to rebuild engine state. Replay is faster than the original run (no Redis publishes), but parquet I/O time is unavoidable."
                );
                let mut cp = Checkpoint::new(
                    run_id.clone(),
                    config_fingerprint.clone(),
                    start_date,
                    end_date,
                );
                cp.last_completed_day = Some(last_completed_day);
                cp.chunks_processed = chunks_processed;
                cp.total_ticks = total_ticks;
                (
                    Some(last_completed_day),
                    Some(until_ts_ms),
                    cp,
                    chunks_processed,
                    total_ticks,
                )
            }
            LoadResult::Complete => {
                info!(
                    "Run is already complete according to checkpoint at {}. \
                     Re-run with --no-resume to start over.",
                    checkpoint_path.display()
                );
                return Ok(());
            }
            LoadResult::ConfigMismatch { existing_fingerprint } => {
                tracing::warn!(
                    path = %checkpoint_path.display(),
                    existing = %existing_fingerprint,
                    expected = %config_fingerprint,
                    "stale checkpoint with different config_fingerprint — ignoring (treating as fresh run)",
                );
                (
                    None,
                    None,
                    Checkpoint::new(
                        run_id.clone(),
                        config_fingerprint.clone(),
                        start_date,
                        end_date,
                    ),
                    0u64,
                    0u64,
                )
            }
        };
    let _ = (prior_chunks, prior_ticks); // already captured into `checkpoint`
    let resuming = resume_from_day_excl.is_some();

    // Panic hook: surface the last checkpoint summary so the operator can see where
    // the run was interrupted before stack-unwinding noise scrolls it off-screen.
    {
        let cp_path_for_panic = checkpoint_path.clone();
        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            eprintln!("PANIC during backtest: {info}");
            match std::fs::read_to_string(&cp_path_for_panic) {
                Ok(s) => eprintln!("Last checkpoint ({}):\n{}", cp_path_for_panic.display(), s),
                Err(e) => eprintln!("Could not read checkpoint at {}: {}", cp_path_for_panic.display(), e),
            }
            prev_hook(info);
        }));
    }

    // Graceful interrupt: ctrl-C / SIGTERM set the stop flag; the loader thread and
    // consumer loop check it at chunk boundaries and exit cleanly. The current chunk
    // finishes processing and writes its checkpoint before the process exits.
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop_for_handler = stop.clone();
        if let Err(e) = ctrlc::set_handler(move || {
            if stop_for_handler.swap(true, AtomicOrdering::Release) {
                eprintln!("Second interrupt received — aborting immediately.");
                std::process::abort();
            } else {
                eprintln!("Interrupt received — finishing current chunk then exiting cleanly. Press Ctrl-C again to abort.");
            }
        }) {
            tracing::warn!("Could not install Ctrl-C handler: {e}");
        }
    }

    ensure_aggregated(
        std::path::Path::new(&cfg.data.catalog_path),
        &cfg.instrument.instrument_id,
        history_start,
        start_date,
        end_date,
        &cfg.aggregator,
    )?;

    // Per-file streaming: chunks are individual parquet files, count not known upfront.

    if cfg.slippage.model == "none" && cfg.latency.model == "none" {
        tracing::warn!(
            "backtest using zero-friction model (slippage=none, latency=none). Results will be optimistic."
        );
    }

    if !cfg.data.model_funding {
        tracing::warn!(
            "WARN: backtest does NOT model funding rate — \
             holding positions through 8h funding events (00:00/08:00/16:00 UTC) \
             will show optimistic PnL"
        );
    }

    info!(
        instrument = %cfg.instrument.instrument_id,
        start = %cfg.data.start_date,
        end = %cfg.data.end_date,
        slippage = %cfg.slippage.model,
        latency = %cfg.latency.model,
        oms = %cfg.backtest.oms_type,
        "backtest_runner starting (streaming mode, per-file chunks, pipelined loader)",
    );

    // ── Pre-flight: the catalog must cover each tick exactly once ────────
    // The loader below queries by TIME SLICE, not per file, so it cannot skip a
    // redundant file the way the aggregator can — overlapping day files silently
    // feed duplicate ticks into the engine. 2019-10-01 did exactly that for 14
    // months (a 50,000-row file contained in the same day's 93,598-row file:
    // volume 1.53x official, permanent +34,020,815 cum_delta offset). Filename-only
    // check: a readdir, no parquet I/O.
    catalog_integrity::preflight_no_overlaps(
        Path::new(&cfg.data.catalog_path),
        &cfg.instrument.instrument_id,
    )?;
    for (wanted, what, event_type, fetcher) in [
        (cfg.data.open_interest, "open interest", "OpenInterestEvent", "open_interest_fetcher"),
        (cfg.data.model_funding, "funding", "FundingRateEvent", "funding_fetcher"),
    ] {
        if !wanted {
            continue;
        }
        let (catalog, instrument) = (&cfg.data.catalog_path, &cfg.instrument.instrument_id);
        let files = ParquetDataCatalog::new(Path::new(catalog), None, None, None, None)
            .get_intervals(&format!("custom/{event_type}"), Some(instrument))?;
        let (start, end) = (date_to_nanos(start_date), date_to_nanos(end_date));
        if let Some(gap) = history_gap(what, &files, start.as_u64(), end.as_u64()) {
            tracing::warn!(
                "{gap} To add what Bybit has: {fetcher} --instrument-id {instrument} \
                 --catalog {catalog}"
            );
        }
    }

    // ── Phase 1a: Prefetch in an isolated OS thread ──────────────────────
    // ParquetDataCatalog::trade_ticks() and BacktestEngine::run() both call
    // get_runtime().block_on(), which panics if ANY tokio runtime context is
    // active on the calling thread.  Running the prefetch on a dedicated thread
    // ensures the main thread never enters a tokio context, so Phase 3 is safe.
    {
        let catalog_path  = cfg.data.catalog_path.clone();
        let instrument_id = cfg.instrument.instrument_id.clone();
        info!("phase 1a: prefetch starting");
        std::thread::Builder::new()
            .name("prefetch".to_string())
            .spawn(move || -> anyhow::Result<()> {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()?;
                rt.block_on(prefetch::ensure_data(
                    &catalog_path,
                    &instrument_id,
                    start_date,
                    end_date,
                ))
            })?
            .join()
            .map_err(|_| anyhow::anyhow!("prefetch thread panicked"))??;
        info!("phase 1a: prefetch complete");
    }

    // ── Phase 2: Redis publisher on a background thread ──────────────────
    let (redis_tx, publisher_thread) = {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let url = cfg.output.redis_url.clone();
        let handle = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("publisher runtime")
                .block_on(run_publisher_loop(url, rx));
        });
        (tx, handle)
    };

    // ── Clear stale signal stream from previous runs ─────────────────────
    // XADD always appends; MAXLEN only trims oldest entries. Without clearing,
    // XRANGE returns signals from all prior runs interleaved with the current run —
    // direction-run dedup then collapses them incorrectly, leaving many positions unlabeled.
    //
    // SKIP on resume: the prior run's signals must be preserved so write_per_trade_csvs
    // can read the full ledger at end of run. The replay phase silences re-publishes via
    // CctrStrategy::set_replay_until_ts_ms, so no duplicates are appended.
    if !resuming {
        // Build the full set of streams this run publishes to, for whichever
        // strategy path is active. Clearing only the cctr signal+TR keys (the
        // old behaviour) left range_trading's signal/bar keys and ALL zone
        // streams stale, so finplot could mix a prior run's data with this one.
        let iid = &cfg.instrument.instrument_id;
        let (bars, label) = (&run.bars, &run.label);
        let bar_stream = if cfg.bar_strategy.is_some() { "bar" } else { "trendreversal" };
        let stale_keys = [
            format!("signal:{iid}:{bars}:{label}"),
            format!("{bar_stream}:{iid}:{bars}"),
            format!("zone:{iid}:{bars}:{label}"),
        ];
        match redis::Client::open(cfg.output.redis_url.as_str())
            .and_then(|c| c.get_connection())
        {
            Ok(mut con) => {
                for key in &stale_keys {
                    let _: redis::RedisResult<i64> = redis::cmd("DEL").arg(key).query(&mut con);
                    eprintln!("Cleared stream: {key}");
                }
            }
            Err(e) => tracing::warn!("Could not clear streams ({stale_keys:?}): {e}"),
        }
    } else {
        info!("Resume path: preserving prior signal, bar, and zone streams.");
    }

    // ── Phase 3: Pipelined streaming backtest ────────────────────────────
    info!("phase 3: starting pipelined streaming backtest (per-file chunks)");

    let stats: Option<BacktestStats> = {
        let instrument_id_str = cfg.instrument.instrument_id.clone();
        let catalog_path = cfg.data.catalog_path.clone();
        // Merge [backtest] mark_price_source and mark_basis into strategy params (strategy-level
        // override takes precedence if already present in [strategy.params]).
        let merged_params = {
            let mut p = cfg.strategy.params.clone();
            if let Some(obj) = p.as_object_mut() {
                if !obj.contains_key("mark_price_source") {
                    obj.insert("mark_price_source".into(), serde_json::json!(cfg.backtest.mark_price_source));
                }
                if !obj.contains_key("mark_basis") {
                    obj.insert("mark_basis".into(), serde_json::json!(cfg.backtest.mark_basis));
                }
            }
            p
        };
        let strategy_cfg = config::CctrStrategyConfig {
            instrument_id: cfg.instrument.instrument_id.clone(),
            strategy_id: cfg.strategy.strategy_id.clone(),
            tick_trend: cfg.strategy.tick_trend,
            tick_reversal: cfg.strategy.tick_reversal,
            label: cfg.strategy.label.clone(),
            trade_size: cfg.strategy.trade_size.clone(),
            params: merged_params,
            // KEPT FALSE: brackets in Rust nautilus-execution 0.56.0 are not
            // production-ready for backtest. Repeated smoke tests showed:
            //   1. RefCell double-borrow panic on first bracket fill (real
            //      Nautilus bug; vendor-patched in vendor/nautilus-execution-
            //      0.56.0). The fix unblocks the panic but exposes #2.
            //   2. `submit_order_list` adds all bracket children to the
            //      matching core, then on parent fill OrderManager attempts
            //      to RE-submit the children via `create_new_submit_order` →
            //      they get rejected as "Order already exists".
            //   3. Even after the cctr.rs strategy guard (no manual
            //      `close_all_positions` when brackets are on) and a 1-hour
            //      purge buffer, the matching core ends up with stale order
            //      refs that the cache no longer knows about → millions of
            //      "Order X not found in cache during iteration, skipping"
            //      warnings → 7GB+ log file → engine stalls.
            //
            // The Python Nautilus 1.226 is mature and brackets work cleanly,
            // but the Rust port 0.56.0 doesn't have a single bracket-vs-
            // matching-engine integration test (`tests/exec_engine.rs` only
            // tests denial paths). Wait for 0.57+ or migrate to Python.
            //
            // Better path forward today: tick-level SL monitoring inside the
            // strategy (subscribe to ticks already received for indicators;
            // on each tick compare price to open position's SL; emit exit
            // decision immediately). Same tick-granular outcome, no Nautilus
            // bracket plumbing involved.
            use_bracket_orders: Some(false),
            price_precision: {
                let tick = cfg.aggregator.price_tick;
                if tick >= 1.0 { 0u8 } else { (-tick.log10().floor()) as u8 }
            },
            size_precision: cfg.instrument.size_precision,
            state_check_interval_s: 60,
            submit_orders: true,
            enable_state_persistence: false,
            execution: cfg.strategy.execution.clone().unwrap_or_default(),
            risk_pct: cfg.strategy.risk_pct,
            product_type: cfg.instrument.product_type.clone(),
            circuit_breaker: cfg.strategy.circuit_breaker.clone(),
        };
        let tx = redis_tx.clone();
        let label = cfg
            .strategy
            .label
            .as_deref()
            .unwrap_or(&cfg.strategy.strategy_id)
            .to_string();
        let run_id = format!(
            "bt_{}_{}_{}", label, cfg.data.start_date, cfg.data.end_date
        );
        let slippage_cfg = cfg.slippage.clone();
        let latency_cfg  = cfg.latency.clone();
        let model_funding = cfg.data.model_funding;
        let load_open_interest = cfg.data.open_interest;
        let oms_type_str  = cfg.backtest.oms_type.clone();
        let _cfg_redis_url  = cfg.output.redis_url.clone();
        let trade_qty_f64: f64 = cfg.strategy.trade_size.parse().unwrap_or(100.0);
        let size_slippage_factor = cfg.backtest.size_slippage_factor_per_100k;
        let maintenance_margin_pct = cfg.backtest.maintenance_margin_pct;
        let liq_buffer_ticks       = cfg.backtest.liq_buffer_ticks;
        let mark_exit_counter      = Arc::new(AtomicU64::new(0));
        let mark_exit_counter_read = Arc::clone(&mark_exit_counter);
        let liq_counter            = Arc::new(AtomicU64::new(0));
        let stop_thread            = Arc::clone(&stop);
        let cp_path_thread         = checkpoint_path.clone();
        let mut checkpoint_thread  = checkpoint.clone();
        let replay_until_thread    = replay_until_ts_ms;
        let resume_from_day_thread = resume_from_day_excl;
        // L2 BookSnapshot replay — only active when --book-catalog is set.
        let book_catalog_thread    = cli.book_catalog.clone();
        let book_product_type      = cfg.instrument.product_type.clone();
        let book_end_date          = end_date;
        let instrument_product_type  = cfg.instrument.product_type.clone();
        let instrument_price_tick    = cfg.aggregator.price_tick;
        let instrument_size_prec     = cfg.instrument.size_precision;
        let instrument_taker_fee_pct = cfg.instrument.taker_fee_pct;
        let instrument_maker_fee_pct = cfg.instrument.maker_fee_pct;
        let bar_strategy_thread      = cfg.bar_strategy.clone();

        std::thread::Builder::new()
            .name("backtest".to_string())
            .spawn(move || -> anyhow::Result<Option<BacktestStats>> {
                // ── One-time engine setup ────────────────────────────────
                let instrument = build_instrument(
                    &instrument_id_str,
                    &instrument_product_type,
                    instrument_price_tick,
                    instrument_size_prec,
                    instrument_taker_fee_pct,
                    instrument_maker_fee_pct,
                )?;
                // Bypass the risk engine in backtest — no rate-limit overhead needed.
                // tick_capacity=1: caps the trade-tick VecDeque to 1 entry per instrument.
                // The strategy reads ticks via message-bus, never via cache.trades(), so
                // only the latest tick needs to be retained. Without this cap the cache
                // accumulates ALL ticks (~144 bytes each) and OOMs after ~9 months.
                let engine_cfg = BacktestEngineConfig {
                    risk_engine: Some(RiskEngineConfig { bypass: true, ..Default::default() }),
                    cache: Some(CacheConfig::builder().tick_capacity(1).bar_capacity(1).build()?),
                    ..Default::default()
                };
                let mut engine = BacktestEngine::new(engine_cfg)?;

                // OMS type: "hedging" (default) isolates every entry as its own Position
                // so positions_closed() gives clean per-round-trip P&L.
                // "netting" mirrors live Bybit behaviour; use for live-parity verification.
                let oms = match oms_type_str.as_str() {
                    "netting" => OmsType::Netting,
                    _ => OmsType::Hedging,
                };
                let fill_model    = build_fill_model(&slippage_cfg, trade_qty_f64, size_slippage_factor)?;
                let latency_opt   = build_latency_model(&latency_cfg);
                // bon's typestate builder prevents storing intermediate state across
                // conditional calls, so branch on latency presence up-front.
                let base = SimulatedVenueConfig::builder()
                    .venue(Venue::from(instrument.venue().as_str()))
                    .oms_type(oms)
                    .account_type(AccountType::Margin)
                    .book_type(BookType::L1_MBP)
                    .starting_balances(vec![
                        if instrument_product_type.eq_ignore_ascii_case("linear") {
                            Money::from("10000 USDT")
                        } else {
                            Money::from("1 BTC")
                        }
                    ])
                    .fill_model(fill_model);
                let venue_cfg = if let Some(lm) = latency_opt {
                    base.latency_model(lm).build()?
                } else {
                    base.build()?
                };
                engine.add_venue(venue_cfg)?;
                engine.add_instrument(&instrument)?;

                // TickFanoutActor must be registered before CctrStrategy so ParsedTick
                // events are published before the strategy's on_data handler fires.
                let fanout = TickFanoutActor::new(&config::TickFanoutActorConfig {
                    instrument_id: instrument_id_str.clone(),
                });
                engine.add_actor(fanout)?;

                // SessionTemplateActor must be registered after TickFanout (it subscribes
                // to ParsedTick) and before CctrStrategy (which subscribes to SessionSnapshot).
                let session_template = SessionTemplateActor::new(&config::SessionTemplateActorConfig {
                    instrument_id: instrument_id_str.clone(),
                    session_hours: 24,
                    acr_period: 14,
                });
                engine.add_actor(session_template)?;

                // L2 BookSnapshot replay wiring (Stage 3 — optional).
                // When `--book-catalog DIR` is provided, build a watch channel
                // and register `BookReplayActor` to stream pre-baked Parquet
                // snapshots into it. The strategy then sees an L2 timeline
                // identical to live mode; `check_*_absorption_book` becomes
                // active in backtest instead of falling back to candle delta.
                let book_rx: Option<crate::actors::order_book::BookSnapshotReceiver> = {
                    if let Some(book_root) = book_catalog_thread.as_ref() {
                        let symbol = instrument_id_str
                            .split('-').next().unwrap_or(&instrument_id_str).to_string();
                        let pair_dir = std::path::PathBuf::from(book_root)
                            .join("data").join("book")
                            .join(&book_product_type)
                            .join(&symbol);
                        if !pair_dir.is_dir() {
                            tracing::warn!(
                                pair_dir = %pair_dir.display(),
                                "--book-catalog set but pair directory does not exist; skipping L2 replay"
                            );
                            None
                        } else {
                            let (b_tx, b_rx) = tokio::sync::watch::channel(None);
                            let replay = crate::actors::book_replay::BookReplayActor::new(
                                &instrument_id_str,
                                pair_dir.clone(),
                                b_tx,
                                book_end_date,
                            );
                            engine.add_actor(replay)?;
                            tracing::info!(
                                pair_dir = %pair_dir.display(),
                                end_date = %book_end_date,
                                "BookReplayActor registered — L2 path active in backtest"
                            );
                            Some(b_rx)
                        }
                    } else {
                        None
                    }
                };

                let mut catalog_levels = false;
                if let Some(ref bar_cfg) = bar_strategy_thread {
                    // OHLCV bar strategy (e.g. range_trading): the engine aggregates
                    // bars internally from the trade-tick stream. The TR-bar
                    // CctrStrategy is skipped in this mode. ParsedTick enrichment is
                    // still served by the TickFanoutActor registered above.
                    let bar_strategy = BarOrderStrategy::new_backtest(bar_cfg, Some(tx.clone()))?;
                    engine.add_strategy(bar_strategy)?;
                    tracing::info!(
                        strategy_id = %bar_cfg.strategy_id,
                        bar = %format!("{}-{}", bar_cfg.bar_step, bar_cfg.bar_aggregation),
                        "backtest: running OHLCV BarOrderStrategy (CctrStrategy skipped)"
                    );
                } else {
                    let mut strategy = CctrStrategy::new_live(&strategy_cfg, tx.clone(), book_rx, None)?;
                    catalog_levels = strategy.needs_catalog_levels();
                    strategy.set_mark_exit_counter(Arc::clone(&mark_exit_counter));
                    if let Some(until) = replay_until_thread {
                        strategy.set_replay_until_ts_ms(until);
                    }
                    // Circuit-breaker thresholds (if configured via
                    // [strategy.circuit_breaker]) are read from
                    // `strategy_cfg.circuit_breaker` inside CctrStrategy::new() —
                    // no separate actor wiring needed. The strategy tracks
                    // consecutive losses + daily P&L in its own state and
                    // suppresses new entry signals once a threshold is breached;
                    // counters reset on UTC day rollover.
                    engine.add_strategy(strategy)?;
                }

                let funding: Arc<Mutex<Vec<FundingPayment>>> = Arc::default();
                if model_funding {
                    let actor = FundingRateActor::new(
                        vec![InstrumentId::from(instrument_id_str.as_str())],
                        Arc::clone(&funding),
                        None,
                    )?;
                    engine.add_strategy(actor)?;
                }

                {
                    let liq_actor = LiquidationGuardActor::new(
                        InstrumentId::from(instrument_id_str.as_str()),
                        maintenance_margin_pct,
                        liq_buffer_ticks,
                        Arc::clone(&liq_counter),
                    )?;
                    engine.add_strategy(liq_actor)?;
                }

                // ── Spawn loader thread ──────────────────────────────────
                let (data_tx, data_rx) = sync_channel::<LoadedChunk>(1);

                let loader_iid           = instrument_id_str.clone();
                let loader_path          = catalog_path.clone();
                let loader_model_funding = model_funding;
                let open_interest_readings = Arc::new(AtomicU64::new(0));
                let loader_oi_readings = Arc::clone(&open_interest_readings);
                let loader_stop          = Arc::clone(&stop_thread);
                let level_event_types: &[&str] = if catalog_levels {
                    &[
                        "NakedPocEvent",
                        "NakedPocInvalidatedEvent",
                        "UntouchedOpenEvent",
                        "UntouchedOpenInvalidatedEvent",
                        "SinglePrintEvent",
                        "SinglePrintInvalidatedEvent",
                    ]
                } else {
                    &[]
                };

                let loader = std::thread::Builder::new()
                    .name("backtest-loader".to_string())
                    .spawn(move || -> anyhow::Result<()> {
                        if loader_model_funding {
                            ensure_custom_data_registered::<FundingRateEvent>();
                        }
                        ensure_custom_data_registered::<OpenInterestEvent>();
                        ensure_custom_data_registered::<NakedPocEvent>();
                        ensure_custom_data_registered::<NakedPocInvalidatedEvent>();
                        ensure_custom_data_registered::<UntouchedOpenEvent>();
                        ensure_custom_data_registered::<UntouchedOpenInvalidatedEvent>();
                        ensure_custom_data_registered::<SinglePrintEvent>();
                        ensure_custom_data_registered::<SinglePrintInvalidatedEvent>();
                        ensure_custom_data_registered::<MarketProfileSnapshot>();

                        let mut catalog = ParquetDataCatalog::new(
                            Path::new(&loader_path),
                            None, None, None, None,
                        );

                        let mut global_file_idx: usize = 0;
                        let mut is_first_file_overall = true;

                        // Sub-day chunking: each calendar day's parquet data is split into
                        // K ≥ 1 time-bucketed slices so the loader never decodes more than
                        // ~MAX_SUBCHUNK_BYTES (compressed) of ticks into a single Vec<Data>.
                        // K is chosen from the day's total compressed-parquet size on disk,
                        // so normal days (~10 MB) use K=1 and extreme days (~750 MB) use
                        // K≈15. Tunable via MAX_SUBCHUNK_BYTES below.
                        const MAX_SUBCHUNK_BYTES: u64 = 128 * 1024 * 1024;

                        let mut day = start_date;
                        while day < end_date {
                            if loader_stop.load(AtomicOrdering::Acquire) {
                                tracing::info!("loader: stop flag set, exiting at day {day}");
                                return Ok(());
                            }
                            let next_day = day + chrono::Duration::days(1);
                            let day_start_ns = date_to_nanos(day);
                            let day_end_ns   = date_to_nanos(next_day);

                            let iid_str = loader_iid.to_string();

                            let day_files = catalog.query_files(
                                "trades",
                                Some(vec![iid_str.clone()]),
                                Some(day_start_ns),
                                Some(UnixNanos::from(day_end_ns.as_u64() - 1)),
                            ).unwrap_or_default();

                            if day_files.is_empty() {
                                day = next_day;
                                continue;
                            }

                            // Decide sub-chunk count from total compressed parquet bytes.
                            // query_files returns paths relative to the catalog root, so resolve
                            // them against loader_path before calling fs::metadata.
                            let catalog_root = Path::new(&loader_path);
                            let total_compressed_bytes: u64 = day_files
                                .iter()
                                .filter_map(|p| std::fs::metadata(catalog_root.join(p)).ok())
                                .map(|m| m.len())
                                .sum();
                            let n_subchunks: u64 = ((total_compressed_bytes + MAX_SUBCHUNK_BYTES - 1)
                                / MAX_SUBCHUNK_BYTES).max(1);
                            if n_subchunks > 1 {
                                tracing::info!(
                                    day = %day,
                                    total_mb = total_compressed_bytes / (1024 * 1024),
                                    n_subchunks,
                                    "splitting big day into sub-chunks",
                                );
                            }

                            let ids = Some(&[iid_str.clone()][..]);
                            let day_duration_ns: u64 = u64::from(day_end_ns) - u64::from(day_start_ns);

                            // Buffer one chunk so we can mark the last non-empty sub-chunk of
                            // the day with is_last_subchunk_in_day = true. Empty sub-chunks
                            // (rare, e.g. low-liquidity hours) are dropped entirely.
                            let mut pending: Option<LoadedChunk> = None;

                            for sub_i in 0..n_subchunks {
                                if loader_stop.load(AtomicOrdering::Acquire) {
                                    tracing::info!("loader: stop flag set, exiting at day {day} sub_i {sub_i}");
                                    return Ok(());
                                }

                                let slice_start_ns = UnixNanos::from(
                                    u64::from(day_start_ns) + sub_i * (day_duration_ns / n_subchunks)
                                );
                                let slice_end_ns = if sub_i == n_subchunks - 1 {
                                    day_end_ns
                                } else {
                                    UnixNanos::from(
                                        u64::from(day_start_ns) + (sub_i + 1) * (day_duration_ns / n_subchunks)
                                    )
                                };

                                // Catalog bounds are inclusive. Each slice owns
                                // [start, end) so a boundary tick or funding
                                // settlement is loaded once.
                                let slice_last_ns = UnixNanos::from(slice_end_ns.as_u64() - 1);

                                // Custom data is queried per-slice. engine.clear_data() after
                                // each engine.run() drops any data outside the current run
                                // window, so attaching all-day custom data to sub-chunk 0 would
                                // silently lose later events. First sub-chunk of the very first
                                // day overall: custom_start = None so historical NPOC/UO from
                                // 2019 are loaded for warmup.
                                let custom_start = if is_first_file_overall && sub_i == 0 {
                                    None
                                } else {
                                    Some(slice_start_ns)
                                };

                                // NOTE: pass `None` for identifiers on custom-event queries.
                                // The custom catalog layout is `custom/<EventType>/*.parquet`
                                // (not `custom/<EventType>/<iid>/*.parquet`), so the catalog's
                                // path-component id filter excludes EVERY file when given an iid.
                                // Result: active_npocs/uos/sps stayed empty across the entire
                                // run and SP/nPOC/UO confluence never matched anything. The
                                // catalog is single-instrument by construction so dropping the
                                // filter is correct.
                                let mut custom_data: Vec<Data> = Vec::new();
                                for &event_type in level_event_types {
                                    append_catalog_events(
                                        &mut catalog,
                                        &mut custom_data,
                                        event_type,
                                        None,
                                        custom_start,
                                        slice_last_ns,
                                    )?;
                                }
                                if loader_model_funding {
                                    append_catalog_events(
                                        &mut catalog,
                                        &mut custom_data,
                                        "FundingRateEvent",
                                        ids,
                                        Some(slice_start_ns),
                                        slice_last_ns,
                                    )?;
                                }
                                if load_open_interest {
                                    let others = custom_data.len();
                                    append_catalog_events(
                                        &mut catalog,
                                        &mut custom_data,
                                        "OpenInterestEvent",
                                        ids,
                                        Some(slice_start_ns),
                                        slice_last_ns,
                                    )?;
                                    loader_oi_readings.fetch_add(
                                        (custom_data.len() - others) as u64,
                                        AtomicOrdering::Relaxed,
                                    );
                                }

                                // Ticks for this slice — pass ALL day's parquet files; the
                                // catalog applies row-level time filtering via DataFusion.
                                let ticks = catalog.query_typed_data::<nautilus_model::data::TradeTick>(
                                    Some(vec![iid_str.clone()]),
                                    Some(slice_start_ns),
                                    Some(slice_last_ns),
                                    None,
                                    Some(day_files.clone()),
                                    false,
                                )?;

                                if ticks.is_empty() && custom_data.is_empty() {
                                    continue;
                                }

                                let tick_count = ticks.len();
                                let mut data: Vec<Data> = ticks.into_iter().map(Data::Trade).collect();
                                if !custom_data.is_empty() {
                                    data.append(&mut custom_data);
                                }

                                // Run the first chunk from the UTC day that owns
                                // the earliest warmup event. Starting at the Unix
                                // epoch would fire decades of empty timers first.
                                let mut run_start_ns = slice_start_ns;
                                let mut warmup_count = 0;
                                if is_first_file_overall {
                                    for event in &data {
                                        let timestamp = event.ts_init();
                                        run_start_ns = run_start_ns.min(timestamp);
                                        warmup_count += usize::from(timestamp < day_start_ns);
                                    }
                                    let first_ns = run_start_ns.as_u64();
                                    run_start_ns = UnixNanos::from(first_ns - first_ns % day_duration_ns);
                                }

                                let new_chunk = LoadedChunk {
                                    idx: global_file_idx,
                                    chunk_start: day,
                                    chunk_end_ns: slice_end_ns,
                                    data,
                                    tick_count,
                                    run_start_ns,
                                    warmup_count,
                                    is_last_subchunk_in_day: false,
                                };

                                // Flush the previous chunk (now known not to be the day's last).
                                if let Some(prev) = pending.take() {
                                    if data_tx.send(prev).is_err() {
                                        return Ok(());
                                    }
                                    is_first_file_overall = false;
                                    global_file_idx += 1;
                                }
                                pending = Some(new_chunk);
                            }

                            // Flush the buffered chunk as the day's last, if any.
                            if let Some(mut last) = pending.take() {
                                last.is_last_subchunk_in_day = true;
                                if data_tx.send(last).is_err() {
                                    return Ok(());
                                }
                                is_first_file_overall = false;
                                global_file_idx += 1;
                            }

                            day = next_day;
                        }
                        Ok(())
                    })?;

                // ── Consumer loop: drain channel, run engine ─────────────
                // Resume case: pre-seed counters from the prior run's checkpoint so the
                // post-run "Processed N trade ticks across M files" log reflects the
                // full logical run, not just the post-resume work.
                let mut total_ticks: u64 = checkpoint_thread.total_ticks;
                let mut chunks_processed: u64 = checkpoint_thread.chunks_processed;

                // Memory-bounding: record each closed position into a local Vec as it
                // appears, then purge it from the cache. Without this, `cache.orders`
                // and `cache.positions` grow without bound across a long run (each
                // Position carries a `Vec<OrderFilled>` of its fill events, and each
                // OrderAny carries its own event vec). On a 6-year BTC run with the
                // May–Aug 2025 cluster this reached ~1.4 GB RSS and triggered macOS
                // jetsam during the dense days. PositionRecord is ~80 bytes vs the
                // multi-kilobyte cached Position+Orders, so the local Vec is cheap.
                let mut per_trade_acc: Vec<PositionRecord> = Vec::new();
                let mut seen_position_ids: std::collections::HashSet<
                    nautilus_model::identifiers::PositionId,
                > = std::collections::HashSet::new();

                while let Ok(chunk) = data_rx.recv() {
                    if stop_thread.load(AtomicOrdering::Acquire) {
                        tracing::info!(
                            chunks_processed,
                            "consumer: stop flag set, exiting cleanly (will resume on next run)",
                        );
                        break;
                    }

                    let ce_ns = chunk.chunk_end_ns;

                    if chunk.warmup_count > 0 {
                        info!(
                            warmup_events = chunk.warmup_count,
                            chunk_start = %chunk.chunk_start,
                            "warmup_state_replay: historical events applied before first bar",
                        );
                    }

                    engine.add_data(chunk.data, None, false, true)?;
                    engine.run(
                        Some(chunk.run_start_ns),
                        Some(ce_ns),
                        Some(run_id.clone()),
                        true, // streaming = true → don't finalize
                    )?;
                    engine.clear_data();

                    // Record any newly-closed positions, then purge them from the
                    // cache. This keeps memory bounded across multi-year runs without
                    // requiring the Nautilus analyzer to retain every closed position
                    // — we compute equity curve, win/loss, drawdown, etc. ourselves
                    // from `per_trade_acc` in the end-of-run stats block.
                    {
                        let cache_rc = engine.kernel().cache();
                        let cache = cache_rc.borrow();
                        for pos in cache.positions_closed(None, None, None, None, None) {
                            if !seen_position_ids.insert(pos.id) {
                                continue;
                            }
                            let pnl_btc = match pos.realized_pnl {
                                Some(m) => m.as_f64(),
                                None => continue,
                            };
                            let close_px = match pos.avg_px_close {
                                Some(px) if px > 0.0 => px,
                                _ => continue,
                            };
                            let ts_closed_ns = match pos.ts_closed {
                                Some(ts) => ts.as_u64(),
                                None => continue,
                            };
                            // For inverse perps: settlement is BTC, pnl_usd = pnl_btc * close_px.
                            // For linear perps: settlement is USDT ≈ USD, pnl_usd = pnl_usdt directly.
                            let pnl_usd = if instrument_product_type.eq_ignore_ascii_case("linear") {
                                pnl_btc // field is actually pnl_usdt here
                            } else {
                                pnl_btc * close_px
                            };
                            per_trade_acc.push(PositionRecord {
                                ts_opened_ms: pos.ts_opened.as_u64() as i64 / 1_000_000,
                                ts_closed_ms: ts_closed_ns as i64 / 1_000_000,
                                avg_px_open: pos.avg_px_open,
                                avg_px_close: close_px,
                                pnl_btc,
                                pnl_usd,
                                is_long: pos.entry == nautilus_model::enums::OrderSide::Buy,
                                peak_qty: pos.peak_qty.as_f64(),
                            });
                        }
                    }
                    {
                        let cache_rc = engine.kernel().cache();
                        let mut cache = cache_rc.borrow_mut();
                        // Use a 1-hour buffer so the matching engine's matching-core
                        // `orders_bid/ask` references to recently-canceled bracket
                        // children (OCO siblings canceled when the SL/TP fires)
                        // can still be looked up in the cache during a few more
                        // `iterate()` passes before the core's own cleanup catches
                        // up. With `buffer_secs=0` the cache evicts the orders
                        // immediately and the matching engine logs millions of
                        // "Order X not found in cache during iteration, skipping"
                        // warnings — not a Nautilus bug, just our purge being too
                        // eager for the bracket-order path. 3600s is a generous
                        // margin: even on the densest cluster days the matching
                        // core clears its stale refs within seconds.
                        const PURGE_BUFFER_SECS: u64 = 3600;
                        cache.purge_closed_orders(ce_ns, PURGE_BUFFER_SECS);
                        cache.purge_closed_positions(ce_ns, PURGE_BUFFER_SECS);
                    }

                    total_ticks += chunk.tick_count as u64;
                    chunks_processed += 1;

                    // Only advance the checkpoint when we are past the replay phase.
                    // During replay (days <= resume_from_day_excl) the prior run's
                    // checkpoint already records the true progress; overwriting it with
                    // the current replay day would regress last_completed_day if we OOM
                    // mid-replay and would force a longer replay on the next restart.
                    let is_new_ground = resume_from_day_thread
                        .map(|d| chunk.chunk_start > d)
                        .unwrap_or(true);
                    if is_new_ground && chunk.is_last_subchunk_in_day {
                        checkpoint_thread.last_completed_day = Some(chunk.chunk_start);
                        checkpoint_thread.chunks_processed   = chunks_processed;
                        checkpoint_thread.total_ticks        = total_ticks;
                        checkpoint_thread.completed_at_utc   = chrono::Utc::now();
                        if let Err(e) = checkpoint_thread.write_atomic(&cp_path_thread) {
                            tracing::warn!(error = %e, "checkpoint write failed (non-fatal); continuing");
                        }
                    }

                    info!(
                        file = chunk.idx + 1,
                        ticks = chunk.tick_count,
                        cumulative_ticks = total_ticks,
                        day = %chunk.chunk_start,
                        "file processed",
                    );
                }

                // If a stop was requested, signal the loader (already polling the same
                // flag) and drain remaining queued chunks without processing them, then
                // return early — engine.end() and the post-run report are skipped so
                // we don't write CSVs from a partial run.
                let stopped_early = stop_thread.load(AtomicOrdering::Acquire);
                if stopped_early {
                    while data_rx.recv().is_ok() {}
                    let _ = loader.join();
                    let day_str = checkpoint_thread
                        .last_completed_day
                        .map(|d| d.to_string())
                        .unwrap_or_else(|| "<none>".to_string());
                    info!(
                        "Backtest paused at day {day_str}; checkpoint preserved at {}. \
                         Re-run the same command to resume.",
                        cp_path_thread.display(),
                    );
                    return Ok(None);
                }

                loader
                    .join()
                    .map_err(|_| anyhow::anyhow!("loader thread panicked"))??;

                if chunks_processed == 0 {
                    anyhow::bail!(
                        "No data found in catalog for {} ({} → {})",
                        instrument_id_str,
                        start_date,
                        end_date,
                    );
                }

                engine.end(); // finalize after last streaming chunk
                let r = engine.get_result();

                println!(
                    "Processed {} trade ticks across {} parquet files",
                    total_ticks, chunks_processed,
                );

                // ── Pass-through from the auto-registered analyzer ───────
                let pnl_currency_key = if instrument_product_type.eq_ignore_ascii_case("linear") {
                    "USDT"
                } else {
                    "BTC"
                };
                let stats_pnls_btc: BTreeMap<String, f64> = r
                    .stats_pnls
                    .get(pnl_currency_key)
                    .map(|m| m.iter().map(|(k, v)| (k.clone(), *v)).collect())
                    .unwrap_or_default();
                let stats_returns: BTreeMap<String, f64> =
                    r.stats_returns.iter().map(|(k, v)| (k.clone(), *v)).collect();
                let stats_general: BTreeMap<String, f64> =
                    r.stats_general.iter().map(|(k, v)| (k.clone(), *v)).collect();

                // ── USD aggregates + equity curve (inverse perp) ─────────
                //
                // realized_pnl is in BTC; USD PnL = pnl_btc * avg_px_close.
                // Each round-trip uses its own close price so multi-month
                // runs convert correctly.
                let mut wins_usd:   Vec<f64> = Vec::new();
                let mut losses_usd: Vec<f64> = Vec::new();
                let mut max_winner_usd: f64 = 0.0;
                let mut max_loser_usd:  f64 = 0.0;
                // (ts_closed_ns, pnl_btc, pnl_usd) for equity-curve metrics.
                let mut equity_points: Vec<(u64, f64, f64)> = Vec::new();
                // Use the accumulator built up across the run — the cache has been
                // purged of closed positions to keep memory bounded.
                let per_trade: Vec<PositionRecord> = per_trade_acc;

                for rec in &per_trade {
                    let ts_closed_ns = (rec.ts_closed_ms as u64).saturating_mul(1_000_000);
                    equity_points.push((ts_closed_ns, rec.pnl_btc, rec.pnl_usd));
                    if rec.pnl_usd > 0.0 {
                        wins_usd.push(rec.pnl_usd);
                        if rec.pnl_usd > max_winner_usd { max_winner_usd = rec.pnl_usd; }
                    } else if rec.pnl_usd < 0.0 {
                        losses_usd.push(rec.pnl_usd);
                        if rec.pnl_usd < max_loser_usd { max_loser_usd = rec.pnl_usd; }
                    }
                }

                let n_wins   = wins_usd.len() as f64;
                let n_losses = losses_usd.len() as f64;
                let n_total  = n_wins + n_losses;
                // Funding belongs to the account, not to single trades: it counts in the totals
                // and the equity curve, but not in the per-trade numbers.
                let funding = funding.lock().unwrap();
                equity_points.extend(funding.iter().map(|p| (p.ts_ns, -p.btc, -p.usd)));
                let cumulative_funding_btc: f64 = funding.iter().map(|p| p.btc).sum();
                let cumulative_funding_usd: f64 = funding.iter().map(|p| p.usd).sum();
                let pnl_total_usd = wins_usd.iter().sum::<f64>() + losses_usd.iter().sum::<f64>()
                    - cumulative_funding_usd;
                let avg_winner_usd = if n_wins   > 0.0 { wins_usd.iter().sum::<f64>()   / n_wins   } else { 0.0 };
                let avg_loser_usd  = if n_losses > 0.0 { losses_usd.iter().sum::<f64>() / n_losses } else { 0.0 };
                let win_rate       = if n_total  > 0.0 { n_wins / n_total } else { 0.0 };
                // avg_loser_usd is negative, so this is win*avg_win + (1-win)*avg_loss (signed).
                let expectancy_usd = avg_winner_usd * win_rate + avg_loser_usd * (1.0 - win_rate);

                // ── Equity-curve metrics (drawdown, CAGR, Calmar) ────────
                equity_points.sort_unstable_by_key(|&(ts, _, _)| ts);
                let pnl_total_btc: f64 = equity_points.iter().map(|&(_, b, _)| b).sum();

                // BTC equity starts at 1 BTC (starting_balances = ["1 BTC"]).
                let initial_btc = 1.0_f64;
                let mut equity_btc   = initial_btc;
                let mut peak_btc     = initial_btc;
                let mut cum_usd      = 0.0_f64;
                let mut peak_cum_usd = 0.0_f64;
                let mut max_drawdown_pct = 0.0_f64;
                let mut max_drawdown_usd = 0.0_f64;
                // (ts_closed_ms, cum_pnl_usd, cum_pnl_btc) — offset from initial_btc so curve starts at 0.
                let mut equity_curve: Vec<(i64, f64, f64)> = Vec::with_capacity(equity_points.len());

                for &(ts_ns, pnl_b, pnl_u) in &equity_points {
                    equity_btc   += pnl_b;
                    cum_usd      += pnl_u;
                    if equity_btc   > peak_btc     { peak_btc     = equity_btc; }
                    if cum_usd      > peak_cum_usd { peak_cum_usd = cum_usd; }
                    let dd_pct = if peak_btc > 0.0 { (peak_btc - equity_btc) / peak_btc } else { 0.0 };
                    let dd_usd = peak_cum_usd - cum_usd;
                    if dd_pct > max_drawdown_pct { max_drawdown_pct = dd_pct; }
                    if dd_usd > max_drawdown_usd { max_drawdown_usd = dd_usd; }
                    equity_curve.push((ts_ns as i64 / 1_000_000, cum_usd, equity_btc - initial_btc));
                }

                let years = (end_date - start_date).num_days() as f64 / 365.25;
                let total_return = pnl_total_btc / initial_btc;
                let cagr = if years > 0.0 && (1.0 + total_return) > 0.0 {
                    (1.0 + total_return).powf(1.0 / years) - 1.0
                } else {
                    f64::NAN
                };
                let calmar = if max_drawdown_pct > 0.0 { cagr / max_drawdown_pct } else { f64::NAN };

                // ── Slippage analytics ───────────────────────────────────
                let avg_slippage_ticks = match slippage_cfg.model.as_str() {
                    "none"          => 0.0,
                    "fixed_ticks"   => slippage_cfg.fixed_ticks as f64,
                    // ProbabilisticFillModel caps at 1 tick via is_slipped()->bool.
                    // prob_2_tick/prob_3_tick have been removed; avg = E[slippage] = 1*prob_1_tick.
                    "probabilistic" => slippage_cfg.prob_1_tick,
                    // ThreeTierFillModel: 50@best, 30@+1, 20@+2 per 100 contracts.
                    // Weighted average ticks = (0*50 + 1*30 + 2*20) / 100 = 0.70.
                    "three_tier"    => 0.70,
                    _ => 0.0,
                };
                // For BTCUSD inverse: 1 contract = 1 USD face.
                //   ΔpnL_btc ≈ qty_contracts * tick_size / price²  (first-order)
                let trade_qty: f64 = strategy_cfg.trade_size.parse().unwrap_or(100.0);
                let tick_size_usd  = 0.5_f64; // BTCUSD-INVERSE tick = $0.50
                let avg_close_px = {
                    let valid: Vec<f64> = per_trade.iter()
                        .filter(|rec| rec.pnl_btc.abs() > 1e-12)
                        .map(|rec| rec.pnl_usd / rec.pnl_btc)
                        .collect();
                    if valid.is_empty() { 1.0 } else { valid.iter().sum::<f64>() / valid.len() as f64 }
                };
                let n_fills = (n_total as f64) * 2.0; // entry + exit per round-trip
                let cumulative_slippage_btc =
                    n_fills * avg_slippage_ticks * tick_size_usd * trade_qty
                    / avg_close_px.powi(2);

                Ok(Some(BacktestStats {
                    trader_id:         r.trader_id.clone(),
                    backtest_start_ns: r.backtest_start.map(|n| n.as_u64()).unwrap_or(0),
                    backtest_end_ns:   r.backtest_end.map(|n| n.as_u64()).unwrap_or(0),
                    elapsed_secs:      r.elapsed_time_secs,
                    iterations:        r.iterations as u64,
                    total_events:      r.total_events as u64,
                    total_orders:      r.total_orders as u64,
                    total_positions:   r.total_positions as u64,
                    stats_pnls_btc, stats_returns, stats_general,
                    pnl_total_usd, avg_winner_usd, avg_loser_usd,
                    max_winner_usd, max_loser_usd, expectancy_usd,
                    n_round_trips: n_total as u64,
                    max_drawdown_usd, max_drawdown_pct, cagr, calmar,
                    slippage_model_used:     slippage_cfg.model.clone(),
                    latency_model_used:      latency_cfg.model.clone(),
                    avg_slippage_ticks,
                    cumulative_slippage_btc,
                    cumulative_funding_btc,
                    cumulative_funding_usd,
                    open_interest_readings: open_interest_readings.load(AtomicOrdering::Relaxed),
                    mark_triggered_exits: mark_exit_counter.load(AtomicOrdering::Relaxed),
                    liquidations:         liq_counter.load(AtomicOrdering::Relaxed),
                    equity_curve,
                    per_trade,
                }))
            })?
            .join()
            .map_err(|_| anyhow::anyhow!("backtest thread panicked"))??
    };

    // Stopped early via Ctrl-C: checkpoint preserved, no CSVs written. Drop the
    // publisher channel so the redis_publisher_loop exits, then return cleanly.
    let stats = match stats {
        Some(s) => s,
        None => {
            drop(redis_tx);
            publisher_thread.join().ok();
            return Ok(());
        }
    };

    // ── Phase 4: Publish & report ────────────────────────────────────────
    drop(redis_tx);
    publisher_thread.join().ok();

    // Nautilus already printed the BTC/returns/general banner. Print only USD.
    println!();
    println!("                            USD");
    println!("Total PnL:    {:>20.4}  (after funding)", stats.pnl_total_usd);
    println!("Avg Winner:   {:>20.4}", stats.avg_winner_usd);
    println!("Avg Loser:    {:>20.4}", stats.avg_loser_usd);
    println!("Max Winner:   {:>20.4}", stats.max_winner_usd);
    println!("Max Loser:    {:>20.4}", stats.max_loser_usd);
    println!("Expectancy:   {:>20.4}", stats.expectancy_usd);
    println!("Round-trips:  {:>20}",   stats.n_round_trips);
    println!();
    println!("Max Drawdown: {:>16.4} USD  ({:.2}%)", stats.max_drawdown_usd, stats.max_drawdown_pct * 100.0);
    println!("CAGR (BTC):   {:>20.4}", stats.cagr);
    println!("Calmar:       {:>20.4}", stats.calmar);
    println!("Cum.Funding:  {:>16.8} BTC  ({:.4} USD)", stats.cumulative_funding_btc, stats.cumulative_funding_usd);
    println!("OI readings:  {:>20}",   stats.open_interest_readings);
    println!("Mark SL exits:{:>20}",   stats.mark_triggered_exits);
    println!("Liquidations: {:>20}",   stats.liquidations);
    println!("Stats engine:  nautilus-analysis {ENGINE_VERSION}");

    // Sweep census (SFP program Phase 2). Zero unless a range_trading strategy
    // ran. `detect` is counted before any position/signal state exists; `emit`
    // is counted at the event sink. detect > emit means the event census is
    // still censored by the flat-gate — see experiments/design/sfp_research_plan.md.
    let census = strategy_core::strategies::range_trading::census_snapshot();
    if census.detect_bear + census.detect_bull > 0 {
        println!();
        println!("Sweeps detected bear: {:>13}", census.detect_bear);
        println!("Sweeps emitted  bear: {:>13}", census.emit_bear);
        println!("Sweeps detected bull: {:>13}", census.detect_bull);
        println!("Sweeps emitted  bull: {:>13}", census.emit_bull);
        println!("Census complete:      {:>13}", census.is_complete());
        println!("Arm reclaimed:        {:>13}", census.arm_reclaimed);
        println!("Arm limbo:            {:>13}", census.arm_limbo);
        println!("Arm broke:            {:>13}", census.arm_broke);
        println!("Arms partition:       {:>13}", census.arms_partition());
    }

    // Build a single ordered fields list shared by both Redis and CSV.
    let fields = build_fields(&cfg, &run, &stats);

    if let Err(e) = publish_to_redis(&cfg.output.redis_url, &run.label, &fields) {
        tracing::warn!("Redis publish failed (non-fatal): {e}");
    }

    // What this run wrote and what went wrong, for the manifest. Files of an earlier run
    // with the same label and dates can sit next to them.
    let mut files: Vec<PathBuf> = Vec::new();
    let mut problems: Vec<String> = Vec::new();

    files.push(write_to_csv(
        &cfg.output.csv_path,
        &run,
        &cfg.data.start_date,
        &cfg.data.end_date,
        &fields,
    )?);

    files.extend(write_equity_curve(
        &cfg.output.csv_path,
        &run,
        &cfg.data.start_date,
        &cfg.data.end_date,
        &stats.equity_curve,
    )?);

    if let Err(e) = write_per_trade_csvs(
        &cfg.output.redis_url,
        &cfg.output.csv_path,
        &run,
        &cfg.data.start_date,
        &cfg.data.end_date,
        &cfg.instrument.instrument_id,
        &stats.per_trade,
        &mut files,
    ) {
        tracing::warn!("per-trade CSV write failed (non-fatal): {e}");
        problems.push(format!("per-trade files incomplete: {e}"));
    }

    run.write_manifest(
        &cfg.output.csv_path, &cfg, &cli.config, &toml_str, &stats, &files, &problems,
    )?;

    // Clean run completion — drop the checkpoint so the next run with this config
    // starts fresh. If this fails, log but don't bail (the file is just stale state,
    // and `--no-resume` will handle it on the next run).
    if let Err(e) = Checkpoint::delete(&checkpoint_path) {
        tracing::warn!(path = %checkpoint_path.display(), error = %e, "could not delete checkpoint after clean completion");
    } else if checkpoint_path.exists() {
        tracing::warn!(path = %checkpoint_path.display(), "checkpoint still present after delete attempt");
    } else {
        info!("Run completed cleanly; checkpoint deleted.");
    }
    // Suppress unused-binding warnings for fields read only on resume paths.
    let _ = (resume_from_day_excl, replay_until_ts_ms, &checkpoint);

    Ok(())
}

// ─── Redis / CSV output ─────────────────────────────────────────────────────

fn safe_key(s: &str) -> String {
    s.to_ascii_lowercase()
        .replace('%', "_pct")
        .replace(['(', ')', '/'], "")
        .replace([' ', '-'], "_")
        .replace("__", "_")
        .trim_matches('_')
        .to_string()
}

/// One run as ordered (column, value) pairs: what ran, the statistics, then [`RunInfo::COLUMNS`].
fn build_fields(cfg: &BacktestConfig, run: &RunInfo, stats: &BacktestStats) -> Vec<(String, String)> {
    // A [bar_strategy] does not trade on trend-reversal bars, so it has no tick sizes.
    let tick_size = |v: f64| if cfg.bar_strategy.is_some() { String::new() } else { v.to_string() };
    let mut fields: Vec<(String, String)> = vec![
        ("ts_ms".into(),           chrono::Utc::now().timestamp_millis().to_string()),
        ("label".into(),           run.label.clone()),
        ("tick_trend".into(),      tick_size(cfg.strategy.tick_trend)),
        ("tick_reversal".into(),   tick_size(cfg.strategy.tick_reversal)),
        ("start_date".into(),      cfg.data.start_date.clone()),
        ("end_date".into(),        cfg.data.end_date.clone()),
        ("trader_id".into(),       stats.trader_id.clone()),
        ("elapsed_secs".into(),    format!("{:.6}", stats.elapsed_secs)),
        ("iterations".into(),      stats.iterations.to_string()),
        ("total_events".into(),    stats.total_events.to_string()),
        ("total_orders".into(),    stats.total_orders.to_string()),
        ("total_positions".into(), stats.total_positions.to_string()),
    ];
    for (k, v) in &stats.stats_pnls_btc {
        fields.push((format!("btc_{}", safe_key(k)), format!("{:.10}", v)));
    }
    for (k, v) in &stats.stats_returns {
        fields.push((format!("returns_{}", safe_key(k)), format!("{:.6}", v)));
    }
    for (k, v) in &stats.stats_general {
        fields.push((format!("general_{}", safe_key(k)), format!("{:.6}", v)));
    }
    fields.extend([
        ("usd_pnl_total".into(),      format!("{:.4}", stats.pnl_total_usd)),
        ("usd_avg_winner".into(),     format!("{:.4}", stats.avg_winner_usd)),
        ("usd_avg_loser".into(),      format!("{:.4}", stats.avg_loser_usd)),
        ("usd_max_winner".into(),     format!("{:.4}", stats.max_winner_usd)),
        ("usd_max_loser".into(),      format!("{:.4}", stats.max_loser_usd)),
        ("usd_expectancy".into(),     format!("{:.4}", stats.expectancy_usd)),
        ("usd_round_trips".into(),    stats.n_round_trips.to_string()),
        ("usd_max_drawdown".into(),   format!("{:.4}", stats.max_drawdown_usd)),
        ("max_drawdown_pct".into(),   format!("{:.6}", stats.max_drawdown_pct)),
        ("cagr".into(),               format!("{:.6}", stats.cagr)),
        ("calmar".into(),             format!("{:.6}", stats.calmar)),
        ("slippage_model_used".into(),         stats.slippage_model_used.clone()),
        ("latency_model_used".into(),          stats.latency_model_used.clone()),
        ("cumulative_slippage_btc".into(),     format!("{:.10}", stats.cumulative_slippage_btc)),
        ("avg_slippage_ticks_per_fill".into(), format!("{:.6}", stats.avg_slippage_ticks)),
        ("cumulative_funding_btc".into(),      format!("{:.10}", stats.cumulative_funding_btc)),
        ("cumulative_funding_usd".into(),      format!("{:.4}",  stats.cumulative_funding_usd)),
        ("mark_triggered_exits".into(),        stats.mark_triggered_exits.to_string()),
        ("liquidations".into(),                stats.liquidations.to_string()),
    ]);
    let values = run.values();
    fields.extend(RunInfo::COLUMNS.split(',').zip(values.split(',')).map(|(k, v)| (k.into(), v.into())));
    fields
}

fn publish_to_redis(
    redis_url: &str,
    label: &str,
    fields: &[(String, String)],
) -> anyhow::Result<()> {
    let client = redis::Client::open(redis_url)?;
    let mut con = client.get_connection()?;
    let stream_key = format!("backtest:results:cctr:{}", label);

    let mut cmd = redis::cmd("XADD");
    cmd.arg(&stream_key)
        .arg("MAXLEN").arg("~").arg(500u32)
        .arg("*");
    for (k, v) in fields {
        cmd.arg(k).arg(v);
    }
    cmd.query::<String>(&mut con)?;

    println!("Published results to Redis stream: {stream_key}");
    Ok(())
}

/// Appends this run as one row to `<label>_<start>_<end>.csv`.
///
/// Which statistics the engine reports differs between runs, so values go to the existing
/// columns by name. A file that lacks one of our columns (written by an older version) is
/// moved to `superseded/`: appending there would put values under the wrong headings.
fn write_to_csv(
    csv_dir: &str,
    run: &RunInfo,
    start: &str,
    end: &str,
    fields: &[(String, String)],
) -> anyhow::Result<PathBuf> {
    use std::io::Write as _;

    std::fs::create_dir_all(csv_dir)?;
    let name = format!("{}_{start}_{end}", run.label);
    let path = Path::new(csv_dir).join(format!("{name}.csv"));

    let existing = match std::fs::read_to_string(&path) {
        Ok(text) => text.lines().next().map(str::to_string),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let fits = |header: &str| fields.iter().all(|(k, _)| header.split(',').any(|col| col == k));

    let header = match existing {
        Some(header) if fits(&header) => header,
        other => {
            if other.is_some() {
                let dir = Path::new(csv_dir).join("superseded");
                std::fs::create_dir_all(&dir)?;
                let kept = dir.join(format!("{name}_before_{}.csv", run.run_id));
                std::fs::rename(&path, &kept)?;
                println!("Earlier rows with other columns kept in: {}", kept.display());
            }
            let header = fields.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(",");
            std::fs::write(&path, format!("{header}\n"))?;
            header
        }
    };

    let row: Vec<&str> = header
        .split(',')
        .map(|col| fields.iter().find(|(k, _)| k == col).map_or("", |(_, v)| v.as_str()))
        .collect();
    let mut file = std::fs::OpenOptions::new().append(true).open(&path)?;
    writeln!(file, "{}", row.join(","))?;

    println!("Results written to: {}", path.display());
    Ok(path)
}

fn write_equity_curve(
    csv_dir: &str,
    run: &RunInfo,
    start: &str,
    end: &str,
    curve: &[(i64, f64, f64)],
) -> anyhow::Result<Option<PathBuf>> {
    if curve.is_empty() {
        return Ok(None);
    }
    std::fs::create_dir_all(csv_dir)?;
    let path = format!("{}/equity_{}_{}_{}.csv", csv_dir, run.label, start, end);

    use std::io::Write as _;
    let run_values = run.values();
    let mut file = std::fs::File::create(&path)?;
    writeln!(file, "ts_ms,cum_pnl_usd,cum_pnl_btc,{}", RunInfo::COLUMNS)?;
    for &(ts_ms, cum_usd, cum_btc) in curve {
        writeln!(file, "{ts_ms},{cum_usd:.6},{cum_btc:.10},{run_values}")?;
    }

    println!("Equity curve written to: {path}");
    Ok(Some(path.into()))
}

/// Structured decomposition of a CCTR signal label string.
/// Labels look like: "Long: retest(1) + tier(Daily) + level(Fib(local)) +
/// level(SwH(d30)) + lvl_cnt(10) + div_CVD(fine) + absorption(mid)".
/// We parse them once so the trade-stats CSV can be grouped/filtered
/// by these fields directly instead of re-parsing the string downstream.
#[derive(Default)]
struct LabelFeatures {
    direction: String,
    tier: String,
    level_count: usize,
    level_types: String,
    has_swh: bool,
    has_swl: bool,
    has_fib: bool,
    has_vwap: bool,
    has_avwap: bool,
    has_retest: bool,
    has_sfp: bool,
    has_div_cvd: bool,
    has_div_obv: bool,
    has_div_oi: bool,
    has_div_stack: bool,
    has_tent_cvd: bool,
    has_tent_obv: bool,
    has_absorption: bool,
    has_wick: bool,
    has_vol_spike: bool,
    has_session: bool,
}

fn parse_label_features(label: &str) -> LabelFeatures {
    let mut f = LabelFeatures::default();
    if label.is_empty() || label == "(unlabeled)" {
        return f;
    }

    let body = if let Some(rest) = label.strip_prefix("Long:") {
        f.direction = "Long".into();
        rest.trim()
    } else if let Some(rest) = label.strip_prefix("Short:") {
        f.direction = "Short".into();
        rest.trim()
    } else {
        label
    };

    // Tokenize on " + " at paren-depth 0, since args like "level(Fib(local))"
    // are nested.
    let bytes = body.as_bytes();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut tokens: Vec<&str> = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
        } else if depth == 0
            && i + 3 <= bytes.len()
            && &bytes[i..i + 3] == b" + "
        {
            tokens.push(body[start..i].trim());
            start = i + 3;
            i += 3;
            continue;
        }
        i += 1;
    }
    tokens.push(body[start..].trim());

    let mut level_types: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for tok in &tokens {
        if tok.is_empty() {
            continue;
        }
        let (name, arg) = if let Some(idx) = tok.find('(') {
            let close = tok.rfind(')').unwrap_or(tok.len());
            (&tok[..idx], &tok[idx + 1..close])
        } else {
            (*tok, "")
        };
        match name {
            "tier" => f.tier = arg.to_string(),
            "level" => {
                f.level_count += 1;
                level_types.insert(arg.to_string());
                let lower = arg.to_lowercase();
                if lower.starts_with("swh") {
                    f.has_swh = true;
                }
                if lower.starts_with("swl") {
                    f.has_swl = true;
                }
                if lower.starts_with("fib") {
                    f.has_fib = true;
                }
                if lower.starts_with("avwap") {
                    f.has_avwap = true;
                } else if lower.starts_with("vwap") {
                    f.has_vwap = true;
                }
            }
            "retest" => f.has_retest = true,
            "SFP" => f.has_sfp = true,
            "div_CVD" => f.has_div_cvd = true,
            "div_OBV" => f.has_div_obv = true,
            "div_OI" => f.has_div_oi = true,
            "div_stack" => f.has_div_stack = true,
            "tent_CVD" => f.has_tent_cvd = true,
            "tent_OBV" => f.has_tent_obv = true,
            "absorption" => f.has_absorption = true,
            "wick" => f.has_wick = true,
            "vol_spike" => f.has_vol_spike = true,
            "session" => f.has_session = true,
            "lvl_cnt" => {} // numeric duplicate of level_count, skip
            _ => {}
        }
    }

    f.level_types = level_types.into_iter().collect::<Vec<_>>().join(";");
    f
}

/// What every entry signal knows about its trade, for strategies that attach no details of their own.
fn details_of_signal(is_long: bool, entry: f64, stop: f64, label: &str) -> String {
    let mut details = serde_json::json!({
        "direction": if is_long { "Long" } else { "Short" },
        "label": label,
    });
    if entry > 0.0 && stop > 0.0 {
        details["sl_dist_pct"] = ((entry - stop).abs() / entry).into();
    }
    details.to_string()
}

/// Adds each file to `files` once it is complete, so the list is right even if a later one fails.
#[allow(clippy::too_many_arguments)]
fn write_per_trade_csvs(
    redis_url: &str,
    csv_dir: &str,
    run: &RunInfo,
    start: &str,
    end: &str,
    instrument_id: &str,
    positions: &[PositionRecord],
    files: &mut Vec<PathBuf>,
) -> anyhow::Result<()> {
    use std::collections::HashMap;
    use std::io::Write as _;

    if positions.is_empty() {
        return Ok(());
    }
    let label = run.label.as_str();
    let run_columns = RunInfo::COLUMNS;
    let run_values = run.values();

    // ── Read signal stream from Redis ────────────────────────────────
    let client = redis::Client::open(redis_url)?;
    let mut con = client.get_connection()?;
    let stream_key = format!("signal:{}:{}:{}", instrument_id, run.bars, label);

    let results: Vec<redis::Value> = redis::cmd("XRANGE")
        .arg(&stream_key)
        .arg("-")
        .arg("+")
        .query(&mut con)?;

    // Parse all signals into typed entry/exit vecs.
    // entry: (ts_ms, price, extra_json, is_long)
    // exit:  (ts_ms, price, label, extra_json, exit_size_pct)
    let mut entry_signals: Vec<(i64, f64, String, bool)> = Vec::new();
    let mut exit_signals:  Vec<(i64, f64, String, String, f64)> = Vec::new();

    for entry in &results {
        if let redis::Value::Array(pair) = entry {
            if pair.len() < 2 { continue; }
            if let redis::Value::Array(fields) = &pair[1] {
                let mut map: HashMap<String, String> = HashMap::new();
                let mut i = 0;
                while i + 1 < fields.len() {
                    let k = if let redis::Value::BulkString(b) = &fields[i] {
                        String::from_utf8_lossy(b).to_string()
                    } else { i += 2; continue; };
                    let v = if let redis::Value::BulkString(b) = &fields[i+1] {
                        String::from_utf8_lossy(b).to_string()
                    } else { String::new() };
                    map.insert(k, v);
                    i += 2;
                }
                let ts_ms: i64 = map.get("ts_ms").and_then(|s| s.parse().ok()).unwrap_or(0);
                let price: f64 = map.get("entry").and_then(|s| s.parse().ok()).unwrap_or(0.0);
                let side = map.get("side").cloned().unwrap_or_default();
                let mut extra = map.get("extra").cloned().unwrap_or_default();
                let sig_label = map.get("label").cloned().unwrap_or_default();
                let exit_size_pct: f64 = map.get("exit_size_pct").and_then(|s| s.parse().ok()).unwrap_or(1.0);

                if side == "long_enter" || side == "short_enter" {
                    let is_long = side == "long_enter";
                    if extra.is_empty() {
                        let stop = map.get("stop_loss").and_then(|s| s.parse().ok()).unwrap_or(0.0);
                        extra = details_of_signal(is_long, price, stop, &sig_label);
                    }
                    entry_signals.push((ts_ms, price, extra, is_long));
                } else if side.contains("exit") {
                    exit_signals.push((ts_ms, price, sig_label, extra, exit_size_pct));
                }
            }
        }
    }

    // Sort by timestamp
    entry_signals.sort_unstable_by_key(|r| r.0);
    exit_signals.sort_unstable_by_key(|r| r.0);

    // Deduplicate entry signals: keep first occurrence of each (ts_ms, direction) pair.
    // Direction-run dedup was previously used here, but it incorrectly collapses legitimate
    // consecutive same-direction signals at different timestamps (e.g., when an order is
    // cancelled and re-entered in the same direction). Only true sub-millisecond duplicates
    // (same ts_ms + same direction) are removed.
    let entry_signals: Vec<_> = {
        let mut seen: std::collections::HashSet<(i64, bool)> = std::collections::HashSet::new();
        let mut out: Vec<(i64, f64, String, bool)> = Vec::new();
        for sig in entry_signals {
            if seen.insert((sig.0, sig.3)) {
                out.push(sig);
            }
        }
        out
    };

    // Deduplicate exit signals: same root cause — dispatch_decision() emits to Redis before
    // the fill confirms, so a second tick within the fill latency window emits an identical
    // signal. Drop consecutive signals with matching (ts_ms, label, price).
    let exit_signals: Vec<_> = {
        let mut out: Vec<(i64, f64, String, String, f64)> = Vec::new();
        for sig in exit_signals {
            let is_dup = out.last().map(|(t, p, l, _, _)| {
                *t == sig.0 && (*p - sig.1).abs() < 1e-6 && *l == sig.2
            }).unwrap_or(false);
            if !is_dup {
                out.push(sig);
            }
        }
        out
    };

    // Sort positions by ts_opened
    let mut sorted_pos: Vec<&PositionRecord> = positions.iter().collect();
    sorted_pos.sort_unstable_by_key(|p| p.ts_opened_ms);

    // Match each position to the nearest preceding entry signal with the same direction.
    // Sequential-index pairing fails when orphan signals (emitted but order never filled)
    // shift all subsequent indices. No time cap is applied — in the backtest the fill
    // executes at the next trade tick after the latency window, which can be several seconds
    // after the signal in low-liquidity moments. The `used` set prevents double-matching;
    // min_by_key always picks the closest signal so distant orphans are never preferred
    // over the correct near signal.
    let matched_entry: Vec<Option<usize>> = {
        let mut used: std::collections::HashSet<usize> = std::collections::HashSet::new();
        let mut out = Vec::with_capacity(sorted_pos.len());
        for pos in sorted_pos.iter() {
            let best = entry_signals.iter().enumerate()
                .filter(|(si, sig)| {
                    !used.contains(si)
                        && sig.3 == pos.is_long
                        && sig.0 <= pos.ts_opened_ms
                })
                .min_by_key(|(_, sig)| pos.ts_opened_ms - sig.0);
            if let Some((si, _)) = best {
                used.insert(si);
                out.push(Some(si));
            } else {
                out.push(None);
            }
        }
        out
    };

    std::fs::create_dir_all(csv_dir)?;

    // ── trade_entries CSV ────────────────────────────────────────────
    let entries_path = format!("{}/trade_entries_{}_{}_{}_{}.csv", csv_dir, label, instrument_id.replace(['.', ':'], "_"), start, end);
    let mut ef = std::fs::File::create(&entries_path)?;
    writeln!(ef, "trade_id,entry_ts_ms,direction,tier,label,level_count,top_level_name,has_sfp,sfp_depth,\
div_cvd_fine,div_obv_fine,div_oi_fine,div_cvd_med,div_obv_med,div_oi_med,\
tent_cvd_fine,tent_obv_fine,tent_oi_fine,div_confirmed_count,div_tentative_count,\
absorption_ratio,trap_oi_change_pct,vol_ratio,wick_ratio,body_pct,\
acr_5m,acr_10m,sl_distance_pct,sl_distance_acr,tp1_distance_acr,tp2_distance_acr,\
retest_count,near_prev_sl,session,hour_utc,raw_tp1_dist,eff_tp1_dist,fee_gate_passed,\
vwap_distance_pct,vwap_slope_5m,price_vs_vwap,vwap_distance_acr,bars_since_color_change,{run_columns}")?;

    for (i, pos) in sorted_pos.iter().enumerate() {
        let trade_id = i + 1;
        let extra_json = matched_entry[i].map(|si| entry_signals[si].2.as_str()).unwrap_or("");
        let v: serde_json::Value = serde_json::from_str(extra_json).unwrap_or_default();
        // A column stays empty when the strategy says nothing about it: 0 would look like a value.
        let g = |key: &str| v.get(key).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let gf = |key: &str| v.get(key).and_then(|x| x.as_f64()).map_or(String::new(), |x| format!("{x:.6}"));
        let gb = |key: &str| v.get(key).and_then(|x| x.as_bool()).map_or("", |x| if x { "1" } else { "0" });
        let gi = |key: &str| v.get(key).and_then(|x| x.as_i64()).map_or(String::new(), |x| x.to_string());
        writeln!(ef,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            trade_id, pos.ts_opened_ms,
            g("direction"), g("tier"), g("label"),
            gi("level_count"), g("top_level_name"),
            gb("has_sfp"), gi("sfp_depth"),
            gb("div_cvd_fine"), gb("div_obv_fine"), gb("div_oi_fine"),
            gb("div_cvd_med"),  gb("div_obv_med"),  gb("div_oi_med"),
            gb("tent_cvd_fine"), gb("tent_obv_fine"), gb("tent_oi_fine"),
            gi("div_confirmed_count"), gi("div_tentative_count"),
            gf("absorption_ratio"), gf("trap_oi_change_pct"),
            gf("vol_ratio"), gf("wick_ratio"), gf("body_pct"),
            gf("acr_5m"), gf("acr_10m"),
            gf("sl_dist_pct"), gf("sl_dist_acr"),
            gf("tp1_dist_acr"), gf("tp2_dist_acr"),
            gi("retest_count"), gb("near_prev_sl"),
            gb("session"), gi("hour_utc"),
            gf("raw_tp1_dist"), gf("eff_tp1_dist"), gb("fee_gate"),
            gf("vwap_dist_pct"), gf("vwap_slope_5m"), g("price_vs_vwap"),
            gf("vwap_distance_acr"), gi("bars_since_color_change"),
            run_values,
        )?;
    }
    println!("Trade entries written to: {entries_path}");
    files.push(entries_path.into());

    // ── trade_exits CSV ──────────────────────────────────────────────
    // Each full-close exit matches the last exit signal for that position.
    // CCTR emits TP1 (exit_size_pct=0.5) then TP2 (exit_size_pct=1.0), or SL.
    // We track partial closes: accumulate exit signals until cumulative size = 1.0.
    let exits_path = format!("{}/trade_exits_{}_{}_{}_{}.csv", csv_dir, label, instrument_id.replace(['.', ':'], "_"), start, end);
    let mut xf = std::fs::File::create(&exits_path)?;
    writeln!(xf, "trade_id,entry_ts_ms,exit_ts_ms,bars_in_trade,exit_type,tp1_hit,tp2_hit,\
mae_pct,mae_bars,mfe_pct,mfe_bars,pnl_pct,pnl_usd,{run_columns}")?;

    // Per-label stats accumulator: label -> Vec<(pnl_usd, mae_pct, mfe_pct, bars_in_trade)>
    let mut label_stats: std::collections::HashMap<String, Vec<(f64, f64, f64, i64)>> =
        std::collections::HashMap::new();

    let mut exit_idx = 0usize;
    for (i, pos) in sorted_pos.iter().enumerate() {
        let mut tp1_hit = false;
        let mut tp2_hit = false;
        let mut mae_price = 0.0_f64; // raw price-unit MAE from CctrExitFeatures
        let mut mae_bars = 0i64;
        let mut mfe_price = 0.0_f64; // raw price-unit MFE from CctrExitFeatures
        let mut mfe_bars = 0i64;
        let mut bars_in_trade = 0i64;
        let mut final_exit_ts = pos.ts_closed_ms;
        let mut exit_type = String::from("unknown");

        let mut cum_size = 0.0_f64;
        let entry_price = matched_entry[i].map(|si| entry_signals[si].1).filter(|&p| p > 0.0).unwrap_or(pos.avg_px_open);
        let is_long = pos.is_long;

        while exit_idx < exit_signals.len() && cum_size < 0.999 {
            let (ex_ts, _ex_price, ex_label, ex_extra, ex_size_pct) = &exit_signals[exit_idx];
            if *ex_ts < pos.ts_opened_ms {
                exit_idx += 1;
                continue;
            }
            if i + 1 < sorted_pos.len() && *ex_ts >= sorted_pos[i + 1].ts_opened_ms {
                break;
            }
            let ev: serde_json::Value = serde_json::from_str(ex_extra).unwrap_or_default();
            let this_mae = ev.get("mae").and_then(|x| x.as_f64()).unwrap_or(0.0);
            let this_mfe = ev.get("mfe").and_then(|x| x.as_f64()).unwrap_or(0.0);
            let this_mae_bars = ev.get("mae_bars").and_then(|x| x.as_i64()).unwrap_or(0);
            let this_mfe_bars = ev.get("mfe_bars").and_then(|x| x.as_i64()).unwrap_or(0);
            let this_bar_count = ev.get("bar_count").and_then(|x| x.as_i64()).unwrap_or(0);
            // Take worst MAE and best MFE; bar_count is cumulative so take the largest seen
            if this_mae > mae_price { mae_price = this_mae; mae_bars = this_mae_bars; }
            if this_mfe > mfe_price { mfe_price = this_mfe; mfe_bars = this_mfe_bars; }
            if this_bar_count > bars_in_trade { bars_in_trade = this_bar_count; }
            final_exit_ts = *ex_ts;

            let lower = ex_label.to_lowercase();
            if lower.contains("tp1") && !lower.contains("tp2") {
                tp1_hit = true;
            } else if lower.contains("tp2") || lower.contains("tp3") {
                tp2_hit = true;
            } else if lower.contains("stop") || lower.contains("sl") {
                exit_type = "SL".to_string();
            }

            // Use the actual exit_size_pct from the signal; fall back to 1.0 if missing/zero
            let size_consumed = if *ex_size_pct > 0.0 { *ex_size_pct } else { 1.0 };
            cum_size += size_consumed;
            if lower.contains("tp2") || lower.contains("tp3") { exit_type = "TP2".to_string(); }
            else if lower.contains("tp1") && cum_size >= 0.999 { exit_type = "TP1".to_string(); }
            exit_idx += 1;
        }

        if exit_type == "unknown" {
            exit_type = if tp2_hit { "TP2".to_string() }
                        else if tp1_hit { "TP1".to_string() }
                        else { "SL".to_string() };
        }

        // Convert raw price-unit MAE/MFE to percentage of entry price
        let mae_pct = if entry_price > 0.0 { mae_price / entry_price * 100.0 } else { 0.0 };
        let mfe_pct = if entry_price > 0.0 { mfe_price / entry_price * 100.0 } else { 0.0 };

        // return_pct: inverse perpetual formula, direction from entry signal
        let ret_pct = if pos.avg_px_open > 0.0 && pos.avg_px_close > 0.0 {
            if is_long {
                (1.0 - pos.avg_px_open / pos.avg_px_close) * 100.0
            } else {
                (pos.avg_px_open / pos.avg_px_close - 1.0) * 100.0
            }
        } else { 0.0 };

        let trade_id = i + 1;

        // Accumulate per-label stats using the entry signal's label field
        let entry_label = matched_entry[i].map(|si| {
            let extra = &entry_signals[si].2;
            serde_json::from_str::<serde_json::Value>(extra).ok()
                .and_then(|v| v.get("label").and_then(|x| x.as_str()).map(|s| s.to_string()))
                .unwrap_or_default()
        }).unwrap_or_default();
        let entry_label = if entry_label.is_empty() { "(unlabeled)".to_string() } else { entry_label };
        label_stats.entry(entry_label).or_default().push((pos.pnl_usd, mae_pct, mfe_pct, bars_in_trade));

        writeln!(xf,
            "{},{},{},{},{},{},{},{:.6},{},{:.6},{},{:.6},{:.4},{}",
            trade_id, pos.ts_opened_ms, final_exit_ts,
            bars_in_trade,
            exit_type,
            if tp1_hit { 1 } else { 0 }, if tp2_hit { 1 } else { 0 },
            mae_pct, mae_bars, mfe_pct, mfe_bars,
            ret_pct, pos.pnl_usd, run_values,
        )?;
    }
    println!("Trade exits written to: {exits_path}");
    files.push(exits_path.into());

    // ── trade_partial_exits CSV — one row per exit signal ────────────────
    // Each row is one partial exit (TP1, TP2, SL). Multiple rows share the
    // same entry_ts_ms; join with trade_entries on that column.
    let partial_exits_path = format!("{}/trade_partial_exits_{}_{}_{}_{}.csv",
        csv_dir, label, instrument_id.replace(['.', ':'], "_"), start, end);
    let mut pxf = std::fs::File::create(&partial_exits_path)?;
    writeln!(pxf, "trade_id,entry_ts_ms,exit_ts_ms,exit_type,exit_size_pct,exit_price,\
partial_pnl_usd,cumulative_pnl_usd,bars_in_trade,mae_pct,mfe_pct,{run_columns}")?;

    let mut partial_exit_idx = 0usize;
    for (i, pos) in sorted_pos.iter().enumerate() {
        let entry_px = pos.avg_px_open;
        let total_qty = pos.peak_qty;
        let is_long = pos.is_long;
        let mut cum_size = 0.0_f64;
        let mut cum_pnl_usd = 0.0_f64;
        let mut mae_price = 0.0_f64;
        let mut mae_bars = 0i64;
        let mut mfe_price = 0.0_f64;
        let mut bars_in_trade = 0i64;

        while partial_exit_idx < exit_signals.len() && cum_size < 0.999 {
            let (ex_ts, ex_price, ex_label, ex_extra, ex_size_pct) = &exit_signals[partial_exit_idx];
            if *ex_ts < pos.ts_opened_ms {
                partial_exit_idx += 1;
                continue;
            }
            if i + 1 < sorted_pos.len() && *ex_ts >= sorted_pos[i + 1].ts_opened_ms {
                break;
            }

            let lower = ex_label.to_lowercase();
            let exit_type = if lower.contains("tp2") || lower.contains("tp3") { "TP2" }
                else if lower.contains("tp1") { "TP1" }
                else if lower.contains("stop") || lower.contains("sl") { "SL" }
                else { "EXIT" };

            let size_consumed = if *ex_size_pct > 0.0 { *ex_size_pct } else { 1.0 };
            cum_size += size_consumed;

            // Partial PnL for BTCUSD-INVERSE: N × (1/entry − 1/exit) × exit for long
            let n_partial = total_qty * size_consumed;
            let exit_px = *ex_price;
            let partial_pnl_usd = if entry_px > 0.0 && exit_px > 0.0 {
                let pnl_btc = if is_long {
                    n_partial * (1.0 / entry_px - 1.0 / exit_px)
                } else {
                    n_partial * (1.0 / exit_px - 1.0 / entry_px)
                };
                pnl_btc * exit_px
            } else { 0.0 };
            cum_pnl_usd += partial_pnl_usd;

            let ev: serde_json::Value = serde_json::from_str(ex_extra).unwrap_or_default();
            let this_mae = ev.get("mae").and_then(|x| x.as_f64()).unwrap_or(0.0);
            let this_mfe = ev.get("mfe").and_then(|x| x.as_f64()).unwrap_or(0.0);
            let this_mae_bars = ev.get("mae_bars").and_then(|x| x.as_i64()).unwrap_or(0);
            let this_bar_count = ev.get("bar_count").and_then(|x| x.as_i64()).unwrap_or(0);
            if this_mae > mae_price { mae_price = this_mae; mae_bars = this_mae_bars; }
            if this_mfe > mfe_price { mfe_price = this_mfe; }
            if this_bar_count > bars_in_trade { bars_in_trade = this_bar_count; }

            let mae_pct = if entry_px > 0.0 { mae_price / entry_px * 100.0 } else { 0.0 };
            let mfe_pct = if entry_px > 0.0 { mfe_price / entry_px * 100.0 } else { 0.0 };

            writeln!(pxf,
                "{},{},{},{},{:.4},{:.1},{:.4},{:.4},{},{:.6},{:.6},{}",
                i + 1, pos.ts_opened_ms, ex_ts,
                exit_type, size_consumed, exit_px,
                partial_pnl_usd, cum_pnl_usd,
                bars_in_trade, mae_pct, mfe_pct, run_values,
            )?;

            partial_exit_idx += 1;
        }
    }
    println!("Trade partial exits written to: {partial_exits_path}");
    files.push(partial_exits_path.into());

    // ── trade_stats_by_label CSV — one row per distinct entry label ───────
    let stats_path = format!("{}/trade_stats_by_label_{}_{}_{}_{}.csv",
        csv_dir, label, instrument_id.replace(['.', ':'], "_"), start, end);
    let mut sf = std::fs::File::create(&stats_path)?;
    writeln!(sf, "label,trade_count,win_count,loss_count,win_rate,\
total_pnl_usd,avg_pnl_usd,avg_winner_usd,avg_loser_usd,\
max_winner_usd,max_loser_usd,expectancy_usd,\
avg_mae_pct,avg_mfe_pct,avg_bars_in_trade,\
direction,tier,level_count,level_types,\
has_swh,has_swl,has_fib,has_vwap,has_avwap,\
has_retest,has_sfp,has_div_cvd,has_div_obv,has_div_oi,has_div_stack,\
has_tent_cvd,has_tent_obv,has_absorption,has_wick,has_vol_spike,has_session,{run_columns}")?;

    let mut sorted_labels: Vec<String> = label_stats.keys().cloned().collect();
    sorted_labels.sort();

    for lbl in &sorted_labels {
        let rows = &label_stats[lbl];
        let n = rows.len() as f64;
        let wins: Vec<f64> = rows.iter().filter(|r| r.0 > 0.0).map(|r| r.0).collect();
        let losses: Vec<f64> = rows.iter().filter(|r| r.0 < 0.0).map(|r| r.0).collect();
        let win_count = wins.len();
        let loss_count = losses.len();
        let win_rate = win_count as f64 / n;
        let total_pnl: f64 = rows.iter().map(|r| r.0).sum();
        let avg_pnl = total_pnl / n;
        let avg_winner = if win_count > 0 { wins.iter().sum::<f64>() / win_count as f64 } else { 0.0 };
        let avg_loser  = if loss_count > 0 { losses.iter().sum::<f64>() / loss_count as f64 } else { 0.0 };
        let max_winner = wins.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        let max_loser  = losses.iter().cloned().fold(f64::INFINITY, f64::min);
        let expectancy = win_rate * avg_winner + (1.0 - win_rate) * avg_loser;
        let avg_mae = rows.iter().map(|r| r.1).sum::<f64>() / n;
        let avg_mfe = rows.iter().map(|r| r.2).sum::<f64>() / n;
        let avg_bars = rows.iter().map(|r| r.3).sum::<i64>() as f64 / n;
        let lf = parse_label_features(lbl);
        let b = |v: bool| if v { 1 } else { 0 };
        // level_types may contain commas (e.g. "Fib(local);SwH(d30)") so it's
        // safe as-is — semicolons are the internal separator. Other string
        // fields (direction, tier) are single tokens without commas.
        writeln!(sf,
            "{},{},{},{},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.4},{:.6},{:.6},{:.1},\
{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            lbl, rows.len(), win_count, loss_count, win_rate,
            total_pnl, avg_pnl, avg_winner, avg_loser,
            if win_count > 0 { max_winner } else { 0.0 },
            if loss_count > 0 { max_loser } else { 0.0 },
            expectancy, avg_mae, avg_mfe, avg_bars,
            lf.direction, lf.tier, lf.level_count, lf.level_types,
            b(lf.has_swh), b(lf.has_swl), b(lf.has_fib), b(lf.has_vwap), b(lf.has_avwap),
            b(lf.has_retest), b(lf.has_sfp), b(lf.has_div_cvd), b(lf.has_div_obv), b(lf.has_div_oi), b(lf.has_div_stack),
            b(lf.has_tent_cvd), b(lf.has_tent_obv), b(lf.has_absorption), b(lf.has_wick), b(lf.has_vol_spike), b(lf.has_session),
            run_values,
        )?;
    }
    println!("Trade stats by label written to: {stats_path}");
    files.push(stats_path.into());

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_which_days_have_no_data() {
        let at = |text: &str| {
            let time = chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap();
            time.and_utc().timestamp_nanos_opt().unwrap() as u64
        };
        let files = [
            (at("2020-08-03 07:10"), at("2020-08-31 23:55")),
            (at("2020-09-01 00:00"), at("2020-09-30 23:55")),
        ];
        let gap = |start, end| history_gap("open interest", &files, at(start), at(end));

        assert_eq!(gap("2020-08-03 00:00", "2020-10-01 00:00"), None);
        let partly = "The catalog has open interest from 2020-08-03 to 2020-09-30. Other days run without it.";
        assert_eq!(gap("2020-08-02 00:00", "2020-10-01 00:00").as_deref(), Some(partly));
        assert_eq!(gap("2020-08-03 00:00", "2020-10-02 00:00").as_deref(), Some(partly));
        assert!(history_gap("funding", &[], 0, 1).is_some());
    }

    #[test]
    fn trade_list_knows_direction_label_and_stop_of_every_strategy() {
        let details = |stop| -> serde_json::Value {
            serde_json::from_str(&details_of_signal(false, 64_000.0, stop, "Short: zfib(CC)")).unwrap()
        };
        let expected = serde_json::json!({"direction": "Short", "label": "Short: zfib(CC)", "sl_dist_pct": 0.005});
        assert_eq!(details(64_320.0), expected);
        assert!(details(0.0).get("sl_dist_pct").is_none());
    }
}
