use std::collections::BTreeMap;

use super::cvd_obv::classify_side;

const TOP_N: usize = 200;

#[derive(Debug, Clone)]
pub struct MarketProfileSnapshot {
    pub ts_ns: i64,
    pub interval_ms: i64,
    pub profile_type: String,
    pub poc: f64,
    pub vah: f64,
    pub val: f64,
    pub eq: f64,
    pub prices_json: String,
    pub vols_json: String,
}

#[derive(Debug)]
pub struct MarketProfileFsm {
    interval_ns: i64,
    price_tick: f64,
    bucket_start_ns: i64,
    bucket_end_ns: i64,
    total: BTreeMap<i64, f64>,
    up: BTreeMap<i64, f64>,
    down: BTreeMap<i64, f64>,
    last_price: f64,
    initialized: bool,
}

impl MarketProfileFsm {
    pub fn new(interval_ms: i64, price_tick: f64) -> Self {
        Self {
            interval_ns: interval_ms * 1_000_000,
            price_tick,
            bucket_start_ns: 0,
            bucket_end_ns: 0,
            total: BTreeMap::new(),
            up: BTreeMap::new(),
            down: BTreeMap::new(),
            last_price: 0.0,
            initialized: false,
        }
    }

    pub fn process_tick(&mut self, ts_ns: i64, price: f64, size: f64, side: &str) -> Vec<MarketProfileSnapshot> {
        if !self.initialized {
            self.bucket_start_ns = floor_ns(ts_ns, self.interval_ns);
            self.bucket_end_ns = self.bucket_start_ns + self.interval_ns;
            self.last_price = price;
            self.initialized = true;
            self.accumulate(price, size, side);
            return vec![];
        }

        let mut out = vec![];
        while ts_ns >= self.bucket_end_ns {
            out.extend(self.build_profiles(self.bucket_end_ns));
            self.reset(self.bucket_end_ns);
        }
        self.accumulate(price, size, side);
        out
    }

    fn price_key(&self, price: f64) -> i64 {
        (price / self.price_tick).floor() as i64
    }

    fn key_to_price(&self, key: i64) -> f64 {
        key as f64 * self.price_tick
    }

    fn accumulate(&mut self, price: f64, size: f64, side: &str) {
        let key = self.price_key(price);
        *self.total.entry(key).or_insert(0.0) += size;

        let price_diff = price - self.last_price;
        let (buy_part, sell_part, _) = classify_side(side, price_diff, size);
        if buy_part > 0.0 {
            *self.up.entry(key).or_insert(0.0) += buy_part;
        }
        if sell_part > 0.0 {
            *self.down.entry(key).or_insert(0.0) += sell_part;
        }
        self.last_price = price;
    }

    fn reset(&mut self, new_start: i64) {
        self.bucket_start_ns = new_start;
        self.bucket_end_ns = new_start + self.interval_ns;
        self.total.clear();
        self.up.clear();
        self.down.clear();
    }

    fn build_profiles(&self, ts_ns: i64) -> Vec<MarketProfileSnapshot> {
        let interval_ms = self.interval_ns / 1_000_000;
        vec![
            self.build_one(ts_ns, interval_ms, "total", &self.total),
            self.build_one(ts_ns, interval_ms, "up", &self.up),
            self.build_one(ts_ns, interval_ms, "down", &self.down),
        ]
    }

    fn build_one(&self, ts_ns: i64, interval_ms: i64, profile_type: &str, src: &BTreeMap<i64, f64>) -> MarketProfileSnapshot {
        let trimmed = trim_top_n(src, TOP_N);
        let (poc, vah, val, eq) = stats(&trimmed, |k| self.key_to_price(*k));

        let (prices, vols): (Vec<f64>, Vec<f64>) = trimmed
            .iter()
            .map(|(k, &v)| (self.key_to_price(*k), v))
            .unzip();
        let prices_json = serde_json::to_string(&prices).unwrap_or_default();
        let vols_json = serde_json::to_string(&vols).unwrap_or_default();

        MarketProfileSnapshot { ts_ns, interval_ms, profile_type: profile_type.to_string(), poc, vah, val, eq, prices_json, vols_json }
    }
}

fn trim_top_n(src: &BTreeMap<i64, f64>, n: usize) -> BTreeMap<i64, f64> {
    if src.len() <= n {
        return src.clone();
    }
    let mut pairs: Vec<(i64, f64)> = src.iter().map(|(&k, &v)| (k, v)).collect();
    pairs.select_nth_unstable_by(n, |a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    pairs[..n].iter().cloned().collect()
}

fn stats<K: Ord + Copy>(src: &BTreeMap<K, f64>, to_price: impl Fn(&K) -> f64) -> (f64, f64, f64, f64) {
    if src.is_empty() { return (0.0, 0.0, 0.0, 0.0); }
    let total: f64 = src.values().sum();
    if total == 0.0 { return (0.0, 0.0, 0.0, 0.0); }

    let poc_key = src.iter()
        .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(k, _)| k).unwrap();
    let poc = to_price(poc_key);

    let mut cum = 0.0;
    let mut val = poc;
    let mut vah = poc;
    let mut vah_set = false;
    for (key, &vol) in src.iter() {
        cum += vol;
        let price = to_price(key);
        if cum / total <= 0.30 { val = price; }
        if cum / total >= 0.70 && !vah_set { vah = price; vah_set = true; }
    }
    (poc, vah, val, (val + vah) / 2.0)
}

fn floor_ns(ts_ns: i64, interval_ns: i64) -> i64 {
    (ts_ns / interval_ns) * interval_ns
}
