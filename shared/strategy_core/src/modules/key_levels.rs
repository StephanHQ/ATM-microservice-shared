// shared/strategy_core/src/modules/key_levels.rs
//
// The price levels the CCTR trader marks on the chart, worked out from the trades alone:
//
//   - open of the day, week and month; high, low and middle (EQ) of the one before
//   - value area and point of control (POC, the price with the most volume) of the day before
//   - POCs of the last 60 days and of their three sessions, until price trades there again
//   - VWAP of the day
//   - single prints: price ranges that only one half hour of a day traded through
//
// Days are UTC days and weeks start on Monday, as on Bybit's own chart. Feed every trade in
// time order and start at midnight: the first week and month count from their start only.

use std::collections::{HashMap, VecDeque};

use chrono::{DateTime, Datelike, NaiveDate, Weekday};

const MINUTE: i64 = 60_000;
const HALF_HOUR: i64 = 30 * MINUTE;
const DAY: i64 = 48 * HALF_HOUR;
/// End of the Asian, European and American session in minutes after midnight.
const SESSION_ENDS: [i64; 3] = [8 * 60, 13 * 60 + 30, 21 * 60];
/// A POC stays a level for this long after price came back to it, because the reaction to
/// watch for comes right after the touch.
const POC_AFTER_TOUCH: i64 = 15 * MINUTE;
const POC_DAYS: i64 = 60;
const SINGLE_PRINT_DAYS: usize = 5;
/// Smallest height of a single print, as a share of price ($30 at $50,000).
const SINGLE_PRINT_HEIGHT: f64 = 0.0006;
/// The VWAP means little in the first minutes of a day.
const VWAP_FROM: i64 = 30 * MINUTE;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KeyLevel {
    pub name: &'static str,
    pub price: f64,
}

/// A day, week or month in progress, and what it took over from the one before.
#[derive(Default)]
struct Period {
    key: i64,
    /// Seen from its first trade on, so its high and low are complete.
    whole: bool,
    high: f64,
    low: f64,
    /// Last price before this period, which is where Bybit's candles open.
    open: Option<f64>,
    /// High and low of the period before.
    before: Option<(f64, f64)>,
}

impl Period {
    fn start(&mut self, key: i64, first_day: bool, price: f64) {
        *self = Self { key, whole: first_day, high: price, low: price, open: None, before: None };
    }

    /// `last` is the price of the trade before this one.
    fn update(&mut self, key: i64, price: f64, last: f64) {
        if key != self.key {
            self.before = self.whole.then_some((self.high, self.low));
            self.open = Some(last);
            (self.key, self.whole, self.high, self.low) = (key, true, price, price);
        }
        self.high = self.high.max(price);
        self.low = self.low.min(price);
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ValueArea {
    high: f64,
    poc: f64,
    low: f64,
}

struct Poc {
    price: f64,
    born: i64,
    touched: Option<i64>,
}

#[derive(Default)]
pub struct KeyLevels {
    /// Price of the last trade; None before the first one.
    last: Option<f64>,
    now: i64,
    day: i64,
    week: i64,
    month: i64,
    daily: Period,
    weekly: Period,
    monthly: Period,

    /// Height of one row of the volume profile, fixed for the day.
    row: f64,
    session: usize,
    session_volume: HashMap<i64, f64>,
    day_volume: HashMap<i64, f64>,
    value_area: Option<ValueArea>,
    pocs: Vec<Poc>,
    /// Nearest untouched POC below and above the price. Nothing to check in between.
    free: (f64, f64),

    turnover: f64,
    traded: f64,

    half_hour: i64,
    /// High and low of the running half hour, of today's finished ones, and of the days before.
    bar: (f64, f64),
    bars: Vec<(f64, f64)>,
    past_days: VecDeque<Vec<(f64, f64)>>,
    single_prints: Vec<(f64, f64)>,
}

impl KeyLevels {
    pub fn update(&mut self, ts_ms: i64, price: f64, size: f64) {
        self.now = ts_ms;
        let Some(last) = self.last else {
            self.start(price);
            self.add(price, size);
            return;
        };
        if ts_ms.div_euclid(HALF_HOUR) != self.half_hour {
            self.bars.push(self.bar);
            self.bar = (price, price);
            self.half_hour = ts_ms.div_euclid(HALF_HOUR);
            let day = ts_ms.div_euclid(DAY);
            if (day, session(ts_ms)) != (self.day, self.session) {
                self.close_session();
                self.session = session(ts_ms);
            }
            if day != self.day {
                self.close_day(price);
                self.set_day(day);
            }
            self.find_single_prints(price);
            self.find_free_range(last); // not `price`: this trade may have crossed a POC
        }

        self.daily.update(self.day, price, last);
        self.weekly.update(self.week, price, last);
        self.monthly.update(self.month, price, last);
        if price <= self.free.0 || price >= self.free.1 {
            let (low, high) = (price.min(last), price.max(last));
            for poc in &mut self.pocs {
                if poc.touched.is_none() && (low..=high).contains(&poc.price) {
                    poc.touched = Some(ts_ms);
                }
            }
            self.find_free_range(price);
        }
        self.add(price, size);
    }

    /// Every level from `low` to `high`, both included.
    pub fn between(&self, low: f64, high: f64) -> Vec<KeyLevel> {
        let mut levels = Vec::new();
        let mut add = |name, price: f64| {
            if (low..=high).contains(&price) {
                levels.push(KeyLevel { name, price });
            }
        };
        for (period, [open, top, middle, bottom]) in [
            (&self.monthly, ["mOpen", "pmHigh", "pmEQ", "pmLow"]),
            (&self.weekly, ["wOpen", "pwHigh", "pwEQ", "pwLow"]),
            (&self.daily, ["dOpen", "pdHigh", "pdEQ", "pdLow"]),
        ] {
            if let Some(price) = period.open {
                add(open, price);
            }
            if let Some((h, l)) = period.before {
                add(top, h);
                add(middle, (h + l) / 2.0);
                add(bottom, l);
            }
        }
        if let Some(area) = self.value_area {
            add("pdVAH", area.high);
            add("pdPOC", area.poc);
            add("pdVAL", area.low);
        }
        for poc in &self.pocs {
            if poc.touched.is_none_or(|touched| self.now - touched <= POC_AFTER_TOUCH) {
                add("nPOC", poc.price);
            }
        }
        if self.now.rem_euclid(DAY) >= VWAP_FROM && self.traded > 0.0 {
            add("VWAP", self.turnover / self.traded);
        }
        for &(bottom, top) in &self.single_prints {
            add("SP", bottom);
            add("SP", top);
        }
        levels
    }

    fn start(&mut self, price: f64) {
        let date = self.set_day(self.now.div_euclid(DAY));
        self.daily.start(self.day, true, price);
        self.weekly.start(self.week, date.weekday() == Weekday::Mon, price);
        self.monthly.start(self.month, date.day() == 1, price);
        self.half_hour = self.now.div_euclid(HALF_HOUR);
        self.session = session(self.now);
        self.row = row_height(price);
        self.bar = (price, price);
        self.free = (f64::NEG_INFINITY, f64::INFINITY);
    }

    fn set_day(&mut self, day: i64) -> NaiveDate {
        let date = DateTime::from_timestamp(day * DAY / 1000, 0).expect("valid day").date_naive();
        self.day = day;
        self.week = (day + 3).div_euclid(7); // day 0 was a Thursday
        self.month = i64::from(date.year()) * 12 + i64::from(date.month0());
        date
    }

    fn add(&mut self, price: f64, size: f64) {
        self.last = Some(price);
        self.bar = (self.bar.0.max(price), self.bar.1.min(price));
        self.turnover += price * size;
        self.traded += size;
        *self.session_volume.entry((price / self.row).floor() as i64).or_default() += size;
    }

    fn close_session(&mut self) {
        // The hours after the American session belong to no session, only to the day.
        if let Some(&end) = SESSION_ENDS.get(self.session) {
            self.add_poc(self.day * DAY + end * MINUTE, value_area(&self.session_volume, self.row));
        }
        for (row, volume) in self.session_volume.drain() {
            *self.day_volume.entry(row).or_default() += volume;
        }
    }

    fn close_day(&mut self, price: f64) {
        self.value_area = value_area(&self.day_volume, self.row);
        self.add_poc((self.day + 1) * DAY, self.value_area);
        let now = self.now;
        self.pocs.retain(|poc| {
            now - poc.born <= POC_DAYS * DAY
                && poc.touched.is_none_or(|touched| now - touched <= POC_AFTER_TOUCH)
        });
        self.day_volume.clear();
        self.row = row_height(price);
        (self.turnover, self.traded) = (0.0, 0.0);

        self.past_days.push_back(std::mem::take(&mut self.bars));
        if self.past_days.len() > SINGLE_PRINT_DAYS {
            self.past_days.pop_front();
        }
    }

    fn add_poc(&mut self, born: i64, area: Option<ValueArea>) {
        if let Some(area) = area {
            self.pocs.push(Poc { price: area.poc, born, touched: None });
        }
    }

    fn find_free_range(&mut self, price: f64) {
        let untouched = || self.pocs.iter().filter(|poc| poc.touched.is_none()).map(|poc| poc.price);
        let below = untouched().filter(|&poc| poc <= price).fold(f64::NEG_INFINITY, f64::max);
        let above = untouched().filter(|&poc| poc > price).fold(f64::INFINITY, f64::min);
        self.free = (below, above);
    }

    fn find_single_prints(&mut self, price: f64) {
        let mut zones = Vec::new();
        for day in self.past_days.iter().chain([&self.bars]) {
            for &bar in day {
                zones = without(zones, bar);
            }
            zones.extend(traded_once(day));
        }
        zones.retain(|(bottom, top)| top - bottom >= SINGLE_PRINT_HEIGHT * price);
        self.single_prints = zones;
    }
}

/// 0 to 2 for the three sessions, 3 for the hours after them.
fn session(ts_ms: i64) -> usize {
    let minute = ts_ms.rem_euclid(DAY) / MINUTE;
    SESSION_ENDS.iter().filter(|&&end| minute >= end).count()
}

fn row_height(price: f64) -> f64 {
    if price >= 20_000.0 { 10.0 } else { 2.0 }
}

/// The price rows around the POC that hold 70 % of the volume. Like the usual market profile,
/// it grows two rows at a time, towards the side with more volume.
fn value_area(volume: &HashMap<i64, f64>, row: f64) -> Option<ValueArea> {
    let first = *volume.keys().min()?;
    let last = *volume.keys().max()?;
    let rows: Vec<f64> = (first..=last).map(|r| volume.get(&r).copied().unwrap_or(0.0)).collect();
    let end = rows.len() - 1;

    let poc = (0..=end).rev().max_by(|&a, &b| rows[a].total_cmp(&rows[b]))?;
    let (mut low, mut high, mut inside) = (poc, poc, rows[poc]);
    let wanted = 0.7 * rows.iter().sum::<f64>();
    while inside < wanted && (low > 0 || high < end) {
        let above = &rows[(high + 1).min(end + 1)..(high + 3).min(end + 1)];
        let below = &rows[low.saturating_sub(2)..low];
        if below.is_empty() || (!above.is_empty() && above.iter().sum::<f64>() >= below.iter().sum()) {
            high += above.len();
            inside += above.iter().sum::<f64>();
        } else {
            low -= below.len();
            inside += below.iter().sum::<f64>();
        }
    }
    let price = |r: usize| (first + r as i64) as f64 * row;
    Some(ValueArea { high: price(high + 1), poc: price(poc) + row / 2.0, low: price(low) })
}

/// Price ranges that exactly one of the bars (high, low) traded through, as (bottom, top).
fn traded_once(bars: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut zones: Vec<(f64, f64)> = Vec::new();
    if bars.len() < 3 {
        return zones;
    }
    let mut edges: Vec<f64> = bars.iter().flat_map(|&(high, low)| [high, low]).collect();
    edges.sort_by(f64::total_cmp);
    edges.dedup();
    for edge in edges.windows(2) {
        let middle = (edge[0] + edge[1]) / 2.0;
        if bars.iter().filter(|(high, low)| (*low..=*high).contains(&middle)).count() != 1 {
            continue;
        }
        match zones.last_mut() {
            Some(zone) if zone.1 == edge[0] => zone.1 = edge[1],
            _ => zones.push((edge[0], edge[1])),
        }
    }
    zones
}

/// What is left of the zones after a bar traded through them.
fn without(zones: Vec<(f64, f64)>, (high, low): (f64, f64)) -> Vec<(f64, f64)> {
    let mut left = Vec::with_capacity(zones.len());
    for (bottom, top) in zones {
        if high <= bottom || low >= top {
            left.push((bottom, top));
            continue;
        }
        if low > bottom {
            left.push((bottom, low));
        }
        if high < top {
            left.push((high, top));
        }
    }
    left
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(time: &str) -> i64 {
        let time = chrono::NaiveDateTime::parse_from_str(time, "%Y-%m-%d %H:%M").unwrap();
        time.and_utc().timestamp_millis()
    }

    fn levels(trades: &[(&str, f64, f64)]) -> KeyLevels {
        let mut levels = KeyLevels::default();
        for &(time, price, size) in trades {
            levels.update(at(time), price, size);
        }
        levels
    }

    fn price_of(levels: &KeyLevels, name: &str) -> Vec<f64> {
        let all = levels.between(0.0, f64::MAX);
        all.iter().filter(|level| level.name == name).map(|level| level.price).collect()
    }

    #[test]
    fn takes_opens_and_ranges_from_the_period_before() {
        // Thursday 30 September to Monday 4 October 2021.
        let levels = levels(&[
            ("2021-09-30 00:00", 43_000.0, 1.0),
            ("2021-09-30 12:00", 44_000.0, 1.0),
            ("2021-10-01 00:00", 43_800.0, 1.0),
            ("2021-10-03 10:00", 49_000.0, 1.0),
            ("2021-10-03 12:00", 47_000.0, 1.0),
            ("2021-10-03 23:59", 48_200.0, 1.0),
            ("2021-10-04 00:00", 48_300.0, 1.0),
        ]);
        assert_eq!(price_of(&levels, "dOpen"), [48_200.0]);
        assert_eq!(price_of(&levels, "pdHigh"), [49_000.0]);
        assert_eq!(price_of(&levels, "pdEQ"), [48_000.0]);
        assert_eq!(price_of(&levels, "pdLow"), [47_000.0]);
        assert_eq!(price_of(&levels, "wOpen"), [48_200.0]);
        assert_eq!(price_of(&levels, "mOpen"), [44_000.0]);
        // The run started in the middle of both, so their highs and lows are not known.
        assert!(price_of(&levels, "pwHigh").is_empty());
        assert!(price_of(&levels, "pmLow").is_empty());
        assert_eq!(levels.between(48_900.0, 49_000.0), [KeyLevel { name: "pdHigh", price: 49_000.0 }]);
    }

    #[test]
    fn value_area_holds_70_percent_of_the_volume() {
        // Rows of $10: 5, 10, 40, 20, 15, 10 -> from the POC up two rows (75 of 100).
        let volume = HashMap::from([(0, 5.0), (1, 10.0), (2, 40.0), (3, 20.0), (4, 15.0), (5, 10.0)]);
        let area = value_area(&volume, 10.0);
        assert_eq!(area, Some(ValueArea { high: 50.0, poc: 25.0, low: 20.0 }));
        assert_eq!(value_area(&HashMap::new(), 10.0), None);
        // With nothing above the POC it can only grow down.
        let volume = HashMap::from([(7, 30.0), (8, 30.0), (9, 40.0)]);
        assert_eq!(value_area(&volume, 2.0), Some(ValueArea { high: 20.0, poc: 19.0, low: 14.0 }));
    }

    #[test]
    fn a_poc_counts_until_shortly_after_price_came_back() {
        let mut levels = levels(&[
            ("2021-12-01 01:00", 50_001.0, 9.0), // POC of the Asian session: 50,005
            ("2021-12-01 02:00", 50_101.0, 1.0),
            ("2021-12-01 08:00", 50_201.0, 1.0),
        ]);
        assert_eq!(price_of(&levels, "nPOC"), [50_005.0]);
        levels.update(at("2021-12-01 09:00"), 49_990.0, 1.0);
        levels.update(at("2021-12-01 09:15"), 49_990.0, 1.0);
        assert_eq!(price_of(&levels, "nPOC"), [50_005.0]);
        levels.update(at("2021-12-01 09:16"), 50_010.0, 1.0);
        assert!(price_of(&levels, "nPOC").is_empty());
    }

    #[test]
    fn single_prints_are_what_one_half_hour_traded_through_alone() {
        let bars = [(100.0, 90.0), (140.0, 95.0), (150.0, 130.0), (145.0, 135.0)];
        assert_eq!(traded_once(&bars), [(90.0, 95.0), (100.0, 130.0), (145.0, 150.0)]);
        assert!(traded_once(&bars[..2]).is_empty());

        let zone = vec![(100.0, 130.0)];
        assert_eq!(without(zone.clone(), (120.0, 110.0)), [(100.0, 110.0), (120.0, 130.0)]);
        assert_eq!(without(zone.clone(), (200.0, 120.0)), [(100.0, 120.0)]);
        assert!(without(zone.clone(), (200.0, 50.0)).is_empty());
        assert_eq!(without(zone.clone(), (100.0, 50.0)), zone);
    }

    #[test]
    fn single_prints_of_earlier_days_shrink_when_price_returns() {
        let mut levels = levels(&[
            ("2021-12-01 00:00", 50_000.0, 1.0),
            ("2021-12-01 00:30", 50_000.0, 1.0),
            ("2021-12-01 00:40", 50_200.0, 1.0),
            ("2021-12-01 01:00", 50_200.0, 1.0),
            ("2021-12-01 01:30", 50_200.0, 1.0),
        ]);
        assert_eq!(price_of(&levels, "SP"), [50_000.0, 50_200.0]);
        levels.update(at("2021-12-02 00:00"), 50_200.0, 1.0);
        levels.update(at("2021-12-02 00:10"), 50_150.0, 1.0);
        assert_eq!(price_of(&levels, "SP"), [50_000.0, 50_200.0]); // the half hour still runs
        levels.update(at("2021-12-02 00:30"), 50_150.0, 1.0);
        assert_eq!(price_of(&levels, "SP"), [50_000.0, 50_150.0]);
    }
}
