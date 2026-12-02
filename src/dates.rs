//! Calendar days are in the machine's local time zone, so "today", an API
//! timestamp's day and a day's start all agree with the user's own calendar.
//! The API itself speaks UTC timestamps.

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};

pub fn today() -> Date {
    ZonedDateTime::now().date()
}

/// The local calendar day of an API timestamp.
pub fn local_date(timestamp: &str) -> Option<Date> {
    date_in(timestamp, TimeZone::system())
}

/// Local midnight of `day`, as the API's RFC 3339 timestamp form.
pub fn start_of(day: Date) -> String {
    start_in(day, TimeZone::system())
}

fn date_in(timestamp: &str, tz: TimeZone) -> Option<Date> {
    let ts: Timestamp = timestamp.parse().ok()?;
    Some(ts.to_zoned_datetime(tz).date())
}

fn start_in(day: Date, tz: TimeZone) -> String {
    day.to_zoned_datetime(tz)
        .expect("calendar day within jiff's range")
        .timestamp()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    fn zone() -> TimeZone {
        TimeZone::get("America/Santiago").unwrap()
    }

    #[test]
    fn date_round_trips_as_ymd() {
        let d = date(2026, 8, 26);
        assert_eq!(serde_json::to_string(&d).unwrap(), r#""2026-08-26""#);
    }

    #[test]
    fn evening_utc_timestamps_land_on_the_local_day() {
        // 01:30 UTC on the 27th is still the evening of the 26th in Santiago.
        assert_eq!(
            date_in("2026-08-27T01:30:00Z", zone()),
            Some(date(2026, 8, 26))
        );
        assert_eq!(
            date_in("2026-08-26T14:03:11.120Z", zone()),
            Some(date(2026, 8, 26))
        );
        assert_eq!(date_in("2026-08-26", zone()), None);
    }

    #[test]
    fn a_day_starts_at_local_midnight() {
        assert_eq!(
            start_in(date(2026, 8, 26), zone()),
            "2026-08-26T04:00:00Z"
        );
        assert_eq!(
            start_in(date(2026, 12, 1), zone()),
            "2026-12-01T03:00:00Z"
        );
    }
}
