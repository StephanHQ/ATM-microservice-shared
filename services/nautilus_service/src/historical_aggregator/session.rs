use chrono::{DateTime, Duration, NaiveDate, NaiveTime, TimeZone, Utc};

/// Session type that defines the UTC open/close window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionKind {
    Daily,
    FourHour,
    Rth,
    Globex,
}

impl SessionKind {
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_uppercase().as_str() {
            "DAILY" => Some(Self::Daily),
            "4H" | "FOURHOUR" => Some(Self::FourHour),
            "RTH" => Some(Self::Rth),
            "GLOBEX" => Some(Self::Globex),
            _ => None,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Daily => "DAILY",
            Self::FourHour => "4H",
            Self::Rth => "RTH",
            Self::Globex => "GLOBEX",
        }
    }

    /// Returns all session windows whose open time falls on `date`.
    pub fn windows_for_date(&self, date: NaiveDate) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
        match self {
            Self::Daily => {
                let start = Utc.from_utc_datetime(&date.and_time(NaiveTime::from_hms_opt(0, 0, 0).unwrap()));
                let end = start + Duration::days(1);
                vec![(start, end)]
            }
            Self::FourHour => (0..6)
                .map(|i| {
                    let h = i * 4;
                    let start = Utc.from_utc_datetime(
                        &date.and_time(NaiveTime::from_hms_opt(h, 0, 0).unwrap()),
                    );
                    let end = start + Duration::hours(4);
                    (start, end)
                })
                .collect(),
            Self::Rth => {
                let start = Utc.from_utc_datetime(
                    &date.and_time(NaiveTime::from_hms_opt(13, 30, 0).unwrap()),
                );
                let end = Utc.from_utc_datetime(
                    &date.and_time(NaiveTime::from_hms_opt(20, 0, 0).unwrap()),
                );
                vec![(start, end)]
            }
            // GLOBEX: opens 22:00 UTC on date, closes 21:15 UTC next day
            Self::Globex => {
                let start = Utc.from_utc_datetime(
                    &date.and_time(NaiveTime::from_hms_opt(22, 0, 0).unwrap()),
                );
                let end = Utc.from_utc_datetime(
                    &(date + Duration::days(1)).and_time(NaiveTime::from_hms_opt(21, 15, 0).unwrap()),
                );
                vec![(start, end)]
            }
        }
    }
}

pub fn dt_to_nanos(dt: DateTime<Utc>) -> u64 {
    dt.timestamp_nanos_opt().unwrap_or(0) as u64
}
