// shared/strategy_core/src/strategies/cctr_trader.rs
//
// CCTR the way the trader explains it in the video of 2021-12-08, and nothing else (H019, H024).
// Needs trend-reversal candles of $22 (trend) / $13 (reversal).
//
//   signal  a candle changes direction and leaves a tail on its open side
//   where   at a level the trader marks on the chart, see `modules::key_levels`
//   why     long: sellers pushed harder than at the last swing low but price stayed above it
//           (CVD divergence), or price took out that low and closed back above it (sweep).
//           Short: the same mirrored.
//   or      the candle ends the comeback after such a turn, see `Retests`. That comeback is a
//           level of its own, called "CC".
//   entry   market order the moment the candle closes
//   stop    just behind the tail, then at the entry price once half is off
//   targets half at one average 5-minute range, the rest at one average 10-minute range
//
// There are no settings on purpose: this is the base that other ideas are measured against.
// `cctr` is the older and much larger interpretation, which earlier results depend on.

use serde_json::{json, Value};

use super::cctr_common::TimeACR;
use crate::context::Context;
use crate::modules::key_levels::{KeyLevel, KeyLevels};
use crate::runtime::{DynStrategy, Requirement, StrategyFactory, StrategyInitContext};
use crate::types::{Decision, DecisionExtra, Side, TraceLog};
use indicators_core::prelude::{CandleView, TradeView};

/// Smallest tail, as a share of tail plus body.
const MIN_TAIL: f64 = 0.3;
/// Nobody can act on a candle that took less than a second.
const MIN_CANDLE_MS: i64 = 1_000;
/// A level counts when the candle came this close to it (0.05 % of price).
const LEVEL_DISTANCE: f64 = 0.0005;
/// Distance from the tail to the stop (0.01 % of price).
const STOP_BUFFER: f64 = 0.0001;
/// The average candle ranges use the last 14 candles and need at least half of them.
const RANGE_CANDLES: usize = 14;
/// How much of the last move a retest takes back. The "CC" in its middle is 66 %.
const COMEBACK: std::ops::RangeInclusive<f64> = 0.5..=0.79;

pub struct CctrTrader {
    /// Smallest move between two swings.
    min_swing: f64,
    levels: KeyLevels,
    range_5m: TimeACR,
    range_10m: TimeACR,
    /// Averages of the last finished candles.
    ranges: (f64, f64),
    swings: Swings,
    retests: Retests,
    /// Direction (true = up) and close time of the candle before.
    last_candle: Option<(bool, i64)>,
    trade: Option<Trade>,
}

struct Trade {
    is_long: bool,
    /// False while the entry order is on its way.
    filled: bool,
    half_off: bool,
    entry: f64,
    stop: f64,
    /// Distances from the entry.
    target_1: f64,
    target_2: f64,
    label: String,
}

impl CctrTrader {
    fn new(tick_reversal: f64) -> Self {
        Self {
            min_swing: 2.0 * tick_reversal,
            levels: KeyLevels::default(),
            range_5m: TimeACR::new(5, RANGE_CANDLES),
            range_10m: TimeACR::new(10, RANGE_CANDLES),
            ranges: (0.0, 0.0),
            swings: Swings::default(),
            retests: Retests::new(2.0 * tick_reversal),
            last_candle: None,
            trade: None,
        }
    }

    fn look_for_entry(&mut self, c: &CandleView) -> Option<Decision> {
        let up = c.close > c.open;
        let before = self.last_candle.replace((up, c.ts_ms));
        let (range_5m, range_10m) = self.ranges;
        self.swings.update(c, (range_5m / 2.0).max(self.min_swing));
        let is_retest = self.retests.update(c);

        let (was_up, opened) = before?;
        let tail = if up { c.open - c.low } else { c.high - c.open };
        let tail_share = tail / (tail + (c.close - c.open).abs());
        if up == was_up
            || tail_share < MIN_TAIL
            || c.ts_ms - opened < MIN_CANDLE_MS
            || self.trade.is_some()
            || self.range_10m.ranges.len() < RANGE_CANDLES / 2
        {
            return None;
        }
        let reason = self.swings.reason(up, c.close);
        let reach = LEVEL_DISTANCE * c.close;
        let levels = self.levels.between(c.low - reach, c.high + reach);
        let label = match (names(&levels), reason) {
            (Some(names), Some(reason)) => format!("{names} | {}", reason.text()),
            (names, _) if is_retest => format!("{} | retest", names.as_deref().unwrap_or("CC")),
            _ => return None,
        };

        let buffer = STOP_BUFFER * c.close;
        let (side, stop, sign) = if up {
            (Side::LongEnter, c.low - buffer, 1.0)
        } else {
            (Side::ShortEnter, c.high + buffer, -1.0)
        };
        let target_2 = range_10m.max(range_5m);
        self.trade = Some(Trade {
            is_long: up,
            filled: false,
            half_off: false,
            entry: c.close,
            stop,
            target_1: range_5m,
            target_2,
            label: label.clone(),
        });
        let features = json!({
            "direction": if up { "long" } else { "short" },
            "label": label,
            "tier": tier(&levels),
            "level_count": levels.len(),
            "top_level_name": levels.first().map_or("CC", |level| level.name),
            "has_sfp": reason == Some(Reason::Sweep),
            "div_cvd_fine": reason == Some(Reason::Divergence),
            "wick_ratio": tail_share,
            "acr_5m": range_5m,
            "acr_10m": range_10m,
            "sl_dist_pct": (c.close - stop).abs() / c.close,
            "sl_dist_acr": (c.close - stop).abs() / range_5m,
            "tp1_dist_acr": 1.0,
            "tp2_dist_acr": target_2 / range_5m,
            "hour_utc": c.ts_ms.rem_euclid(86_400_000) / 3_600_000,
        });
        Some(Decision {
            side,
            entry: c.close,
            stop_loss: Some(stop),
            take_profit: Some(c.close + sign * target_2),
            exit_size_pct: None,
            label: Some(label),
            ts_override: None,
            extra: Some(DecisionExtra::Generic(features)),
        })
    }

    fn look_for_exit(&mut self, price: f64) -> Option<Decision> {
        let trade = self.trade.as_mut().filter(|trade| trade.filled)?;
        let sign = if trade.is_long { 1.0 } else { -1.0 };
        let gain = sign * (price - trade.entry);
        let (stopped, share, what) = if sign * (price - trade.stop) <= 0.0 {
            (true, 1.0, if trade.half_off { "SL at entry" } else { "SL" })
        } else if !trade.half_off && gain >= trade.target_1 {
            trade.half_off = true;
            trade.stop = trade.entry;
            (false, 0.5, "TP1")
        } else if gain >= trade.target_2 {
            (false, 1.0, "TP2")
        } else {
            return None;
        };
        let side = match (trade.is_long, stopped) {
            (true, true) => Side::LongExitSl,
            (true, false) => Side::LongExitTp,
            (false, true) => Side::ShortExitSl,
            (false, false) => Side::ShortExitTp,
        };
        let label = format!("{what} | {}", trade.label);
        if share == 1.0 {
            self.trade = None;
        }
        Some(Decision {
            side,
            entry: price,
            stop_loss: None,
            take_profit: None,
            exit_size_pct: Some(share),
            label: Some(label),
            ts_override: None,
            extra: None,
        })
    }
}

/// Level names, each once, in the order of their weight.
fn names(levels: &[KeyLevel]) -> Option<String> {
    let mut names: Vec<&str> = levels.iter().map(|level| level.name).collect();
    names.dedup();
    (!names.is_empty()).then(|| names.join(" + "))
}

fn tier(levels: &[KeyLevel]) -> &'static str {
    // `KeyLevels::between` lists months first, then weeks.
    match levels.first().map(|level| level.name) {
        Some("mOpen" | "pmHigh" | "pmEQ" | "pmLow") => "Monthly",
        Some("wOpen" | "pwHigh" | "pwEQ" | "pwLow") => "Weekly",
        _ => "Daily",
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Reason {
    Divergence,
    Sweep,
}

impl Reason {
    fn text(self) -> &'static str {
        match self {
            Reason::Divergence => "CVD divergence",
            Reason::Sweep => "sweep",
        }
    }
}

/// A turning point: price, and the running sum of aggressive buys minus sells at that moment.
#[derive(Clone, Copy, Default)]
struct Point {
    price: f64,
    cvd: f64,
}

/// Zigzag over candle highs and lows.
#[derive(Default)]
struct Swings {
    rising: bool,
    /// Furthest point of the running swing, and the furthest price came back since then.
    peak: Point,
    back: Point,
    high: Option<Point>,
    low: Option<Point>,
}

impl Swings {
    fn update(&mut self, c: &CandleView, min_swing: f64) {
        let cvd = c.cvd.unwrap_or(0.0);
        let (high, low) = (Point { price: c.high, cvd }, Point { price: c.low, cvd });
        if self.peak.price == 0.0 {
            (self.rising, self.peak, self.back) = (true, high, low);
        }
        let (front, rear, sign) = if self.rising { (high, low, 1.0) } else { (low, high, -1.0) };
        if sign * (front.price - self.peak.price) >= 0.0 {
            (self.peak, self.back) = (front, rear);
        } else if sign * (self.back.price - rear.price) > 0.0 {
            self.back = rear;
        }
        if sign * (self.peak.price - rear.price) >= min_swing {
            let turned = Some(self.peak);
            if self.rising { self.high = turned } else { self.low = turned }
            (self.rising, self.peak, self.back) = (!self.rising, rear, front);
        }
    }

    /// Why a candle that turns up (or down) and closes at `close` is worth taking.
    fn reason(&self, up: bool, close: f64) -> Option<Reason> {
        // This swing's low for longs, its high for shorts, and the one before.
        let now = if self.rising == up { self.back } else { self.peak };
        let before = if up { self.low } else { self.high }?;
        let sign = if up { 1.0 } else { -1.0 };
        if sign * (now.price - before.price) >= 0.0 {
            (sign * (before.cvd - now.cvd) > 0.0).then_some(Reason::Divergence)
        } else {
            (sign * (close - before.price) > 0.0).then_some(Reason::Sweep)
        }
    }
}

/// The comeback that the trader's own short of 2021-12-04 was taken in: price sweeps the last
/// high or turns there with a CVD divergence, breaks the low before it, and comes back up for
/// about 66 % of that drop. Longs are the mirror image.
struct Retests {
    min_swing: f64,
    rising: bool,
    /// Furthest point of the running swing.
    peak: Point,
    /// The last four turning points. The running swing started at the last one.
    turns: [Point; 4],
}

impl Retests {
    fn new(min_swing: f64) -> Self {
        Self { min_swing, rising: true, peak: Point::default(), turns: Default::default() }
    }

    /// True when the tail of this candle is the end of such a comeback.
    fn update(&mut self, c: &CandleView) -> bool {
        let up = c.close > c.open;
        let cvd = c.cvd.unwrap_or(0.0);
        // A candle makes its tail first and then moves to its close.
        let (tail, end) = if up { (c.low, c.high) } else { (c.high, c.low) };
        self.follow(Point { price: tail, cvd }, !up);
        let found = self.comes_back(up, c.close);
        self.follow(Point { price: end, cvd }, up);
        found
    }

    fn follow(&mut self, point: Point, is_high: bool) {
        let sign = if self.rising { 1.0 } else { -1.0 };
        let ahead = sign * (point.price - self.peak.price);
        if is_high == self.rising {
            if ahead >= 0.0 {
                self.peak = point;
            }
        } else if -ahead >= self.min_swing {
            self.turns.rotate_left(1);
            self.turns[3] = self.peak;
            (self.rising, self.peak) = (is_high, point);
        }
    }

    fn comes_back(&self, up: bool, close: f64) -> bool {
        // For a short: the high before, the low in between, the last high, the low after it.
        let [before, between, last, after] = self.turns;
        if self.rising == up || before.price == 0.0 {
            return false;
        }
        let sign = if up { -1.0 } else { 1.0 };
        let turned = if sign * (last.price - before.price) > 0.0 {
            sign * (before.price - close) > 0.0
        } else {
            sign * (last.cvd - before.cvd) > 0.0
        };
        let comeback = (self.peak.price - after.price) / (last.price - after.price);
        turned && sign * (between.price - after.price) > 0.0 && COMEBACK.contains(&comeback)
    }
}

impl DynStrategy for CctrTrader {
    fn id(&self) -> &'static str { "cctr_trader" }
    fn trades_on_ticks(&self) -> bool { true }
    fn needs_catalog_levels(&self) -> bool { false }

    fn update(&mut self, c: &CandleView, _: &Context, _: &mut TraceLog) -> Option<Decision> {
        self.look_for_entry(c)
    }

    fn update_trade(&mut self, t: &TradeView, _: &Context, _: &mut TraceLog) -> Option<Decision> {
        self.levels.update(t.ts_ms, t.price, t.size);
        self.ranges = (
            self.range_5m.update(t.ts_ms, t.price, t.price),
            self.range_10m.update(t.ts_ms, t.price, t.price),
        );
        self.look_for_exit(t.price)
    }

    fn on_entry_filled(&mut self, price: f64) {
        if let Some(trade) = &mut self.trade {
            (trade.filled, trade.entry) = (true, price);
        }
    }

    fn on_entry_missed(&mut self) {
        self.trade.take_if(|trade| !trade.filled);
    }
}

inventory::submit! {
    StrategyFactory {
        id: "cctr_trader",
        ctor: |_: &Value, ctx: &StrategyInitContext|
            -> anyhow::Result<(Box<dyn DynStrategy>, Vec<Requirement>)>
        {
            let reversal = ctx.tr_tick_reversal
                .ok_or_else(|| anyhow::anyhow!("cctr_trader needs trend-reversal candles"))?;
            Ok((Box::new(CctrTrader::new(reversal)), Vec::new()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: i64 = 1_000;
    const HOUR: i64 = 3_600 * SECOND;

    fn candle(ts_ms: i64, [open, high, low, close]: [f64; 4], cvd: f64) -> CandleView {
        CandleView {
            ts_ms, open, high, low, close, volume: 1.0, cvd: Some(cvd),
            open_interest: None, obv: None, delta: None, buy_volume: None, sell_volume: None,
        }
    }

    /// Swing low at 960 with the CVD at -50, then back up to 990.
    fn swings() -> Swings {
        let mut swings = Swings::default();
        for (high, low, cvd) in [(1000.0, 990.0, 0.0), (980.0, 960.0, -50.0), (990.0, 970.0, -40.0)] {
            swings.update(&candle(0, [low, high, low, high], cvd), 26.0);
        }
        swings
    }

    #[test]
    fn tells_divergence_from_sweep() {
        let reason = |high: f64, low: f64, cvd: f64, close: f64| {
            let mut swings = swings();
            swings.update(&candle(0, [close, high, low, close], cvd), 26.0);
            swings.reason(true, close).map(Reason::text)
        };
        assert_eq!(reason(975.0, 965.0, -80.0, 970.0), Some("CVD divergence"));
        assert_eq!(reason(975.0, 965.0, -45.0, 970.0), None, "sellers pushed less, price held");
        assert_eq!(reason(975.0, 955.0, -80.0, 968.0), Some("sweep"));
        assert_eq!(reason(975.0, 955.0, -80.0, 958.0), None, "closed below the swept low");
    }

    #[test]
    fn divergence_for_shorts_is_mirrored() {
        let mut swings = Swings::default();
        for (high, low, cvd) in [(1000.0, 990.0, 50.0), (980.0, 960.0, 0.0), (995.0, 970.0, 80.0)] {
            swings.update(&candle(0, [low, high, low, high], cvd), 26.0);
        }
        assert!(swings.reason(false, 985.0) == Some(Reason::Divergence));
        assert!(swings.reason(true, 985.0).is_none());
    }

    /// Bybit's candles around the trader's own short of 2021-12-04, 15:41:52 UTC.
    const TRADERS_SHORT: [[f64; 4]; 18] = [
        [48_554.0, 48_562.5, 48_541.0, 48_541.0],
        [48_541.0, 48_554.0, 48_529.0, 48_554.0],
        [48_554.0, 48_576.0, 48_554.0, 48_576.0],
        [48_576.0, 48_582.5, 48_563.0, 48_563.0], // the high before
        [48_563.0, 48_576.0, 48_551.0, 48_576.0], // the low in between
        [48_576.0, 48_598.0, 48_575.0, 48_598.0],
        [48_598.0, 48_620.0, 48_593.0, 48_620.0],
        [48_620.0, 48_622.0, 48_607.0, 48_607.0], // sweeps it
        [48_607.0, 48_607.0, 48_585.0, 48_585.0],
        [48_585.0, 48_585.0, 48_563.0, 48_563.0],
        [48_563.0, 48_565.0, 48_541.0, 48_541.0],
        [48_541.0, 48_541.0, 48_519.0, 48_519.0],
        [48_431.0, 48_433.0, 48_409.0, 48_409.0],
        [48_409.0, 48_422.0, 48_395.5, 48_422.0], // far below the low in between
        [48_510.0, 48_532.0, 48_510.0, 48_532.0],
        [48_532.0, 48_538.5, 48_519.0, 48_519.0], // 63 % back
        [48_519.0, 48_532.0, 48_518.5, 48_532.0],
        [48_532.0, 48_544.0, 48_519.0, 48_519.0], // 66 % back: the trader's signal
    ];

    #[test]
    fn finds_the_retest_the_trader_sold() {
        // `cvd` from the last high on.
        let found = |candles: &[[f64; 4]], cvd: f64| -> Vec<usize> {
            let mut retests = Retests::new(26.0);
            (0..candles.len())
                .filter(|&i| retests.update(&candle(0, candles[i], if i < 5 { 0.0 } else { cvd })))
                .collect()
        };
        assert_eq!(found(&TRADERS_SHORT, 0.0), [15, 17]);

        // The same upside down is a long.
        let mirrored = TRADERS_SHORT.map(|[open, high, low, close]| {
            [97_000.0 - open, 97_000.0 - low, 97_000.0 - high, 97_000.0 - close]
        });
        assert_eq!(found(&mirrored, 0.0), [15, 17]);

        // A high at 48,580 sweeps nothing. It needs a divergence: more buying than at the one before.
        let mut lower_high = TRADERS_SHORT;
        for candle in &mut lower_high[5..] {
            *candle = candle.map(|price| price.min(48_580.0));
        }
        assert!(found(&lower_high, 0.0).is_empty());
        assert_eq!(found(&lower_high, 100.0), [15]);
    }

    fn short_trade() -> CctrTrader {
        let mut strategy = CctrTrader::new(13.0);
        strategy.trade = Some(Trade {
            is_long: false, filled: false, half_off: false, entry: 48_519.0, stop: 48_549.0,
            target_1: 180.0, target_2: 240.0, label: "pdHigh | sweep".into(),
        });
        strategy
    }

    fn exits(strategy: &mut CctrTrader, prices: &[f64]) -> Vec<(f64, Option<f64>, String)> {
        let exits = prices.iter().filter_map(|&price| strategy.look_for_exit(price));
        exits.map(|exit| (exit.entry, exit.exit_size_pct, exit.label.unwrap())).collect()
    }

    #[test]
    fn takes_half_and_moves_the_stop_to_the_entry() {
        let mut strategy = short_trade();
        strategy.on_entry_filled(48_510.0);
        assert_eq!(
            exits(&mut strategy, &[48_548.5, 48_331.0, 48_330.0, 48_400.0, 48_509.5, 48_510.0, 48_600.0]),
            [
                (48_330.0, Some(0.5), "TP1 | pdHigh | sweep".into()),
                (48_510.0, Some(1.0), "SL at entry | pdHigh | sweep".into()),
            ]
        );
        let mut strategy = short_trade();
        strategy.on_entry_filled(48_510.0);
        let both_targets = exits(&mut strategy, &[48_330.0, 48_270.0, 48_000.0]);
        assert_eq!(both_targets[1], (48_270.0, Some(1.0), "TP2 | pdHigh | sweep".into()));
        assert_eq!(both_targets.len(), 2);
    }

    #[test]
    fn a_trade_starts_when_its_order_is_filled() {
        let mut strategy = short_trade();
        assert!(exits(&mut strategy, &[48_600.0, 48_000.0]).is_empty());
        strategy.on_entry_missed();
        assert!(strategy.trade.is_none());

        let mut strategy = short_trade();
        strategy.on_entry_filled(48_510.0);
        strategy.on_entry_missed(); // the rest of a partly filled order
        assert_eq!(exits(&mut strategy, &[48_549.0]).len(), 1);
    }

    /// Yesterday: low at 49,000, volume and close at 50,000. Today: volume at 49,300, then a 5-minute
    /// range of $50 and a swing low at 49,006.
    fn at_yesterdays_low() -> (CctrTrader, i64) {
        let mut strategy = CctrTrader::new(13.0);
        let mut trade = |ts_ms: i64, price: f64, size: f64| {
            strategy.levels.update(ts_ms, price, size);
            strategy.ranges = (
                strategy.range_5m.update(ts_ms, price, price),
                strategy.range_10m.update(ts_ms, price, price),
            );
        };
        for half_hour in 0..48 {
            trade(half_hour * HOUR / 2, 49_000.0, 1.0);
            trade(half_hour * HOUR / 2 + SECOND, 50_000.0, 100.0);
        }
        for step in 0..120 {
            trade(24 * HOUR + step * 300 * SECOND, 49_300.0, 100.0);
            trade(24 * HOUR + (step * 300 + 1) * SECOND, 49_250.0, 1.0);
        }
        let now = 34 * HOUR;
        for (i, (high, low, cvd)) in
            [(49_060.0, 49_050.0, 0.0), (49_040.0, 49_006.0, -50.0), (49_040.0, 49_020.0, -40.0)].into_iter().enumerate()
        {
            let ts = now + i as i64 * 10 * SECOND;
            assert!(strategy.look_for_entry(&candle(ts, [low, high, low, high], cvd)).is_none());
        }
        (strategy, now + 30 * SECOND)
    }

    #[test]
    fn buys_a_divergence_at_yesterdays_low() {
        let (mut strategy, now) = at_yesterdays_low();
        // Down candle to 49,016, then up with a tail of $8 on a body of $13.
        assert!(strategy.look_for_entry(&candle(now, [49_038.0, 49_038.0, 49_016.0, 49_016.0], -70.0)).is_none());
        let signal = candle(now + 10 * SECOND, [49_016.0, 49_029.0, 49_008.0, 49_029.0], -90.0);
        let entry = strategy.look_for_entry(&signal).expect("a signal");
        assert!(matches!(entry.side, Side::LongEnter));
        assert_eq!(entry.label.as_deref(), Some("pdLow | CVD divergence"));
        assert_eq!(entry.entry, 49_029.0);
        assert!((entry.stop_loss.unwrap() - (49_008.0 - 4.9029)).abs() < 1e-9);
        assert_eq!(entry.take_profit, Some(49_029.0 + 50.0));
        assert!(strategy.look_for_entry(&signal).is_none(), "one trade at a time");
    }

    #[test]
    fn leaves_candles_without_tail_or_level_alone() {
        for candle_up in [
            [49_016.0, 49_029.0, 49_011.0, 49_029.0], // tail of $5 on a body of $13
            [49_116.0, 49_129.0, 49_108.0, 49_129.0], // no level near 49,100
        ] {
            let (mut strategy, now) = at_yesterdays_low();
            strategy.look_for_entry(&candle(now, [49_038.0, 49_038.0, 49_016.0, 49_016.0], -70.0));
            assert!(strategy.look_for_entry(&candle(now + 10 * SECOND, candle_up, -90.0)).is_none());
        }
    }
}
