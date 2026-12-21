#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

mod actors;
mod bootstrap;
mod cache_adapter;
mod config;
mod indicators;
mod metrics;
mod pipeline;
mod redis_publisher;
mod state_store;
mod strategies;

use std::collections::HashMap;
use std::env;
use std::sync::{Arc, Condvar, Mutex};

use nautilus_bybit::common::enums::{BybitEnvironment, BybitProductType};
use nautilus_bybit::config::{BybitDataClientConfig, BybitExecClientConfig};
use nautilus_bybit::factories::{BybitDataClientFactory, BybitExecutionClientFactory};
use nautilus_common::enums::Environment;
use nautilus_live::config::{LiveExecEngineConfig, LiveRiskEngineConfig};
use nautilus_live::node::LiveNode;
use nautilus_model::identifiers::{AccountId, TraderId};

use actors::bootstrap_gate::{BootstrapGateActor, BootstrapSignal};
use actors::bar_publisher::BarPublisherActor;
use actors::cvd_obv::CvdObvActor;
use actors::indicator::IndicatorActor;
use actors::market_profile::MarketProfileActor;
use actors::session_template::SessionTemplateActor;
use actors::order_book::{BookSnapshotReceiver, OrderBookSnapshotActor};
use actors::pivot_indicator::PivotActor;
use actors::portfolio_stats::PortfolioStatsActor;
use actors::bracket_watchdog::BracketWatchdogActor;
use actors::risk_guard::RiskGuardActor;
use actors::strategy_actor::StrategyActor;
use actors::tick_fanout::TickFanoutActor;
use actors::tr_strategy_actor::TrStrategyActor;
use actors::trend_reversal::TrendReversalActor;
use strategies::cctr::CctrStrategy;
use strategies::bar_strategy::BarOrderStrategy;
use state_store::RedisStateStore;
use strategy_core::state_store::StrategyStateStore;
use config::NodeConfig;
use redis_publisher::spawn_redis_publisher;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Call set_global_default directly — this sets the tracing dispatcher only.
    // try_init() / init() both call LogTracer::init() under the tracing-log feature,
    // which occupies the log crate's global logger slot. NautilusTrader then calls
    // log::set_logger() inside LiveNode::build()/run() and gets SetLoggerError,
    // returning immediately. That tears down the tokio runtime and cancels every
    // in-flight JoinSet task in the bootstrap orchestrator.
    use tracing_subscriber::layer::SubscriberExt;
    let subscriber = tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer())
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,nautilus_service=info")),
        );
    let _ = tracing::subscriber::set_global_default(subscriber);

    let config_path = env::var("NODE_CONFIG").unwrap_or_else(|_| "/app/config/node.toml".to_string());
    let toml_str = std::fs::read_to_string(&config_path)
        .unwrap_or_else(|e| panic!("Cannot read config at {config_path}: {e}"));
    let cfg: NodeConfig = toml::from_str(&toml_str)?;

    // ── Prometheus metrics exporter ───────────────────────────────────────────
    crate::metrics::init(cfg.metrics_port)?;

    // ── Catalog bootstrap ─────────────────────────────────────────────────────
    let catalog_path = std::path::PathBuf::from(
        std::env::var("CATALOG_PATH").unwrap_or_else(|_| cfg.catalog.path.clone())
    );
    let bootstrap_signal: BootstrapSignal = Arc::new((Mutex::new(false), Condvar::new()));

    if cfg.catalog.bootstrap {
        let path         = catalog_path.clone();
        let symbols      = cfg.bybit.symbols.clone();
        let product_type = cfg.bybit.product_type.clone();
        let price_prec   = cfg.catalog.price_prec;
        let size_prec    = cfg.catalog.size_prec;
        let signal       = bootstrap_signal.clone();
        tokio::spawn(async move {
            let result = bootstrap::ensure_catalog(
                &path, &symbols, &product_type, "BYBIT", price_prec, size_prec,
            ).await;
            let (lock, cvar) = &*signal;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
            match result {
                Ok(()) => tracing::info!("[bootstrap] completed"),
                Err(e) => tracing::error!("[bootstrap] failed: {e}"),
            }
        });
    } else {
        let (lock, cvar) = &*bootstrap_signal;
        *lock.lock().unwrap() = true;
        cvar.notify_all();
    }

    let redis_tx = spawn_redis_publisher(cfg.redis.url())?;

    let api_key    = env::var("BYBIT_API_KEY").ok().filter(|k| !k.is_empty());
    let api_secret = env::var("BYBIT_API_SECRET").ok().filter(|s| !s.is_empty());
    let has_keys   = api_key.is_some() && api_secret.is_some();
    let account_id_str = env::var("BYBIT_ACCOUNT_ID").unwrap_or_else(|_| "BYBIT-001".to_string());

    let bybit_env = if cfg.bybit.is_testnet {
        BybitEnvironment::Testnet
    } else {
        BybitEnvironment::Mainnet
    };

    let product_type = match cfg.bybit.product_type.to_lowercase().as_str() {
        "inverse" => BybitProductType::Inverse,
        "spot"    => BybitProductType::Spot,
        _         => BybitProductType::Linear,
    };

    let bybit_data_cfg = BybitDataClientConfig {
        api_key: api_key.clone(),
        api_secret: api_secret.clone(),
        environment: bybit_env,
        product_types: vec![product_type],
        ..Default::default()
    };

    let bybit_exec_cfg = BybitExecClientConfig {
        api_key,
        api_secret,
        environment: bybit_env,
        product_types: vec![product_type],
        ..Default::default()
    };

    let trader_id  = TraderId::from(cfg.node.trader_id.as_str());
    let account_id = AccountId::from(account_id_str.as_str());

    // ── Risk engine configuration ─────────────────────────────────────────────
    let max_notional: std::collections::HashMap<String, String> =
        if cfg.risk.max_notional_per_order_usd > 0.0 {
            let suffix = match cfg.bybit.product_type.to_lowercase().as_str() {
                "inverse" => "INVERSE",
                "linear"  => "LINEAR",
                _         => "SPOT",
            };
            cfg.bybit.symbols.iter()
                .map(|sym| {
                    let iid = format!("{}-{}.BYBIT", sym, suffix);
                    (iid, format!("{:.2}", cfg.risk.max_notional_per_order_usd))
                })
                .collect()
        } else {
            Default::default()
        };

    let risk_cfg = LiveRiskEngineConfig {
        max_order_submit_rate: format!("{}/00:00:01", cfg.risk.max_order_submit_rate),
        max_order_modify_rate: format!("{}/00:00:01", cfg.risk.max_order_modify_rate),
        max_notional_per_order: max_notional,
        ..Default::default()
    };

    tracing::info!(
        max_submit_rate  = cfg.risk.max_order_submit_rate,
        max_modify_rate  = cfg.risk.max_order_modify_rate,
        max_notional_usd = cfg.risk.max_notional_per_order_usd,
        bypass_in_backtest = cfg.risk.bypass_in_backtest,
        "risk_engine configured"
    );

    let exec_cfg = LiveExecEngineConfig {
        reconciliation:                    true,
        reconciliation_lookback_mins:      Some(1440),
        reconciliation_startup_delay_secs: 10.0,  // grace period for WS feeds to stabilise
        inflight_check_threshold_ms:       5_000, // flag orders without ack after 5 s
        open_check_interval_secs:          Some(30.0), // re-verify open orders every 30 s
        ..Default::default()
    };
    tracing::info!(
        reconciliation              = exec_cfg.reconciliation,
        lookback_mins               = ?exec_cfg.reconciliation_lookback_mins,
        startup_delay_secs          = exec_cfg.reconciliation_startup_delay_secs,
        inflight_check_threshold_ms = exec_cfg.inflight_check_threshold_ms,
        open_check_interval_secs    = ?exec_cfg.open_check_interval_secs,
        "exec_engine configured"
    );

    let mut builder = LiveNode::builder(trader_id, Environment::Live)?
        .with_risk_engine_config(risk_cfg)
        .with_exec_engine_config(exec_cfg)
        .add_data_client(
            None,
            Box::new(BybitDataClientFactory::new()),
            Box::new(bybit_data_cfg),
        )?;

    if has_keys {
        builder = builder.add_exec_client(
            None,
            Box::new(BybitExecutionClientFactory::new(trader_id, account_id)),
            Box::new(bybit_exec_cfg),
        )?;
    }

    let mut node = builder.build()?;

    // Wire NT cache persistence so recover_state_from_cache() finds live state on restart.
    let cache_db = cache_adapter::RedisCacheDatabase::new(&cfg.redis.url(), &cfg.node.trader_id).await?;
    node.set_cache_database(Box::new(cache_db))?;

    node.add_actor(BootstrapGateActor::new(bootstrap_signal))?;

    // TickFanoutActors must be registered before downstream ParsedTick subscribers
    // so MessageBus publish fires before their on_data callbacks for the same tick.
    for ac in &cfg.actors.tick_fanout {
        node.add_actor(TickFanoutActor::new(ac))?;
    }

    // Build per-instrument book snapshot channels.  OrderBookSnapshotActors must be registered
    // before CctrStrategy / BarOrderStrategy so the watch channel is populated by the time
    // strategies start processing ticks.
    let mut book_rxs: HashMap<String, BookSnapshotReceiver> = HashMap::new();
    for ac in &cfg.actors.order_book {
        let (book_tx, book_rx) = tokio::sync::watch::channel(None);
        node.add_actor(OrderBookSnapshotActor::new(ac, redis_tx.clone(), book_tx))?;
        book_rxs.insert(ac.instrument_id.clone(), book_rx);
    }
    let book_rx = |iid: &str| -> Option<BookSnapshotReceiver> {
        book_rxs.get(iid).cloned()
    };

    for ac in &cfg.actors.cvd_obv {
        node.add_actor(CvdObvActor::new(ac, redis_tx.clone(), Some(catalog_path.clone())))?;
    }
    for ac in &cfg.actors.market_profile {
        node.add_actor(MarketProfileActor::new(ac, redis_tx.clone()))?;
    }
    for ac in &cfg.actors.session_template {
        node.add_actor(SessionTemplateActor::new(ac))?;
    }
    for ac in &cfg.actors.trend_reversal {
        node.add_actor(TrendReversalActor::new(ac, redis_tx.clone()))?;
    }
    for ac in &cfg.actors.indicator {
        node.add_actor(IndicatorActor::new(ac, redis_tx.clone())?)?;
    }
    for ac in &cfg.actors.pivot_indicator {
        node.add_actor(PivotActor::new(ac, redis_tx.clone(), Some(catalog_path.clone()))?)?;
    }
    #[allow(deprecated)]
    for ac in &cfg.actors.strategy {
        node.add_actor(StrategyActor::new(ac, redis_tx.clone())?)?;
    }
    for ac in &cfg.actors.bar_publisher {
        node.add_actor(BarPublisherActor::new(ac, redis_tx.clone())?)?;
    }
    for ac in &cfg.actors.portfolio_stats {
        node.add_actor(PortfolioStatsActor::new(ac, redis_tx.clone())?)?;
    }
    #[allow(deprecated)]
    for ac in &cfg.actors.tr_strategy {
        node.add_actor(TrStrategyActor::new(ac, redis_tx.clone())?)?;
    }
    for ac in &cfg.actors.risk_guard {
        node.add_strategy(RiskGuardActor::new(ac, redis_tx.clone(), cfg.redis.url())?)?;
    }
    for ac in &cfg.actors.bracket_watchdog {
        node.add_strategy(BracketWatchdogActor::new(ac, redis_tx.clone())?)?;
    }
    for sc in &cfg.actors.cctr_tr {
        let store: Option<Arc<dyn StrategyStateStore>> = if sc.enable_state_persistence {
            Some(Arc::new(RedisStateStore::new(&cfg.redis.url())?))
        } else {
            None
        };
        node.add_strategy(CctrStrategy::new_live(sc, redis_tx.clone(), book_rx(&sc.instrument_id), store)?)?;
    }
    for sc in &cfg.actors.bar_strategy {
        let store: Option<Arc<dyn StrategyStateStore>> = if sc.enable_state_persistence {
            Some(Arc::new(RedisStateStore::new(&cfg.redis.url())?))
        } else {
            None
        };
        node.add_strategy(BarOrderStrategy::new_live(sc, redis_tx.clone(), book_rx(&sc.instrument_id), store)?)?;
    }

    node.run().await?;
    Ok(())
}
