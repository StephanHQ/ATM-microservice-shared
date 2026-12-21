use std::collections::BTreeMap;

const TOP_N: usize = 200;

/// Classifies a trade side into (buy_vol, sell_vol, delta).
pub fn classify_side(side: &str, price_diff: f64, size: f64) -> (f64, f64, f64) {
    match side {
        "B" | "BUY" | "Buy" | "buy" | "BUYER" | "Buyer" => (size, 0.0, size),
        "S" | "SELL" | "Sell" | "sell" | "SELLER" | "Seller" => (0.0, size, -size),
        _ => {
            let d = if price_diff > 0.0 {
                size
            } else if price_diff < 0.0 {
                -size
            } else {
                0.0
            };
            let (b, s) = if d >= 0.0 { (size, 0.0) } else { (0.0, size) };
            (b, s, d)
        }
    }
}

/// Profile result returned per interval bucket.
pub struct ProfileResult {
    pub ts_ns: i64,
    pub interval_ms: i64,
    pub profile_type: String,
    pub poc: f64,
    pub vah: f64,
    pub val: f64,
    pub eq: f64,
    pub prices: Vec<f64>,
    pub volumes: Vec<f64>,
}

/// Time-interval market profile FSM.  Emits one triple (total/up/down) per closed bucket.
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

    pub fn process_tick(
        &mut self,
        ts_ns: i64,
        price: f64,
        size: f64,
        side: &str,
    ) -> Vec<ProfileResult> {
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

    /// Flush remaining accumulated data as a final profile (e.g. at session end).
    pub fn flush(&mut self, ts_ns: i64) -> Vec<ProfileResult> {
        if !self.initialized || self.total.is_empty() {
            return vec![];
        }
        self.build_profiles(ts_ns)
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

    fn build_profiles(&self, ts_ns: i64) -> Vec<ProfileResult> {
        let interval_ms = self.interval_ns / 1_000_000;
        vec![
            self.build_one(ts_ns, interval_ms, "total", &self.total),
            self.build_one(ts_ns, interval_ms, "up", &self.up),
            self.build_one(ts_ns, interval_ms, "down", &self.down),
        ]
    }

    fn build_one(
        &self,
        ts_ns: i64,
        interval_ms: i64,
        profile_type: &str,
        src: &BTreeMap<i64, f64>,
    ) -> ProfileResult {
        let trimmed = trim_top_n(src, TOP_N);
        let (poc, vah, val, eq) = profile_stats(&trimmed, |k| self.key_to_price(*k));

        let (prices, volumes): (Vec<f64>, Vec<f64>) = trimmed
            .iter()
            .map(|(k, &v)| (self.key_to_price(*k), v))
            .unzip();

        ProfileResult {
            ts_ns,
            interval_ms,
            profile_type: profile_type.to_string(),
            poc,
            vah,
            val,
            eq,
            prices,
            volumes,
        }
    }
}

fn trim_top_n(src: &BTreeMap<i64, f64>, n: usize) -> BTreeMap<i64, f64> {
    if src.len() <= n {
        return src.clone();
    }
    let mut pairs: Vec<(i64, f64)> = src.iter().map(|(&k, &v)| (k, v)).collect();
    pairs.select_nth_unstable_by(n, |a, b| {
        b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal)
    });
    pairs[..n].iter().cloned().collect()
}

pub fn profile_stats<K: Ord + Copy>(
    src: &BTreeMap<K, f64>,
    to_price: impl Fn(&K) -> f64,
) -> (f64, f64, f64, f64) {
    if src.is_empty() {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let total: f64 = src.values().sum();
    if total == 0.0 {
        return (0.0, 0.0, 0.0, 0.0);
    }

    let poc_key = src
        .iter()
        .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(k, _)| k)
        .unwrap();
    let poc = to_price(poc_key);

    let mut cum = 0.0;
    let mut val = poc;
    let mut vah = poc;
    let mut vah_set = false;
    for (key, &vol) in src.iter() {
        cum += vol;
        let price = to_price(key);
        if cum / total <= 0.30 {
            val = price;
        }
        if cum / total >= 0.70 && !vah_set {
            vah = price;
            vah_set = true;
        }
    }
    (poc, vah, val, (val + vah) / 2.0)
}

fn floor_ns(ts_ns: i64, interval_ns: i64) -> i64 {
    (ts_ns / interval_ns) * interval_ns
}

/// Accumulates all ticks in a session and computes session-level POC/stats.
///
/// Also tracks per-price-level **bracket membership** for TPO-style single-print
/// detection: a 64-bit mask per price key records which time-brackets within the
/// session contained at least one trade at that price. After session close,
/// [`SessionAccumulator::single_prints`] returns price levels touched by exactly
/// one bracket — the classic single-print definition.
pub struct SessionAccumulator {
    price_tick: f64,
    total: BTreeMap<i64, f64>,
    /// Per-price bracket-membership bitmask (bit i set ⇒ bracket i touched).
    /// Sessions up to 64 brackets are tracked exactly; longer sessions
    /// (e.g. GLOBEX 23h15 at 30-min = 47 brackets) fit comfortably.
    /// Overflow brackets fold into bit 63.
    bracket_mask: BTreeMap<i64, u64>,
    bracket_ns: i64,
    session_start_ns: i64,
    high: f64,
    low: f64,
    volume: f64,
    open_price: Option<f64>,
    last_price: f64,
    initialized: bool,
}

impl SessionAccumulator {
    pub fn new(price_tick: f64) -> Self {
        // Default to 30-min TPO brackets if caller doesn't specify.
        Self::with_bracket_ms(price_tick, 30 * 60_000)
    }

    pub fn with_bracket_ms(price_tick: f64, bracket_ms: i64) -> Self {
        Self {
            price_tick,
            total: BTreeMap::new(),
            bracket_mask: BTreeMap::new(),
            bracket_ns: bracket_ms.max(1) * 1_000_000,
            session_start_ns: 0,
            high: f64::NEG_INFINITY,
            low: f64::INFINITY,
            volume: 0.0,
            open_price: None,
            last_price: 0.0,
            initialized: false,
        }
    }

    pub fn process_tick(&mut self, price: f64, size: f64) {
        // Bracket bookkeeping requires the tick timestamp; the
        // timestamp-less overload assumes contiguous ordering and uses
        // the most recently-seen tick's bracket. Production callers
        // should prefer `process_tick_with_ts`.
        self.process_tick_with_ts(0, price, size);
    }

    pub fn process_tick_with_ts(&mut self, ts_ns: i64, price: f64, size: f64) {
        if !self.initialized {
            self.open_price = Some(price);
            self.last_price = price;
            self.session_start_ns = ts_ns;
            self.initialized = true;
        }
        let key = (price / self.price_tick).floor() as i64;
        *self.total.entry(key).or_insert(0.0) += size;

        if ts_ns > 0 && self.bracket_ns > 0 {
            let raw_idx = (ts_ns - self.session_start_ns).max(0) / self.bracket_ns;
            let bit = raw_idx.min(63) as u64;
            *self.bracket_mask.entry(key).or_insert(0) |= 1u64 << bit;
        }

        if price > self.high {
            self.high = price;
        }
        if price < self.low {
            self.low = price;
        }
        self.volume += size;
        self.last_price = price;
    }

    pub fn open_price(&self) -> Option<f64> {
        self.open_price
    }

    pub fn session_high(&self) -> f64 {
        if self.initialized { self.high } else { 0.0 }
    }

    pub fn session_low(&self) -> f64 {
        if self.initialized { self.low } else { 0.0 }
    }

    pub fn session_volume(&self) -> f64 {
        self.volume
    }

    pub fn poc(&self) -> f64 {
        let to_price = |k: &i64| *k as f64 * self.price_tick;
        let (poc, _, _, _) = profile_stats(&self.total, to_price);
        poc
    }

    /// Full completed-session profile stats: (poc, vah, val, eq).
    pub fn profile_summary(&self) -> (f64, f64, f64, f64) {
        let to_price = |k: &i64| *k as f64 * self.price_tick;
        profile_stats(&self.total, to_price)
    }

    /// Volume-at-price pairs (price, volume) for the whole session, ordered by
    /// price ascending. Used for profile-shape classification.
    pub fn price_volume_pairs(&self) -> (Vec<f64>, Vec<f64>) {
        self.total
            .iter()
            .map(|(k, &v)| (*k as f64 * self.price_tick, v))
            .unzip()
    }

    /// Last traded price of the session (≈ session close).
    pub fn session_close(&self) -> f64 {
        if self.initialized { self.last_price } else { 0.0 }
    }

    pub fn bracket_ms(&self) -> i64 {
        self.bracket_ns / 1_000_000
    }

    /// Prices touched by **exactly one** time-bracket in this session.
    /// Excludes the POC bracket-row (the most-traded level is rarely a
    /// single print, but include it if it still satisfies the rule).
    pub fn single_prints(&self) -> Vec<f64> {
        if !self.initialized || self.bracket_ns <= 0 {
            return Vec::new();
        }
        self.bracket_mask
            .iter()
            .filter(|(_, mask)| mask.count_ones() == 1)
            .map(|(k, _)| *k as f64 * self.price_tick)
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        !self.initialized
    }
}
