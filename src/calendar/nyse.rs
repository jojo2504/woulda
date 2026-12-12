//! New York Stock Exchange holidays and early closes, from the exchange's
//! rules (Rule 7.2), applied to every year. Includes the one-off closures
//! since 1990 listed in [`SPECIAL_CLOSURES`].
//!
//! Full-day holidays, with Saturday holidays observed on the Friday before
//! and Sunday holidays on the Monday after (New Year's Day on a Saturday is
//! not observed):
//! New Year's Day; Martin Luther King Jr. Day (third Monday of January,
//! since 1998); Washington's Birthday (third Monday of February); Good
//! Friday; Memorial Day (last Monday of May); Juneteenth (June 19, since
//! 2022); Independence Day; Labor Day (first Monday of September);
//! Thanksgiving (fourth Thursday of November); Christmas.
//!
//! Early closes at 13:00 local: July 3 when it is a trading day and July 4
//! is a weekday (since 1996); the day after Thanksgiving; December 24 when
//! it is a trading day.

use std::sync::OnceLock;

use time::{Date, Duration, Month, Time, Weekday};

/// One-off full-day closures since 1990: national days of mourning,
/// September 11 to 14 2001, Hurricane Sandy (2012-10-29 and 30).
pub const SPECIAL_CLOSURES: &[(i32, u8, u8)] = &[
    (1994, 4, 27),
    (2001, 9, 11),
    (2001, 9, 12),
    (2001, 9, 13),
    (2001, 9, 14),
    (2004, 6, 11),
    (2007, 1, 2),
    (2012, 10, 29),
    (2012, 10, 30),
    (2018, 12, 5),
    (2025, 1, 9),
];

/// Whether `date` is an NYSE full-day holiday (weekends are not holidays,
/// they are simply not weekdays).
pub fn is_holiday(date: Date) -> bool {
    if is_weekend(date) {
        return false;
    }
    let year = date.year();
    let month = date.month();
    let day = date.day();
    if SPECIAL_CLOSURES.contains(&(year, month as u8, day)) {
        return true;
    }
    // Dispatch on month so we only compute the 0-2 holidays that can fall in
    // this month instead of evaluating all 10 (including Easter) every time.
    let d = Some(date);
    match month {
        Month::January => {
            observed(year, Month::January, 1, false) == d
                || (year >= 1998 && nth_weekday(year, Month::January, Weekday::Monday, 3) == d)
        }
        Month::February => nth_weekday(year, Month::February, Weekday::Monday, 3) == d,
        Month::March | Month::April => easter(year).checked_sub(Duration::days(2)) == d,
        Month::May => last_weekday(year, Month::May, Weekday::Monday) == d,
        Month::June => year >= 2022 && observed(year, Month::June, 19, true) == d,
        Month::July => observed(year, Month::July, 4, true) == d,
        Month::August | Month::October => false,
        Month::September => nth_weekday(year, Month::September, Weekday::Monday, 1) == d,
        Month::November => nth_weekday(year, Month::November, Weekday::Thursday, 4) == d,
        Month::December => {
            observed(year, Month::December, 25, true) == d
                || (day == 31 && observed(year + 1, Month::January, 1, false) == d)
        }
    }
}

/// Whether the NYSE trades on `date`: a weekday that is not a holiday.
pub fn is_trading_day(date: Date) -> bool {
    (trading_days(date.year(), date.month()) >> (date.day() - 1)) & 1 != 0
}

/// First year of the trading-day cache, and how many years it covers.
const CACHE_FROM: i32 = 1900;
const CACHE_YEARS: usize = 301;

/// Trading days of each month of a year, filled on first use.
static TRADING_DAYS: [OnceLock<[u32; 12]>; CACHE_YEARS] = [const { OnceLock::new() }; CACHE_YEARS];

/// NYSE trading days of `month` of `year` as bits, bit `d - 1` for day `d`.
/// Cached per year from 1900 to 2200: every later question about a day is
/// a bit test instead of the holiday rules.
pub fn trading_days(year: i32, month: Month) -> u32 {
    let m = usize::from(u8::from(month) - 1);
    match usize::try_from(year - CACHE_FROM)
        .ok()
        .and_then(|i| TRADING_DAYS.get(i))
    {
        Some(cell) => cell.get_or_init(|| {
            std::array::from_fn(|i| trading_days_uncached(year, Month::January.nth_next(i as u8)))
        })[m],
        None => trading_days_uncached(year, month),
    }
}

/// [`trading_days`] from the rules.
fn trading_days_uncached(year: i32, month: Month) -> u32 {
    let mut bits = 0;
    for day in 1..=time::util::days_in_month(month, year) {
        if let Ok(date) = Date::from_calendar_date(year, month, day)
            && !is_weekend(date)
            && !is_holiday(date)
        {
            bits |= 1 << (day - 1);
        }
    }
    bits
}

/// The early close time on `date`, if the NYSE closes early that day
/// (13:00 local). `None` on normal days and on non-trading days.
pub fn early_close(date: Date) -> Option<Time> {
    if !is_trading_day(date) {
        return None;
    }
    let year = date.year();
    let early = match date.month() {
        Month::July if date.day() == 3 => {
            year >= 1996
                && Date::from_calendar_date(year, Month::July, 4).is_ok_and(|d| !is_weekend(d))
        }
        Month::December if date.day() == 24 => true,
        Month::November => {
            nth_weekday(year, Month::November, Weekday::Thursday, 4)
                .and_then(|thanksgiving| thanksgiving.checked_add(Duration::days(1)))
                == Some(date)
        }
        _ => false,
    };
    early.then_some(time::macros::time!(13:00))
}

/// Easter Sunday of `year` (Gregorian, anonymous algorithm).
pub fn easter(year: i32) -> Date {
    let a = year % 19;
    let b = year / 100;
    let c = year % 100;
    let d = b / 4;
    let e = b % 4;
    let f = (b + 8) / 25;
    let g = (b - f + 1) / 3;
    let h = (19 * a + b - d - g + 15) % 30;
    let i = c / 4;
    let k = c % 4;
    let l = (32 + 2 * e + 2 * i - h - k) % 7;
    let m = (a + 11 * h + 22 * l) / 451;
    let month = (h + l - 7 * m + 114) / 31;
    let day = (h + l - 7 * m + 114) % 31 + 1;
    let date = u8::try_from(month)
        .ok()
        .and_then(|month| Month::try_from(month).ok())
        .zip(u8::try_from(day).ok())
        .and_then(|(month, day)| Date::from_calendar_date(year, month, day).ok());
    // The day and month are valid for every year; only years beyond the
    // range of `Date` fail, and those clamp to its ends.
    date.unwrap_or(if year < 0 { Date::MIN } else { Date::MAX })
}

/// Whether `date` is a Saturday or Sunday.
fn is_weekend(date: Date) -> bool {
    matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
}

/// The observed date of a fixed-date holiday. A Saturday is observed on the
/// Friday before only when `friday_before` is set; otherwise not at all.
fn observed(year: i32, month: Month, day: u8, friday_before: bool) -> Option<Date> {
    let date = Date::from_calendar_date(year, month, day).ok()?;
    match date.weekday() {
        Weekday::Saturday if friday_before => date.checked_sub(Duration::days(1)),
        Weekday::Saturday => None,
        Weekday::Sunday => date.checked_add(Duration::days(1)),
        _ => Some(date),
    }
}

/// The `n`th (1-based) `weekday` of `month` in `year`.
fn nth_weekday(year: i32, month: Month, weekday: Weekday, n: u8) -> Option<Date> {
    let first = Date::from_calendar_date(year, month, 1).ok()?;
    let lead =
        (7 + weekday.number_days_from_monday() - first.weekday().number_days_from_monday()) % 7;
    let weeks = n.saturating_sub(1);
    first.checked_add(Duration::days(i64::from(lead + 7 * weeks)))
}

/// The last `weekday` of `month` in `year`.
fn last_weekday(year: i32, month: Month, weekday: Weekday) -> Option<Date> {
    let days = time::util::days_in_month(month, year);
    let last = Date::from_calendar_date(year, month, days).ok()?;
    let back =
        (7 + last.weekday().number_days_from_monday() - weekday.number_days_from_monday()) % 7;
    last.checked_sub(Duration::days(i64::from(back)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::{date, time};

    /// Every date of `year`, in order.
    fn days_of(year: i32) -> impl Iterator<Item = Date> {
        std::iter::successors(
            Date::from_calendar_date(year, Month::January, 1).ok(),
            |d| d.next_day(),
        )
        .take_while(move |d| d.year() == year)
    }

    #[test]
    fn holidays_of_2024() {
        let found: Vec<Date> = days_of(2024).filter(|d| is_holiday(*d)).collect();
        assert_eq!(
            found,
            [
                date!(2024 - 01 - 01),
                date!(2024 - 01 - 15),
                date!(2024 - 02 - 19),
                date!(2024 - 03 - 29),
                date!(2024 - 05 - 27),
                date!(2024 - 06 - 19),
                date!(2024 - 07 - 04),
                date!(2024 - 09 - 02),
                date!(2024 - 11 - 28),
                date!(2024 - 12 - 25),
            ]
        );
        assert!(is_trading_day(date!(2024 - 07 - 03)));
        assert!(!is_trading_day(date!(2024 - 07 - 06)));
    }

    #[test]
    fn observed_holidays_move_off_weekends() {
        // Christmas 2021 is a Saturday: observed on Friday 2021-12-24.
        assert!(is_holiday(date!(2021 - 12 - 24)));
        // Juneteenth 2022 is a Sunday: observed on Monday 2022-06-20.
        assert!(is_holiday(date!(2022 - 06 - 20)));
        // New Year 2023 is a Sunday: observed on Monday 2023-01-02.
        assert!(is_holiday(date!(2023 - 01 - 02)));
        // New Year 2022 is a Saturday: not observed on Friday 2021-12-31.
        assert!(!is_holiday(date!(2021 - 12 - 31)));
        assert!(is_trading_day(date!(2021 - 12 - 31)));
    }

    #[test]
    fn rules_start_in_their_year() {
        // Juneteenth became a holiday in 2022.
        assert!(!is_holiday(date!(2021 - 06 - 18)));
        assert!(!is_holiday(date!(2021 - 06 - 21)));
        // MLK Day started in 1998: the third Monday of January 1997 is the 20th.
        assert!(!is_holiday(date!(1997 - 01 - 20)));
        assert!(is_holiday(date!(1998 - 01 - 19)));
    }

    #[test]
    fn easter_dates() {
        assert_eq!(easter(2024), date!(2024 - 03 - 31));
        assert_eq!(easter(2025), date!(2025 - 04 - 20));
        assert_eq!(easter(2000), date!(2000 - 04 - 23));
        assert_eq!(easter(1990), date!(1990 - 04 - 15));
    }

    #[test]
    fn early_closes_of_2024() {
        let found: Vec<Date> = days_of(2024)
            .filter(|d| early_close(*d).is_some())
            .collect();
        assert_eq!(
            found,
            [
                date!(2024 - 07 - 03),
                date!(2024 - 11 - 29),
                date!(2024 - 12 - 24)
            ]
        );
        assert_eq!(early_close(date!(2024 - 07 - 03)), Some(time!(13:00)));
        assert_eq!(early_close(date!(2024 - 07 - 05)), None);
    }

    #[test]
    fn early_closes_of_2023() {
        let found: Vec<Date> = days_of(2023)
            .filter(|d| early_close(*d).is_some())
            .collect();
        // 2023-12-24 is a Sunday, so there is no early close that day.
        assert_eq!(found, [date!(2023 - 07 - 03), date!(2023 - 11 - 24)]);
    }

    #[test]
    fn special_closures_are_holidays() {
        assert!(is_holiday(date!(2001 - 09 - 11)));
        assert!(is_holiday(date!(2012 - 10 - 29)));
        assert!(is_holiday(date!(2025 - 01 - 09)));
        assert!(!is_trading_day(date!(2025 - 01 - 09)));
        assert_eq!(early_close(date!(2025 - 01 - 09)), None);
    }

    #[test]
    fn month_dispatch_matches_full_holiday_list_1990_to_2030() {
        for year in 1990..=2030 {
            let full_holidays = [
                observed(year, Month::January, 1, false),
                (year >= 1998)
                    .then(|| nth_weekday(year, Month::January, Weekday::Monday, 3))
                    .flatten(),
                nth_weekday(year, Month::February, Weekday::Monday, 3),
                easter(year).checked_sub(Duration::days(2)),
                last_weekday(year, Month::May, Weekday::Monday),
                (year >= 2022)
                    .then(|| observed(year, Month::June, 19, true))
                    .flatten(),
                observed(year, Month::July, 4, true),
                nth_weekday(year, Month::September, Weekday::Monday, 1),
                nth_weekday(year, Month::November, Weekday::Thursday, 4),
                observed(year, Month::December, 25, true),
                observed(year + 1, Month::January, 1, false),
            ];
            for d in days_of(year) {
                let expected_holiday = !is_weekend(d)
                    && (SPECIAL_CLOSURES.contains(&(year, d.month() as u8, d.day()))
                        || full_holidays.contains(&Some(d)));
                assert_eq!(is_holiday(d), expected_holiday, "holiday mismatch on {d}");
            }
        }
    }
}
