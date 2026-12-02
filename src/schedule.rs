//! Pay schedule: when paychecks land. Cadence is *declared* (discovered once,
//! saved), never hardcoded; a `PaySchedule` enumerates real paydays in any range
//! so downstream counts actual paydays. Weekend paydays shift EARLIER to the
//! preceding Friday (paychecks never arrive later). Pure date math.

use jiff::ToSpan;
use jiff::civil::{Date, Weekday};
use serde::{Deserialize, Serialize};

/// `day` of `month`'s month, clamped to its length (so `31` works in every
/// month). `-1` means the last day. The one clamp used by all due-day/payday math.
pub fn day_in_month(month: Date, day: i32) -> Date {
    let last = month.last_of_month();
    if day < 0 || day >= i32::from(last.day()) {
        last
    } else {
        month.first_of_month() + (day - 1).days()
    }
}

/// Next occurrence of `due_day` on or after `today`.
pub fn next_due(due_day: u32, today: Date) -> Date {
    let this = day_in_month(today, due_day as i32);
    if this >= today {
        this
    } else {
        day_in_month(today.first_of_month() + 1.month(), due_day as i32)
    }
}

/// Most recent occurrence of `due_day` on or before `today`.
pub fn most_recent_due(due_day: u32, today: Date) -> Date {
    let this = day_in_month(today, due_day as i32);
    if this <= today {
        this
    } else {
        day_in_month(today.first_of_month() - 1.month(), due_day as i32)
    }
}

/// Shift a weekend date back to the preceding Friday.
fn shift_for_weekend(d: Date) -> Date {
    match d.weekday() {
        Weekday::Saturday => d - 1.day(),
        Weekday::Sunday => d - 2.days(),
        _ => d,
    }
}

/// How paychecks recur. Discovered from income history and saved; the engine
/// reads it back rather than assuming a cadence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PaySchedule {
    /// Fixed days of each month, e.g. `[15, -1]` for the 15th and last day.
    SemiMonthly { days: Vec<i32> },
    /// One fixed day of each month (`-1` = last day).
    Monthly { day: i32 },
    /// Every 14 days from an anchor payday.
    Biweekly { anchor: Date },
    /// Every 7 days from an anchor payday (the anchor fixes the weekday).
    Weekly { anchor: Date },
    /// No detectable cadence — cannot be scheduled against.
    Irregular,
}

impl Default for PaySchedule {
    fn default() -> Self {
        PaySchedule::SemiMonthly { days: vec![15, -1] }
    }
}

impl PaySchedule {
    /// Every payday in the inclusive range `[from, to]`, weekend-shifted to
    /// Friday, ascending. `Irregular` yields none.
    pub fn paydays_in(&self, from: Date, to: Date) -> Vec<Date> {
        if to < from {
            return Vec::new();
        }
        let mut out = Vec::new();
        match self {
            PaySchedule::SemiMonthly { days } => monthly(days, from, to, &mut out),
            PaySchedule::Monthly { day } => monthly(&[*day], from, to, &mut out),
            PaySchedule::Biweekly { anchor } => every(*anchor, 14, from, to, &mut out),
            PaySchedule::Weekly { anchor } => every(*anchor, 7, from, to, &mut out),
            PaySchedule::Irregular => {}
        }
        out.sort();
        out
    }

    /// The `n` most recent paydays strictly before `before`, newest first.
    pub fn paydays_before(&self, before: Date, n: usize) -> Vec<Date> {
        // 400 days back covers `n` for any cadence down to weekly.
        let from = before - 400.days();
        let mut found: Vec<Date> = self
            .paydays_in(from, before)
            .into_iter()
            .filter(|d| *d < before)
            .collect();
        found.sort_by(|a, b| b.cmp(a));
        found.truncate(n);
        found
    }

    /// Count scheduled paydays in the inclusive range `[from, to]`.
    pub fn paydays_through(&self, from: Date, to: Date) -> u32 {
        self.paydays_in(from, to).len() as u32
    }
}

/// Paydays on fixed days of each month, kept when the shifted date is in `[from, to]`.
fn monthly(days: &[i32], from: Date, to: Date, out: &mut Vec<Date>) {
    let mut month = from.first_of_month();
    while month <= to {
        for &day in days {
            let pd = shift_for_weekend(day_in_month(month, day));
            if pd >= from && pd <= to {
                out.push(pd);
            }
        }
        month += 1.month();
    }
}

/// Paydays every `step` days from `anchor` whose nominal date is in `[from, to]`.
fn every(anchor: Date, step: i32, from: Date, to: Date, out: &mut Vec<Date>) {
    let back = (from - anchor).get_days().div_euclid(step) * step;
    let mut pd = anchor + back.days();
    if pd < from {
        pd += step.days();
    }
    while pd <= to {
        out.push(shift_for_weekend(pd));
        pd += step.days();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use jiff::civil::date as d;

    fn semi() -> PaySchedule {
        PaySchedule::SemiMonthly { days: vec![15, -1] }
    }

    #[test]
    fn day_in_month_clamps_to_month_length() {
        assert_eq!(day_in_month(d(2026, 2, 10), 31), d(2026, 2, 28));
        assert_eq!(day_in_month(d(2026, 4, 10), -1), d(2026, 4, 30));
        assert_eq!(day_in_month(d(2026, 12, 10), 15), d(2026, 12, 15));
    }

    #[test]
    fn due_dates_walk_forward_and_back_with_clamping() {
        // next: due 10th already passed -> next month; due 20th ahead -> this month
        assert_eq!(next_due(10, d(2026, 6, 15)), d(2026, 7, 10));
        assert_eq!(next_due(20, d(2026, 6, 15)), d(2026, 6, 20));
        // most recent: mirror of the above
        assert_eq!(most_recent_due(10, d(2026, 6, 15)), d(2026, 6, 10));
        assert_eq!(most_recent_due(20, d(2026, 6, 15)), d(2026, 5, 20));
        // due 31 clamps to the month's length in both directions
        assert_eq!(most_recent_due(31, d(2026, 7, 1)), d(2026, 6, 30));
        assert_eq!(next_due(31, d(2026, 2, 10)), d(2026, 2, 28));
        // year boundaries
        assert_eq!(most_recent_due(20, d(2026, 1, 5)), d(2025, 12, 20));
        assert_eq!(next_due(5, d(2026, 12, 20)), d(2027, 1, 5));
    }

    #[test]
    fn semi_monthly_weekend_paydays_shift_to_friday() {
        // 2026-08-15 Sat -> Fri the 14th
        let aug = semi().paydays_in(d(2026, 8, 1), d(2026, 8, 31));
        assert_eq!(aug[0], d(2026, 8, 14));
        // 2026-05-31 Sun -> Fri the 29th
        let may = semi().paydays_in(d(2026, 5, 1), d(2026, 5, 31));
        assert_eq!(may[1], d(2026, 5, 29));
    }

    #[test]
    fn two_paydays_before_a_due_date() {
        // due June 10th: two prior paydays are May 29 (shifted from Sun 31) and May 15
        let before = semi().paydays_before(d(2026, 6, 10), 2);
        assert_eq!(before, vec![d(2026, 5, 29), d(2026, 5, 15)]);
    }

    #[test]
    fn semi_monthly_counts_two_per_month() {
        assert_eq!(semi().paydays_through(d(2026, 1, 1), d(2026, 12, 31)), 24);
    }

    #[test]
    fn biweekly_steps_fourteen_days() {
        let s = PaySchedule::Biweekly {
            anchor: d(2026, 1, 2), // a Friday
        };
        let jan = s.paydays_in(d(2026, 1, 1), d(2026, 1, 31));
        assert_eq!(jan, vec![d(2026, 1, 2), d(2026, 1, 16), d(2026, 1, 30)]);
    }

    #[test]
    fn weekly_hits_one_weekday() {
        let s = PaySchedule::Weekly {
            anchor: d(2026, 1, 2), // a Friday
        };
        let count = s.paydays_through(d(2026, 1, 1), d(2026, 1, 31));
        assert_eq!(count, 5); // five Fridays in Jan 2026
    }

    #[test]
    fn irregular_has_no_paydays() {
        assert_eq!(
            PaySchedule::Irregular.paydays_through(d(2026, 1, 1), d(2026, 12, 31)),
            0
        );
    }
}
