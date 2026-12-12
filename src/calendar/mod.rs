//! Exchange sessions and trading calendars: local time with daylight
//! saving, regular hours, holidays and early closes.
//!
//! Bars carry UTC timestamps. A [`Session`] turns them into the exchange's
//! local date and time, and says whether a bar lies in the regular session:
//!
//! ```
//! use woulda::calendar::Session;
//!
//! let nyse = Session::nyse();
//! // 2024-07-03 14:30 UTC is 10:30 in New York (summer time).
//! let ts = 1_720_017_000;
//! assert_eq!(nyse.local_minute(ts), 10 * 60 + 30);
//! assert!(nyse.is_regular(ts, 60));
//! // July 3 closes early, at 13:00.
//! let hours = nyse.hours(nyse.local_date(ts)).unwrap();
//! assert_eq!(hours.close - hours.open, (13 * 60 - (9 * 60 + 30)) * 60);
//! ```
//!
//! Session indicators ([`crate::indicator::session`]) and calendar
//! indicators ([`crate::indicator::calendar`]) take a `Session`.

pub mod nyse;

use std::fmt;

use time::{Date, Month, Time, Weekday};

/// Which days an exchange trades.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Calendar {
    /// New York Stock Exchange: weekdays except NYSE holidays, with 13:00
    /// early closes (see [`nyse`]).
    Nyse,
    /// Monday to Friday, no holidays, no early closes.
    Weekdays,
    /// Every day (crypto).
    Every,
}

/// The regular session of one trading day, UTC seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hours {
    /// Opening time.
    pub open: i64,
    /// Closing time (early closes applied).
    pub close: i64,
}

/// Error building a [`Session`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionError {
    /// The time zone is not in the bundled tz database.
    #[error("unknown time zone {0:?}")]
    UnknownTimeZone(String),
    /// The open is not before the close.
    #[error("session open must be before its close")]
    EmptySession,
}

/// An exchange's local clock and trading calendar.
///
/// Cheap to clone. Its `Debug` text is stable (time zone name, hours,
/// calendar), so indicators holding a session can use it in their
/// [`key`](crate::indicator::Indicator::key).
#[derive(Clone)]
pub struct Session {
    /// IANA name, e.g. `"America/New_York"`.
    name: String,
    tz: jiff::tz::TimeZone,
    /// Regular open, minutes after local midnight.
    open: u16,
    /// Regular close, minutes after local midnight.
    close: u16,
    calendar: Calendar,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Session({}, {:02}:{:02}-{:02}:{:02}, {:?})",
            self.name,
            self.open / 60,
            self.open % 60,
            self.close / 60,
            self.close % 60,
            self.calendar
        )
    }
}

impl PartialEq for Session {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.open == other.open
            && self.close == other.close
            && self.calendar == other.calendar
    }
}

impl Session {
    /// New York Stock Exchange: America/New_York, 09:30 to 16:00, NYSE
    /// holidays and early closes.
    pub fn nyse() -> Self {
        // The bundled tz database always has New York.
        #[allow(clippy::expect_used)]
        Self::new(
            "America/New_York",
            time::macros::time!(9:30),
            time::macros::time!(16:00),
            Calendar::Nyse,
        )
        .expect("America/New_York is in the bundled tz database")
    }

    /// A session in time zone `tz` (IANA name), open from `open` to `close`
    /// local time (minutes; seconds are ignored) on the days of `calendar`.
    ///
    /// # Errors
    ///
    /// [`SessionError::UnknownTimeZone`], or [`SessionError::EmptySession`]
    /// if `open` is not before `close`.
    pub fn new(
        tz: &str,
        open: Time,
        close: Time,
        calendar: Calendar,
    ) -> Result<Self, SessionError> {
        let zone = jiff::tz::TimeZone::get(tz)
            .map_err(|_| SessionError::UnknownTimeZone(tz.to_owned()))?;
        let open = minutes_of(open);
        let close = minutes_of(close);
        if open >= close {
            return Err(SessionError::EmptySession);
        }
        Ok(Self {
            name: tz.to_owned(),
            tz: zone,
            open,
            close,
            calendar,
        })
    }

    /// The calendar.
    pub fn calendar(&self) -> Calendar {
        self.calendar
    }

    /// Local date of UTC timestamp `ts` (seconds).
    pub fn local_date(&self, ts: i64) -> Date {
        self.local(ts)
            .and_then(civil_date)
            .unwrap_or_else(|| utc_date(ts))
    }

    /// Minutes after local midnight of UTC timestamp `ts`, 0 to 1439.
    pub fn local_minute(&self, ts: i64) -> u16 {
        match self.local(ts) {
            Some(dt) => {
                u16::try_from(dt.hour()).unwrap_or(0) * 60 + u16::try_from(dt.minute()).unwrap_or(0)
            }
            // Out of range: UTC time of day.
            None => u16::try_from(ts.rem_euclid(86_400) / 60).unwrap_or(0),
        }
    }

    /// Whether the exchange trades on local date `date`.
    pub fn is_trading_day(&self, date: Date) -> bool {
        match self.calendar {
            Calendar::Nyse => nyse::is_trading_day(date),
            Calendar::Weekdays => !is_weekend(date),
            Calendar::Every => true,
        }
    }

    /// Regular hours on local date `date`, `None` if it is not a trading
    /// day. Early closes come from [`nyse::early_close`] for
    /// [`Calendar::Nyse`]. Daylight saving changes are handled: the open is
    /// always 09:30 local.
    pub fn hours(&self, date: Date) -> Option<Hours> {
        if !self.is_trading_day(date) {
            return None;
        }
        let early = match self.calendar {
            Calendar::Nyse => nyse::early_close(date),
            Calendar::Weekdays | Calendar::Every => None,
        };
        let close = early.map_or(self.close, minutes_of);
        Some(Hours {
            open: self.utc_at(date, self.open)?,
            close: self.utc_at(date, close)?,
        })
    }

    /// Regular hours of the local date of `ts`.
    pub fn hours_at(&self, ts: i64) -> Option<Hours> {
        self.hours(self.local_date(ts))
    }

    /// Whether the bar `[start, start + seconds)` lies wholly inside the
    /// regular hours of its local date.
    pub fn is_regular(&self, start: i64, seconds: i64) -> bool {
        self.hours_at(start)
            .is_some_and(|h| h.open <= start && start + seconds <= h.close)
    }

    /// Position of `date` among its month's trading days, 1 for the first;
    /// `None` if `date` is not a trading day.
    pub fn trading_day_of_month(&self, date: Date) -> Option<u32> {
        let (days, bit) = self.month_bits(date);
        // Trading days from the 1st to `date`, both included.
        (days & bit != 0).then(|| (days & (bit | (bit - 1))).count_ones())
    }

    /// Trading days after `date` until the end of its month, 0 on the
    /// month's last trading day; `None` if `date` is not a trading day.
    /// Uses the calendar only (holidays are known in advance), never data.
    pub fn trading_days_to_month_end(&self, date: Date) -> Option<u32> {
        let (days, bit) = self.month_bits(date);
        (days & bit != 0).then(|| (days & !(bit | (bit - 1))).count_ones())
    }

    /// Trading days of `date`'s month as bits (bit `d - 1` for day `d`),
    /// and `date`'s own bit.
    fn month_bits(&self, date: Date) -> (u32, u32) {
        let (year, month) = (date.year(), date.month());
        let days = match self.calendar {
            Calendar::Nyse => nyse::trading_days(year, month),
            Calendar::Weekdays | Calendar::Every => {
                let mut bits = 0;
                for day in 1..=time::util::days_in_month(month, year) {
                    if Date::from_calendar_date(year, month, day)
                        .is_ok_and(|d| self.is_trading_day(d))
                    {
                        bits |= 1 << (day - 1);
                    }
                }
                bits
            }
        };
        (days, 1 << (date.day() - 1))
    }

    /// Civil date and time of `ts` in the exchange's zone, `None` if `ts`
    /// is out of range.
    fn local(&self, ts: i64) -> Option<jiff::civil::DateTime> {
        jiff::Timestamp::from_second(ts)
            .ok()
            .map(|t| self.tz.to_datetime(t))
    }

    /// UTC seconds of local `date` at `minute` after midnight, `None` if
    /// out of range.
    fn utc_at(&self, date: Date, minute: u16) -> Option<i64> {
        let dt = jiff::civil::DateTime::new(
            i16::try_from(date.year()).ok()?,
            i8::try_from(date.month() as u8).ok()?,
            i8::try_from(date.day()).ok()?,
            i8::try_from(minute / 60).ok()?,
            i8::try_from(minute % 60).ok()?,
            0,
            0,
        )
        .ok()?;
        self.tz
            .to_zoned_datetime(dt)
            .ok()
            .map(|z| z.timestamp().as_second())
    }
}

/// Minutes after midnight of `t` (seconds ignored).
fn minutes_of(t: Time) -> u16 {
    u16::from(t.hour()) * 60 + u16::from(t.minute())
}

/// Whether `date` is a Saturday or Sunday.
fn is_weekend(date: Date) -> bool {
    matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
}

/// Local date of a civil date-time, `None` if a field is out of range.
fn civil_date(dt: jiff::civil::DateTime) -> Option<Date> {
    let month = Month::try_from(u8::try_from(dt.month()).ok()?).ok()?;
    Date::from_calendar_date(i32::from(dt.year()), month, u8::try_from(dt.day()).ok()?).ok()
}

/// UTC date of `ts`, clamped to the date range when `ts` is beyond it.
fn utc_date(ts: i64) -> Date {
    match time::OffsetDateTime::from_unix_timestamp(ts) {
        Ok(t) => t.date(),
        Err(_) if ts < 0 => Date::MIN,
        Err(_) => Date::MAX,
    }
}

/// Last day of `date`'s month.
#[cfg(test)]
pub(crate) fn month_end(date: Date) -> Date {
    let (year, month) = (date.year(), date.month());
    let days = time::util::days_in_month(month, year);
    Date::from_calendar_date(year, month, days).unwrap_or(date)
}

/// First day of `date`'s month.
#[cfg(test)]
pub(crate) fn month_start(date: Date) -> Date {
    Date::from_calendar_date(date.year(), date.month(), 1).unwrap_or(date)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::{date, datetime};

    /// Every date of 1899 to 2205 (past both ends of the NYSE cache), on
    /// every calendar: the month bits give what a day-by-day walk over the
    /// rules gives.
    #[test]
    fn month_bits_match_a_day_by_day_walk() {
        fn rule(s: &Session, d: Date) -> bool {
            match s.calendar {
                Calendar::Nyse => !is_weekend(d) && !nyse::is_holiday(d),
                Calendar::Weekdays => !is_weekend(d),
                Calendar::Every => true,
            }
        }
        for calendar in [Calendar::Nyse, Calendar::Weekdays, Calendar::Every] {
            let s = session(calendar);
            let mut date = date!(1899 - 01 - 01);
            while date <= date!(2205 - 12 - 31) {
                let start = month_start(date);
                let end = month_end(date);
                let trades = rule(&s, date);
                assert_eq!(s.is_trading_day(date), trades, "{date}");
                let mut before = 0;
                let mut after = 0;
                let mut d = start;
                while d <= end {
                    if rule(&s, d) {
                        if d <= date {
                            before += 1;
                        } else {
                            after += 1;
                        }
                    }
                    d = d.next_day().unwrap();
                }
                assert_eq!(
                    s.trading_day_of_month(date),
                    trades.then_some(before),
                    "{date}"
                );
                assert_eq!(
                    s.trading_days_to_month_end(date),
                    trades.then_some(after),
                    "{date}"
                );
                date = date.next_day().unwrap();
            }
        }
    }

    /// UTC seconds of a wall-clock time written in UTC.
    fn utc(dt: time::PrimitiveDateTime) -> i64 {
        dt.assume_utc().unix_timestamp()
    }

    fn session(calendar: Calendar) -> Session {
        match Session::new(
            "America/New_York",
            time::macros::time!(9:30),
            time::macros::time!(16:00),
            calendar,
        ) {
            Ok(s) => s,
            Err(e) => panic!("{e}"),
        }
    }

    #[test]
    fn local_minute_follows_daylight_saving() {
        let nyse = Session::nyse();
        // 2024-03-10: switch at 02:00 EST, which is 07:00 UTC.
        assert_eq!(nyse.local_minute(utc(datetime!(2024-03-10 06:59))), 119);
        assert_eq!(nyse.local_minute(utc(datetime!(2024-03-10 07:00))), 180);
        // 2024-11-03: switch at 02:00 EDT, which is 06:00 UTC.
        assert_eq!(nyse.local_minute(utc(datetime!(2024-11-03 05:59))), 119);
        assert_eq!(nyse.local_minute(utc(datetime!(2024-11-03 06:00))), 60);
        // Winter (UTC-5) and summer (UTC-4).
        assert_eq!(nyse.local_minute(utc(datetime!(2024-01-15 14:30))), 570);
        assert_eq!(nyse.local_minute(utc(datetime!(2024-07-03 14:30))), 630);
    }

    #[test]
    fn local_date_is_the_exchange_date() {
        let nyse = Session::nyse();
        // 03:30 UTC on July 3 is still July 2 in New York.
        assert_eq!(
            nyse.local_date(utc(datetime!(2024-07-03 03:30))),
            date!(2024 - 07 - 02)
        );
        assert_eq!(
            nyse.local_date(utc(datetime!(2024-03-10 06:59))),
            date!(2024 - 03 - 10)
        );
    }

    #[test]
    fn out_of_range_timestamps_do_not_panic() {
        let nyse = Session::nyse();
        assert_eq!(nyse.local_date(i64::MAX), Date::MAX);
        assert_eq!(nyse.local_date(i64::MIN), Date::MIN);
        assert!(nyse.local_minute(i64::MAX) < 1440);
        assert!(nyse.local_minute(i64::MIN) < 1440);
    }

    #[test]
    fn hours_on_a_normal_day() {
        let nyse = Session::nyse();
        // 2024-01-16 (EST): 09:30 to 16:00 local is 14:30 to 21:00 UTC.
        assert_eq!(
            nyse.hours(date!(2024 - 01 - 16)),
            Some(Hours {
                open: utc(datetime!(2024-01-16 14:30)),
                close: utc(datetime!(2024-01-16 21:00)),
            })
        );
        // 2024-07-08 (EDT): 09:30 to 16:00 local is 13:30 to 20:00 UTC.
        assert_eq!(
            nyse.hours(date!(2024 - 07 - 08)),
            Some(Hours {
                open: utc(datetime!(2024-07-08 13:30)),
                close: utc(datetime!(2024-07-08 20:00)),
            })
        );
    }

    #[test]
    fn hours_on_early_closes() {
        let nyse = Session::nyse();
        // 2024-07-03 (EDT): 09:30 to 13:00 local.
        assert_eq!(
            nyse.hours(date!(2024 - 07 - 03)),
            Some(Hours {
                open: utc(datetime!(2024-07-03 13:30)),
                close: utc(datetime!(2024-07-03 17:00)),
            })
        );
        // 2024-11-29 (EST): 09:30 to 13:00 local.
        assert_eq!(
            nyse.hours(date!(2024 - 11 - 29)),
            Some(Hours {
                open: utc(datetime!(2024-11-29 14:30)),
                close: utc(datetime!(2024-11-29 18:00)),
            })
        );
    }

    #[test]
    fn no_hours_on_closed_days() {
        let nyse = Session::nyse();
        for day in [
            date!(2024 - 07 - 04),
            date!(2024 - 12 - 25),
            date!(2024 - 03 - 29),
            date!(2024 - 07 - 06),
            date!(2024 - 07 - 07),
        ] {
            assert_eq!(nyse.hours(day), None, "{day}");
            assert!(!nyse.is_trading_day(day), "{day}");
        }
    }

    #[test]
    fn is_regular_needs_the_whole_bar_inside_hours() {
        let nyse = Session::nyse();
        // 2024-01-16: 15:59 EST is 20:59 UTC; the close is 21:00 UTC.
        let start = utc(datetime!(2024-01-16 20:59));
        assert!(nyse.is_regular(start, 60));
        assert!(!nyse.is_regular(start, 120));
        // 09:29 EST is 14:29 UTC, before the open.
        assert!(!nyse.is_regular(utc(datetime!(2024-01-16 14:29)), 60));
        // 16:00 EST is the close itself.
        assert!(!nyse.is_regular(utc(datetime!(2024-01-16 21:00)), 60));
    }

    #[test]
    fn trading_days_in_may_2024() {
        let nyse = Session::nyse();
        // Memorial Day, 2024-05-27, is not a trading day.
        assert_eq!(nyse.trading_day_of_month(date!(2024 - 05 - 01)), Some(1));
        assert_eq!(
            nyse.trading_days_to_month_end(date!(2024 - 05 - 01)),
            Some(21)
        );
        assert_eq!(nyse.trading_day_of_month(date!(2024 - 05 - 28)), Some(19));
        assert_eq!(
            nyse.trading_days_to_month_end(date!(2024 - 05 - 28)),
            Some(3)
        );
        assert_eq!(nyse.trading_day_of_month(date!(2024 - 05 - 31)), Some(22));
        assert_eq!(
            nyse.trading_days_to_month_end(date!(2024 - 05 - 31)),
            Some(0)
        );
        assert_eq!(nyse.trading_day_of_month(date!(2024 - 05 - 27)), None);
        assert_eq!(nyse.trading_days_to_month_end(date!(2024 - 05 - 27)), None);
    }

    #[test]
    fn session_errors() {
        let open = time::macros::time!(9:30);
        let close = time::macros::time!(16:00);
        assert_eq!(
            Session::new("Mars/Olympus", open, close, Calendar::Nyse).err(),
            Some(SessionError::UnknownTimeZone("Mars/Olympus".to_owned()))
        );
        assert_eq!(
            Session::new("America/New_York", close, open, Calendar::Nyse).err(),
            Some(SessionError::EmptySession)
        );
        assert_eq!(
            Session::new("America/New_York", open, open, Calendar::Nyse).err(),
            Some(SessionError::EmptySession)
        );
    }

    #[test]
    fn weekdays_calendar_has_no_holidays_or_early_closes() {
        let s = session(Calendar::Weekdays);
        // Christmas 2024 is a Wednesday: open, with the regular close.
        assert_eq!(
            s.hours(date!(2024 - 12 - 25)),
            Some(Hours {
                open: utc(datetime!(2024-12-25 14:30)),
                close: utc(datetime!(2024-12-25 21:00)),
            })
        );
        // July 3 2024 closes at 16:00 (EDT, 20:00 UTC), not 13:00.
        assert_eq!(
            s.hours(date!(2024 - 07 - 03)).map(|h| h.close),
            Some(utc(datetime!(2024-07-03 20:00)))
        );
        assert!(!s.is_trading_day(date!(2024 - 07 - 06)));
        assert_eq!(s.hours(date!(2024 - 07 - 07)), None);
    }

    #[test]
    fn every_day_calendar_trades_weekends() {
        let s = session(Calendar::Every);
        assert!(s.is_trading_day(date!(2024 - 07 - 06)));
        assert!(s.is_trading_day(date!(2024 - 12 - 25)));
        assert_eq!(
            s.hours(date!(2024 - 07 - 06)),
            Some(Hours {
                open: utc(datetime!(2024-07-06 13:30)),
                close: utc(datetime!(2024-07-06 20:00)),
            })
        );
        assert_eq!(s.trading_day_of_month(date!(2024 - 05 - 04)), Some(4));
        assert_eq!(s.trading_days_to_month_end(date!(2024 - 05 - 04)), Some(27));
    }
}
