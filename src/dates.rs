//! Calendar days are UTC dates: the API's timestamps are UTC, and maestro
//! compares "today" against their date part.

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::Timestamp;

pub fn today() -> Date {
    Timestamp::now().to_zoned_datetime(TimeZone::UTC).date()
}

/// The UTC calendar day of an API timestamp.
pub fn utc_date(timestamp: &str) -> Option<Date> {
    let ts: Timestamp = timestamp.parse().ok()?;
    Some(ts.to_zoned_datetime(TimeZone::UTC).date())
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    #[test]
    fn date_round_trips_as_ymd() {
        let d = date(2026, 8, 26);
        assert_eq!(serde_json::to_string(&d).unwrap(), r#""2026-08-26""#);
        assert_eq!(utc_date("2026-08-26T14:03:11.120Z"), Some(d));
        assert_eq!(
            utc_date("2026-08-26T23:30:00-05:00"),
            Some(date(2026, 8, 27))
        );
        assert_eq!(utc_date("2026-08-26"), None);
    }
}
