use std::collections::HashMap;

use ahash::AHashMap;
use async_trait::async_trait;
use bytes::Bytes;
use nautilus_common::cache::database::{CacheDatabaseAdapter, CacheMap};
use nautilus_common::signal::Signal;
use nautilus_core::UnixNanos;
use nautilus_model::{
    accounts::AccountAny,
    data::{Bar, CustomData, DataType, FundingRateUpdate, QuoteTick, TradeTick,
           greeks::{GreeksData, YieldCurveData}},
    events::{OrderEventAny, OrderSnapshot, position::snapshot::PositionSnapshot},
    identifiers::{
        AccountId, ClientId, ClientOrderId, ComponentId, InstrumentId, PositionId, StrategyId,
        VenueOrderId,
    },
    instruments::{InstrumentAny, SyntheticInstrument},
    orderbook::OrderBook,
    orders::{Order, OrderAny},
    position::Position,
    types::{Currency, Money},
};
use redis::AsyncCommands;
use ustr::Ustr;

/// Redis-backed `CacheDatabaseAdapter`.
///
/// Persists orders, positions, and accounts so NT's `recover_state_from_cache()` finds live
/// state after a container restart without waiting for a reconciliation WS round-trip.
///
/// Key scheme (Redis HASH):
///   `{trader_id}:orders`             → field = client_order_id, value = JSON
///   `{trader_id}:positions`          → field = position_id,     value = JSON
///   `{trader_id}:accounts`           → field = account_id,      value = JSON
///   `{trader_id}:index:order_client` → field = client_order_id, value = client_id
///   `{trader_id}:index:order_venue`  → field = client_order_id, value = venue_order_id
///   `{trader_id}:index:order_pos`    → field = client_order_id, value = position_id
pub struct RedisCacheDatabase {
    trader_id: String,
    conn:      redis::aio::MultiplexedConnection,
    rt:        tokio::runtime::Handle,
}

impl RedisCacheDatabase {
    pub async fn new(url: &str, trader_id: &str) -> anyhow::Result<Self> {
        let client = redis::Client::open(url)?;
        let conn   = client.get_multiplexed_async_connection().await?;
        Ok(Self {
            trader_id: trader_id.to_string(),
            conn,
            rt: tokio::runtime::Handle::current(),
        })
    }

    fn key(&self, collection: &str) -> String {
        format!("{}:{}", self.trader_id, collection)
    }

    /// Run an async Redis operation from a synchronous trait method.
    fn block<F, T>(&self, f: F) -> anyhow::Result<T>
    where
        F: std::future::Future<Output = anyhow::Result<T>> + Send,
        T: Send,
    {
        tokio::task::block_in_place(|| self.rt.block_on(f))
    }
}

#[async_trait]
impl CacheDatabaseAdapter for RedisCacheDatabase {
    fn close(&mut self) -> anyhow::Result<()> { Ok(()) }
    fn flush(&mut self) -> anyhow::Result<()> { Ok(()) }

    fn load(&self) -> anyhow::Result<AHashMap<String, Bytes>> { Ok(Default::default()) }

    async fn load_all(&self) -> anyhow::Result<CacheMap> {
        Ok(CacheMap {
            accounts:  self.load_accounts().await?,
            orders:    self.load_orders().await?,
            positions: self.load_positions().await?,
            ..Default::default()
        })
    }

    async fn load_currencies(&self) -> anyhow::Result<AHashMap<Ustr, Currency>> { Ok(Default::default()) }
    async fn load_instruments(&self) -> anyhow::Result<AHashMap<InstrumentId, InstrumentAny>> { Ok(Default::default()) }
    async fn load_synthetics(&self) -> anyhow::Result<AHashMap<InstrumentId, SyntheticInstrument>> { Ok(Default::default()) }

    async fn load_accounts(&self) -> anyhow::Result<AHashMap<AccountId, AccountAny>> {
        let mut conn = self.conn.clone();
        let map: HashMap<String, String> = conn.hgetall(self.key("accounts")).await?;
        let mut out = AHashMap::new();
        for (k, v) in map {
            match serde_json::from_str::<AccountAny>(&v) {
                Ok(acc) => { out.insert(AccountId::from(k.as_str()), acc); }
                Err(e)  => tracing::warn!(key = k, error = %e, "RedisCacheDatabase: failed to deserialize account"),
            }
        }
        Ok(out)
    }

    async fn load_orders(&self) -> anyhow::Result<AHashMap<ClientOrderId, OrderAny>> {
        let mut conn = self.conn.clone();
        let map: HashMap<String, String> = conn.hgetall(self.key("orders")).await?;
        let mut out = AHashMap::new();
        for (k, v) in map {
            match serde_json::from_str::<OrderAny>(&v) {
                Ok(ord) => { out.insert(ClientOrderId::from(k.as_str()), ord); }
                Err(e)  => tracing::warn!(key = k, error = %e, "RedisCacheDatabase: failed to deserialize order"),
            }
        }
        Ok(out)
    }

    async fn load_positions(&self) -> anyhow::Result<AHashMap<PositionId, Position>> {
        let mut conn = self.conn.clone();
        let map: HashMap<String, String> = conn.hgetall(self.key("positions")).await?;
        let mut out = AHashMap::new();
        for (k, v) in map {
            match serde_json::from_str::<Position>(&v) {
                Ok(pos) => { out.insert(PositionId::from(k.as_str()), pos); }
                Err(e)  => tracing::warn!(key = k, error = %e, "RedisCacheDatabase: failed to deserialize position"),
            }
        }
        Ok(out)
    }

    fn load_index_order_position(&self) -> anyhow::Result<AHashMap<ClientOrderId, PositionId>> {
        Ok(Default::default())
    }

    fn load_index_order_client(&self) -> anyhow::Result<AHashMap<ClientOrderId, ClientId>> {
        self.block(async {
            let mut conn = self.conn.clone();
            let map: HashMap<String, String> = conn.hgetall(self.key("index:order_client")).await?;
            Ok(map.into_iter()
                .map(|(k, v)| (ClientOrderId::from(k.as_str()), ClientId::from(v.as_str())))
                .collect())
        })
    }

    async fn load_currency(&self, _code: &Ustr) -> anyhow::Result<Option<Currency>> { Ok(None) }
    async fn load_instrument(&self, _iid: &InstrumentId) -> anyhow::Result<Option<InstrumentAny>> { Ok(None) }
    async fn load_synthetic(&self, _iid: &InstrumentId) -> anyhow::Result<Option<SyntheticInstrument>> { Ok(None) }

    async fn load_account(&self, account_id: &AccountId) -> anyhow::Result<Option<AccountAny>> {
        let mut conn = self.conn.clone();
        let val: Option<String> = conn.hget(self.key("accounts"), account_id.to_string()).await?;
        val.map(|s| serde_json::from_str::<AccountAny>(&s).map_err(Into::into)).transpose()
    }

    async fn load_order(&self, client_order_id: &ClientOrderId) -> anyhow::Result<Option<OrderAny>> {
        let mut conn = self.conn.clone();
        let val: Option<String> = conn.hget(self.key("orders"), client_order_id.to_string()).await?;
        val.map(|s| serde_json::from_str::<OrderAny>(&s).map_err(Into::into)).transpose()
    }

    async fn load_position(&self, position_id: &PositionId) -> anyhow::Result<Option<Position>> {
        let mut conn = self.conn.clone();
        let val: Option<String> = conn.hget(self.key("positions"), position_id.to_string()).await?;
        val.map(|s| serde_json::from_str::<Position>(&s).map_err(Into::into)).transpose()
    }

    fn load_actor(&self, _id: &ComponentId) -> anyhow::Result<AHashMap<String, Bytes>> { Ok(Default::default()) }
    fn load_strategy(&self, _id: &StrategyId) -> anyhow::Result<AHashMap<String, Bytes>> { Ok(Default::default()) }
    fn load_signals(&self, _name: &str) -> anyhow::Result<Vec<Signal>> { Ok(vec![]) }
    fn load_custom_data(&self, _data_type: &DataType) -> anyhow::Result<Vec<CustomData>> { Ok(vec![]) }
    fn load_order_snapshot(&self, _id: &ClientOrderId) -> anyhow::Result<Option<OrderSnapshot>> { Ok(None) }
    fn load_position_snapshot(&self, _id: &PositionId) -> anyhow::Result<Option<PositionSnapshot>> { Ok(None) }
    fn load_quotes(&self, _iid: &InstrumentId) -> anyhow::Result<Vec<QuoteTick>> { Ok(vec![]) }
    fn load_trades(&self, _iid: &InstrumentId) -> anyhow::Result<Vec<TradeTick>> { Ok(vec![]) }
    fn load_funding_rates(&self, _iid: &InstrumentId) -> anyhow::Result<Vec<FundingRateUpdate>> { Ok(vec![]) }
    fn load_bars(&self, _iid: &InstrumentId) -> anyhow::Result<Vec<Bar>> { Ok(vec![]) }

    fn add(&self, _key: String, _value: Bytes) -> anyhow::Result<()> { Ok(()) }
    fn add_currency(&self, _c: &Currency) -> anyhow::Result<()> { Ok(()) }
    fn add_instrument(&self, _i: &InstrumentAny) -> anyhow::Result<()> { Ok(()) }
    fn add_synthetic(&self, _s: &SyntheticInstrument) -> anyhow::Result<()> { Ok(()) }

    fn add_account(&self, account: &AccountAny) -> anyhow::Result<()> {
        let json = serde_json::to_string(account)?;
        let key  = self.key("accounts");
        let id   = account.id().to_string();
        self.block(async move {
            let mut conn = self.conn.clone();
            let _: () = conn.hset(key, id, json).await?;
            Ok(())
        })
    }

    fn add_order(&self, order: &OrderAny, client_id: Option<ClientId>) -> anyhow::Result<()> {
        let json = serde_json::to_string(order)?;
        let key  = self.key("orders");
        let idx  = self.key("index:order_client");
        let coid = order.client_order_id().to_string();
        let cid  = client_id.map(|c| c.to_string());
        self.block(async move {
            let mut conn = self.conn.clone();
            let _: () = conn.hset(&key, &coid, &json).await?;
            if let Some(c) = cid {
                let _: () = conn.hset(idx, coid, c).await?;
            }
            Ok(())
        })
    }

    fn add_order_snapshot(&self, _snap: &OrderSnapshot) -> anyhow::Result<()> { Ok(()) }

    fn add_position(&self, position: &Position) -> anyhow::Result<()> {
        let json = serde_json::to_string(position)?;
        let key  = self.key("positions");
        let id   = position.id.to_string();
        self.block(async move {
            let mut conn = self.conn.clone();
            let _: () = conn.hset(key, id, json).await?;
            Ok(())
        })
    }

    fn add_position_snapshot(&self, _snap: &PositionSnapshot) -> anyhow::Result<()> { Ok(()) }
    fn add_order_book(&self, _ob: &OrderBook) -> anyhow::Result<()> { Ok(()) }
    fn add_signal(&self, _s: &Signal) -> anyhow::Result<()> { Ok(()) }
    fn add_custom_data(&self, _d: &CustomData) -> anyhow::Result<()> { Ok(()) }
    fn add_quote(&self, _q: &QuoteTick) -> anyhow::Result<()> { Ok(()) }
    fn add_trade(&self, _t: &TradeTick) -> anyhow::Result<()> { Ok(()) }
    fn add_funding_rate(&self, _f: &FundingRateUpdate) -> anyhow::Result<()> { Ok(()) }
    fn add_bar(&self, _b: &Bar) -> anyhow::Result<()> { Ok(()) }

    fn index_venue_order_id(&self, client_order_id: ClientOrderId, venue_order_id: VenueOrderId) -> anyhow::Result<()> {
        let key  = self.key("index:order_venue");
        let coid = client_order_id.to_string();
        let void = venue_order_id.to_string();
        self.block(async move {
            let mut conn = self.conn.clone();
            let _: () = conn.hset(key, coid, void).await?;
            Ok(())
        })
    }

    fn index_order_position(&self, client_order_id: ClientOrderId, position_id: PositionId) -> anyhow::Result<()> {
        let key  = self.key("index:order_pos");
        let coid = client_order_id.to_string();
        let pid  = position_id.to_string();
        self.block(async move {
            let mut conn = self.conn.clone();
            let _: () = conn.hset(key, coid, pid).await?;
            Ok(())
        })
    }

    fn update_account(&self, account: &AccountAny) -> anyhow::Result<()> {
        self.add_account(account)
    }

    fn update_order(&self, event: &OrderEventAny) -> anyhow::Result<()> {
        let coid  = event.client_order_id();
        let key   = self.key("orders");
        let event = event.clone();
        self.block(async move {
            let mut conn = self.conn.clone();
            let val: Option<String> = conn.hget(&key, coid.to_string()).await?;
            if let Some(s) = val {
                let mut order: OrderAny = serde_json::from_str(&s)?;
                order.apply(event).map_err(|e| anyhow::anyhow!("{e}"))?;
                let json = serde_json::to_string(&order)?;
                let _: () = conn.hset(key, coid.to_string(), json).await?;
            }
            Ok(())
        })
    }

    fn update_position(&self, position: &Position) -> anyhow::Result<()> {
        self.add_position(position)
    }

    fn update_strategy(&self, _strategy_id: &StrategyId, _state: &AHashMap<String, Bytes>) -> anyhow::Result<()> { Ok(()) }
    fn update_actor(&self, _component_id: &ComponentId, _state: &AHashMap<String, Bytes>) -> anyhow::Result<()> { Ok(()) }

    fn delete_actor(&self, _id: &ComponentId) -> anyhow::Result<()> { Ok(()) }
    fn delete_strategy(&self, _id: &StrategyId) -> anyhow::Result<()> { Ok(()) }

    fn delete_order(&self, client_order_id: &ClientOrderId) -> anyhow::Result<()> {
        let key  = self.key("orders");
        let coid = client_order_id.to_string();
        self.block(async move {
            let mut conn = self.conn.clone();
            let _: () = conn.hdel(key, coid).await?;
            Ok(())
        })
    }

    fn delete_position(&self, position_id: &PositionId) -> anyhow::Result<()> {
        let key = self.key("positions");
        let pid = position_id.to_string();
        self.block(async move {
            let mut conn = self.conn.clone();
            let _: () = conn.hdel(key, pid).await?;
            Ok(())
        })
    }

    fn delete_account_event(&self, _account_id: &AccountId, _event_id: &str) -> anyhow::Result<()> { Ok(()) }

    fn snapshot_order_state(&self, _order: &OrderAny) -> anyhow::Result<()> { Ok(()) }
    fn snapshot_position_state(&self, _position: &Position, _ts_snapshot: UnixNanos, _unrealized_pnl: Option<Money>) -> anyhow::Result<()> { Ok(()) }
    fn heartbeat(&self, _timestamp: UnixNanos) -> anyhow::Result<()> { Ok(()) }
}
