/// Snapshot emitted when a time-bucket closes.
#[derive(Debug, Clone, Default)]
pub struct CvdObvSnapshot {
    pub ts_ns: i64,
    pub cvd: f64,
    pub obv: f64,
    pub delta: f64,
    pub buy_vol: f64,
    pub sell_vol: f64,
}

/// CVD/OBV FSM — one instance per (instrument, interval) pair.
#[derive(Debug)]
pub struct CvdObvFsm {
    interval_ns: i64,
    bucket_start_ns: i64,
    bucket_end_ns: i64,
    cum_obv: f64,
    cum_delta: f64,
    bkt_obv: f64,
    bkt_delta: f64,
    bkt_buy: f64,
    bkt_sell: f64,
    last_price: f64,
    initialized: bool,
}

impl CvdObvFsm {
    pub fn new(interval_ms: i64) -> Self {
        Self {
            interval_ns: interval_ms * 1_000_000,
            bucket_start_ns: 0,
            bucket_end_ns: 0,
            cum_obv: 0.0,
            cum_delta: 0.0,
            bkt_obv: 0.0,
            bkt_delta: 0.0,
            bkt_buy: 0.0,
            bkt_sell: 0.0,
            last_price: 0.0,
            initialized: false,
        }
    }

    pub fn process_tick(&mut self, ts_ns: i64, price: f64, size: f64, side: &str) -> Option<CvdObvSnapshot> {
        if !self.initialized {
            self.bucket_start_ns = floor_ns(ts_ns, self.interval_ns);
            self.bucket_end_ns = self.bucket_start_ns + self.interval_ns;
            self.last_price = price;
            self.initialized = true;
            self.apply_tick(price, size, side);
            return None;
        }

        if ts_ns >= self.bucket_end_ns {
            self.cum_obv += self.bkt_obv;
            self.cum_delta += self.bkt_delta;

            let snap = CvdObvSnapshot {
                ts_ns: self.bucket_start_ns,
                cvd: self.cum_delta,
                obv: self.cum_obv,
                delta: self.bkt_delta,
                buy_vol: self.bkt_buy,
                sell_vol: self.bkt_sell,
            };

            while ts_ns >= self.bucket_end_ns {
                self.bucket_start_ns = self.bucket_end_ns;
                self.bucket_end_ns += self.interval_ns;
            }

            self.bkt_obv = 0.0;
            self.bkt_delta = 0.0;
            self.bkt_buy = 0.0;
            self.bkt_sell = 0.0;
            self.last_price = price;

            self.apply_tick(price, size, side);
            return Some(snap);
        }

        self.apply_tick(price, size, side);
        None
    }

    pub fn current_cvd(&self) -> f64 { self.cum_delta + self.bkt_delta }
    pub fn current_obv(&self) -> f64 { self.cum_obv + self.bkt_obv }

    fn apply_tick(&mut self, price: f64, size: f64, side: &str) {
        let price_diff = price - self.last_price;
        let obv_sign = if price_diff > 0.0 { 1.0 } else if price_diff < 0.0 { -1.0 } else { 0.0 };
        self.bkt_obv += obv_sign * size;

        let (buy_part, sell_part, delta) = classify_side(side, price_diff, size);
        self.bkt_buy += buy_part;
        self.bkt_sell += sell_part;
        self.bkt_delta += delta;

        self.last_price = price;
    }
}

fn floor_ns(ts_ns: i64, interval_ns: i64) -> i64 {
    (ts_ns / interval_ns) * interval_ns
}

/// Classify a trade side string into (buy_vol, sell_vol, delta).
pub(crate) fn classify_side(side: &str, price_diff: f64, size: f64) -> (f64, f64, f64) {
    match side {
        // NautilusTrader Rust strum Display: "Buyer" / "Seller"
        // NautilusTrader Python .name: "BUYER" / "SELLER"
        // Bybit CSV: "Buy" / "Sell"
        "B" | "BUY" | "Buy" | "buy" | "BUYER" | "Buyer" => (size, 0.0, size),
        "S" | "SELL" | "Sell" | "sell" | "SELLER" | "Seller" => (0.0, size, -size),
        _ => {
            let d = if price_diff > 0.0 { size } else if price_diff < 0.0 { -size } else { 0.0 };
            let (b, s) = if d >= 0.0 { (size, 0.0) } else { (0.0, size) };
            (b, s, d)
        }
    }
}
