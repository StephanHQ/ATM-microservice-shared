//! Open interest for the strategy wrappers.

use historical_events::OpenInterestEvent;
use nautilus_model::identifiers::InstrumentId;

/// Bybit records open interest every 5 minutes. Anything older than this means the data
/// has a hole, and an old value must not pass as the current one.
const MAX_AGE_NS: u64 = 15 * 60 * 1_000_000_000;

/// The newest open interest reading of one instrument.
///
/// Stays empty in live mode: the Bybit adapter only passes open interest on for options.
pub struct LatestOpenInterest {
    iid: InstrumentId,
    /// Time (ns) and value.
    reading: Option<(u64, f64)>,
}

impl LatestOpenInterest {
    pub fn new(iid: InstrumentId) -> Self {
        Self { iid, reading: None }
    }

    pub fn update(&mut self, event: &OpenInterestEvent) {
        if event.instrument_id == self.iid {
            self.reading = Some((event.ts_event.as_u64(), event.open_interest));
        }
    }

    /// Open interest as known at `ts_ns`, or None when there is no recent reading.
    pub fn at(&self, ts_ns: u64) -> Option<f64> {
        let (reading_ts, open_interest) = self.reading?;
        let age = ts_ns.checked_sub(reading_ts)?;
        (age <= MAX_AGE_NS).then_some(open_interest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: u64 = 60 * 1_000_000_000;

    fn event(instrument: &str, ts: u64, open_interest: f64) -> OpenInterestEvent {
        OpenInterestEvent {
            instrument_id: InstrumentId::from(instrument),
            open_interest,
            ts_event: ts.into(),
            ts_init: ts.into(),
        }
    }

    #[test]
    fn gives_the_newest_reading_until_it_is_too_old() {
        let mut latest = LatestOpenInterest::new(InstrumentId::from("BTCUSD-INVERSE.BYBIT"));
        assert_eq!(latest.at(10 * MINUTE), None);

        latest.update(&event("BTCUSD-INVERSE.BYBIT", 10 * MINUTE, 500.0));
        assert_eq!(latest.at(10 * MINUTE), Some(500.0));
        assert_eq!(latest.at(25 * MINUTE), Some(500.0));
        assert_eq!(latest.at(25 * MINUTE + 1), None);

        latest.update(&event("BTCUSD-INVERSE.BYBIT", 30 * MINUTE, 600.0));
        assert_eq!(latest.at(31 * MINUTE), Some(600.0));
    }

    #[test]
    fn never_gives_a_reading_from_the_future_or_another_instrument() {
        let mut latest = LatestOpenInterest::new(InstrumentId::from("BTCUSD-INVERSE.BYBIT"));
        latest.update(&event("ETHUSD-INVERSE.BYBIT", 10 * MINUTE, 500.0));
        assert_eq!(latest.at(10 * MINUTE), None);

        latest.update(&event("BTCUSD-INVERSE.BYBIT", 10 * MINUTE, 500.0));
        assert_eq!(latest.at(10 * MINUTE - 1), None);
    }
}
