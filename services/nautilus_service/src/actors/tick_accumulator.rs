use nautilus_model::data::TradeTick;

/// Accumulates per-bar tick-level order flow stats from raw `TradeTick` events.
///
/// Call `process_trade()` on every incoming tick, then `snapshot_and_reset()` when a
/// bar closes to obtain enriched values for `CandleView`.
pub struct TickAccumulator {
    cum_delta: f64,
    cum_obv: f64,
    bar_delta: f64,
    bar_buy_vol: f64,
    bar_sell_vol: f64,
    last_close: f64,
}

impl TickAccumulator {
    pub fn new() -> Self {
        Self {
            cum_delta: 0.0,
            cum_obv: 0.0,
            bar_delta: 0.0,
            bar_buy_vol: 0.0,
            bar_sell_vol: 0.0,
            last_close: f64::NAN,
        }
    }

    pub fn process_trade(&mut self, tick: &TradeTick) {
        let size = f64::from(tick.size);
        let side = tick.aggressor_side.to_string();
        let (buy_vol, sell_vol, delta) = classify_aggressor(&side, size);
        self.bar_delta    += delta;
        self.bar_buy_vol  += buy_vol;
        self.bar_sell_vol += sell_vol;
    }

    /// Accept pre-classified values from `TickFanoutActor` — avoids re-parsing.
    pub fn process_parsed(&mut self, buy_vol: f64, sell_vol: f64, delta: f64) {
        self.bar_delta    += delta;
        self.bar_buy_vol  += buy_vol;
        self.bar_sell_vol += sell_vol;
    }

    /// Call when a bar closes. Returns `(cum_delta, bar_delta, buy_vol, sell_vol, cum_obv)`.
    ///
    /// Maps to `CandleView` fields:
    /// - `cvd`         = cum_delta  (session running CVD)
    /// - `delta`       = bar_delta  (this bar's net buy-sell volume)
    /// - `buy_volume`  = buy_vol
    /// - `sell_volume` = sell_vol
    /// - `obv`         = cum_obv    (session running OBV, bar-close direction)
    pub fn snapshot_and_reset(&mut self, close: f64) -> (f64, f64, f64, f64, f64) {
        self.cum_delta += self.bar_delta;

        let bar_volume  = self.bar_buy_vol + self.bar_sell_vol;
        let obv_delta   = if self.last_close.is_nan() {
            0.0
        } else if close > self.last_close {
            bar_volume
        } else if close < self.last_close {
            -bar_volume
        } else {
            0.0
        };
        self.cum_obv += obv_delta;

        let result = (self.cum_delta, self.bar_delta, self.bar_buy_vol, self.bar_sell_vol, self.cum_obv);

        self.bar_delta    = 0.0;
        self.bar_buy_vol  = 0.0;
        self.bar_sell_vol = 0.0;
        self.last_close   = close;

        result
    }
}

/// Classify aggressor side string → (buy_vol, sell_vol, delta).
/// Matches the same strings produced by `AggressorSide::to_string()`.
fn classify_aggressor(side: &str, size: f64) -> (f64, f64, f64) {
    match side {
        "B" | "Buy" | "BUY" | "buy" | "Buyer" | "BUYER" => (size, 0.0, size),
        "S" | "Sell" | "SELL" | "sell" | "Seller" | "SELLER" => (0.0, size, -size),
        _ => (0.0, 0.0, 0.0),
    }
}
