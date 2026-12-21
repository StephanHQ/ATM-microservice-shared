use super::cvd_obv::classify_side;

#[derive(Debug, Clone)]
pub struct TrendReversalBar {
    pub ts_open_ns: i64,
    pub ts_close_ns: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
    pub direction: i32,
    pub buy_vol: f64,
    pub sell_vol: f64,
    pub delta: f64,
    pub cum_delta: f64,
    pub obv: f64,
}

#[derive(Debug)]
pub struct TrendReversalFsm {
    tick_trend: f64,
    tick_reversal: f64,
    price_tick: f64,
    open: f64,
    high: f64,
    low: f64,
    volume: f64,
    direction: i32,
    buy_vol_bkt: f64,
    sell_vol_bkt: f64,
    delta_bkt: f64,
    cum_delta: f64,
    obv: f64,
    last_price: f64,
    ts_open_ns: i64,
}

impl TrendReversalFsm {
    pub fn new(tick_trend: f64, tick_reversal: f64, first_price: f64, ts_ns: i64, price_tick: f64) -> Self {
        let floored = (first_price / tick_trend).floor() * tick_trend;
        Self {
            tick_trend,
            tick_reversal,
            price_tick,
            open: floored,
            high: floored,
            low: floored,
            volume: 0.0,
            direction: 1,
            buy_vol_bkt: 0.0,
            sell_vol_bkt: 0.0,
            delta_bkt: 0.0,
            cum_delta: 0.0,
            obv: 0.0,
            last_price: first_price,
            ts_open_ns: ts_ns,
        }
    }

    pub fn process_tick(&mut self, ts_ns: i64, price: f64, size: f64, side: &str) -> Vec<TrendReversalBar> {
        let tt  = self.tick_trend;
        let trv = self.tick_reversal;
        let mut bars = Vec::new();

        // Loop: a single gap tick may overshoot through multiple thresholds.
        // Each iteration emits one clean synthetic bar (no gap wick) and rolls
        // to the next open. The price/volume/flow are applied only once the
        // tick finally settles inside the new bar's window.
        loop {
            let price_move = price - self.open;

            let trigger = if self.direction == 1 && price_move >= tt {
                Some((self.open + tt, 1))
            } else if self.direction == -1 && price_move <= -tt {
                Some((self.open - tt, -1))
            } else if self.direction == 1 && price_move <= -trv {
                Some((self.open - trv, -1))
            } else if self.direction == -1 && price_move >= trv {
                Some((self.open + trv, 1))
            } else {
                None
            };

            match trigger {
                Some((close, new_dir)) => {
                    bars.push(self.emit(ts_ns, close, new_dir));
                    self.roll(close, new_dir, ts_ns);
                    // Do NOT apply price to high/low yet — the tick may still
                    // overshoot the new bar's threshold. Check again next iteration.
                }
                None => {
                    // Tick settles here: apply volume, flow, and price range.
                    self.volume += size;
                    self.high = self.high.max(price);
                    self.low  = self.low.min(price);
                    self.accumulate_flow(price, size, side);
                    break;
                }
            }
        }

        bars
    }

    fn accumulate_flow(&mut self, price: f64, size: f64, side: &str) {
        let price_diff = price - self.last_price;
        let (buy_part, sell_part, delta) = classify_side(side, price_diff, size);
        self.buy_vol_bkt += buy_part;
        self.sell_vol_bkt += sell_part;
        self.delta_bkt += delta;
        self.last_price = price;
    }

    fn emit(&self, ts_ns: i64, close: f64, direction: i32) -> TrendReversalBar {
        let round = |v: f64| (v / self.price_tick).round() * self.price_tick;
        TrendReversalBar {
            ts_open_ns: self.ts_open_ns,
            ts_close_ns: ts_ns,
            open: self.open,
            high: round(self.high.max(close)),
            low:  round(self.low.min(close)),
            close,
            volume: self.volume,
            direction,
            buy_vol: self.buy_vol_bkt,
            sell_vol: self.sell_vol_bkt,
            delta: self.delta_bkt,
            // Running totals including this bar; `roll()` adds the same amounts.
            cum_delta: self.cum_delta + self.delta_bkt,
            obv: self.obv + (direction as f64) * self.volume,
        }
    }

    fn roll(&mut self, new_open: f64, direction: i32, ts_ns: i64) {
        self.cum_delta += self.delta_bkt;
        self.obv += (direction as f64) * self.volume;
        self.open = new_open;
        self.high = new_open;
        self.low = new_open;
        self.volume = 0.0;
        self.direction = direction;
        self.buy_vol_bkt = 0.0;
        self.sell_vol_bkt = 0.0;
        self.delta_bkt = 0.0;
        self.ts_open_ns = ts_ns;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_totals_include_the_bar_itself() {
        let mut fsm = TrendReversalFsm::new(4.0, 2.0, 100.0, 0, 1.0);
        let ticks = [
            (101.0, 10.0, "B"),
            (104.0, 3.0, "B"), // closes an up bar, volume 10
            (106.0, 5.0, "S"),
            (108.0, 2.0, "B"), // closes an up bar, volume 3 + 5
            (107.0, 7.0, "S"),
            (106.0, 1.0, "S"), // closes a down bar, volume 2 + 7
            (108.0, 4.0, "B"), // closes an up bar, volume 1
        ];
        let mut bars = Vec::new();
        for (i, (price, size, side)) in ticks.into_iter().enumerate() {
            bars.extend(fsm.process_tick(i as i64, price, size, side));
        }

        let column = |f: fn(&TrendReversalBar) -> f64| bars.iter().map(f).collect::<Vec<_>>();
        assert_eq!(column(|b| b.direction as f64), [1.0, 1.0, -1.0, 1.0]);
        assert_eq!(column(|b| b.volume), [10.0, 8.0, 9.0, 1.0]);
        assert_eq!(column(|b| b.obv), [10.0, 18.0, 9.0, 10.0]);
        assert_eq!(column(|b| b.cum_delta), [10.0, 8.0, 3.0, 2.0]);
    }
}
