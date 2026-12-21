use serde_json::Value;

pub trait StrategyStateStore: Send + Sync {
    fn save(&self, strategy_id: &str, instrument_id: &str, state: &Value);
    fn load(&self, strategy_id: &str, instrument_id: &str) -> Option<Value>;
    fn delete(&self, strategy_id: &str, instrument_id: &str);
}
