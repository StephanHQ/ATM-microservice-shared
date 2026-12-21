use std::sync::Arc;
use redis::Commands;
use serde_json::Value;
use strategy_core::state_store::StrategyStateStore;

pub struct RedisStateStore {
    client: Arc<redis::Client>,
}

impl RedisStateStore {
    pub fn new(redis_url: &str) -> anyhow::Result<Self> {
        Ok(Self { client: Arc::new(redis::Client::open(redis_url)?) })
    }
}

impl StrategyStateStore for RedisStateStore {
    fn save(&self, strategy_id: &str, instrument_id: &str, state: &Value) {
        let key = format!("strategy:state:{strategy_id}:{instrument_id}");
        let json = state.to_string();
        match self.client.get_connection() {
            Ok(mut con) => {
                let _: redis::RedisResult<()> = con.set(&key, &json);
            }
            Err(e) => tracing::warn!(key, error = %e, "state_store: save failed"),
        }
    }

    fn load(&self, strategy_id: &str, instrument_id: &str) -> Option<Value> {
        let key = format!("strategy:state:{strategy_id}:{instrument_id}");
        let mut con = self.client.get_connection()
            .map_err(|e| tracing::warn!(error = %e, "state_store: load connect failed"))
            .ok()?;
        let raw: String = con.get(&key)
            .map_err(|e| tracing::debug!(key, error = %e, "state_store: key not found"))
            .ok()?;
        serde_json::from_str(&raw)
            .map_err(|e| tracing::warn!(key, error = %e, "state_store: JSON parse failed"))
            .ok()
    }

    fn delete(&self, strategy_id: &str, instrument_id: &str) {
        let key = format!("strategy:state:{strategy_id}:{instrument_id}");
        match self.client.get_connection() {
            Ok(mut con) => {
                let _: redis::RedisResult<()> = con.del(&key);
            }
            Err(e) => tracing::warn!(key, error = %e, "state_store: delete failed"),
        }
    }
}
