//! Calendar indicators: day of month, and a bar's position among its
//! month's trading days, from an exchange [`Session`]'s calendar (never
//! from which bars happen to be in the data).

use crate::calendar::Session;
use crate::data::{Bar, BarData};
use crate::indicator::{Indicator, Series};

/// How a bar's date is read from its timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BarDates {
    /// Daily and weekly bars: the UTC date of the bar's slot (woulda puts
    /// them at UTC midnight of their trading date).
    #[default]
    Slot,
    /// Intraday bars: the session's local date of the bar's start.
    Local,
}

/// Day of the month of the bar's date, 1 to 31.
#[derive(Debug, Clone, PartialEq)]
pub struct DayOfMonth {
    session: Session,
    dates: BarDates,
}

/// Position of the bar's date among its month's trading days, 1 for the
/// first; `None` on a non-trading day.
#[derive(Debug, Clone, PartialEq)]
pub struct TradingDayOfMonth {
    session: Session,
    dates: BarDates,
}

/// Trading days left in the month after the bar's date, 0 on the last
/// one; `None` on a non-trading day.
#[derive(Debug, Clone, PartialEq)]
pub struct TradingDaysToMonthEnd {
    session: Session,
    dates: BarDates,
}

impl DayOfMonth {
    /// See the type.
    pub fn new(session: Session, dates: BarDates) -> Self {
        Self { session, dates }
    }
}

impl TradingDayOfMonth {
    /// See the type.
    pub fn new(session: Session, dates: BarDates) -> Self {
        Self { session, dates }
    }
}

impl TradingDaysToMonthEnd {
    /// See the type.
    pub fn new(session: Session, dates: BarDates) -> Self {
        Self { session, dates }
    }
}

/// The date of a bar starting at `ts`.
pub fn bar_date(session: &Session, dates: BarDates, ts: i64) -> time::Date {
    match dates {
        BarDates::Slot => time::OffsetDateTime::from_unix_timestamp(ts)
            .map_or_else(|_| session.local_date(ts), |t| t.date()),
        BarDates::Local => session.local_date(ts),
    }
}

impl DayOfMonth {
    fn at(&self, ts: i64) -> Option<f64> {
        Some(f64::from(bar_date(&self.session, self.dates, ts).day()))
    }
}

impl TradingDayOfMonth {
    fn at(&self, ts: i64) -> Option<f64> {
        let date = bar_date(&self.session, self.dates, ts);
        self.session.trading_day_of_month(date).map(f64::from)
    }
}

impl TradingDaysToMonthEnd {
    fn at(&self, ts: i64) -> Option<f64> {
        let date = bar_date(&self.session, self.dates, ts);
        self.session.trading_days_to_month_end(date).map(f64::from)
    }
}

impl Indicator for DayOfMonth {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        self.at(series.last()?.timestamp())
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        series.iter().map(|b| self.at(b.timestamp())).collect()
    }
}

impl Indicator for TradingDayOfMonth {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        self.at(series.last()?.timestamp())
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        series.iter().map(|b| self.at(b.timestamp())).collect()
    }
}

impl Indicator for TradingDaysToMonthEnd {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        self.at(series.last()?.timestamp())
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        series.iter().map(|b| self.at(b.timestamp())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::test_bar;
    use crate::indicator::test_util::approx;
    use time::macros::{date, datetime};

    /// UTC seconds of a wall-clock time written in UTC.
    fn utc(dt: time::PrimitiveDateTime) -> i64 {
        dt.assume_utc().unix_timestamp()
    }

    fn bar_at(ts: i64) -> Bar {
        test_bar(ts, 10.0, 11.0, 9.0, 10.5)
    }

    /// Checks `history[i] == value(&bars[..=i])` for every prefix.
    fn check_prefixes<I>(ind: &I, bars: &[Bar])
    where
        I: Indicator<Output = f64>,
    {
        let h = ind.history(&Series::new(bars));
        assert_eq!(h.len(), bars.len());
        for (i, v) in h.iter().enumerate() {
            assert_eq!(*v, ind.value(&bars[..=i]), "bar {i}");
        }
    }

    #[test]
    fn slot_dates_are_utc_dates() {
        let nyse = Session::nyse();
        let may31 = [bar_at(utc(datetime!(2024-05-31 00:00)))];
        let may1 = [bar_at(utc(datetime!(2024-05-01 00:00)))];
        let slot = BarDates::Slot;
        assert_eq!(
            bar_date(&nyse, slot, may31[0].timestamp()),
            date!(2024 - 05 - 31)
        );
        assert_eq!(
            DayOfMonth::new(nyse.clone(), slot).value(&may31),
            Some(31.0)
        );
        assert_eq!(
            TradingDayOfMonth::new(nyse.clone(), slot).value(&may31),
            Some(22.0)
        );
        assert_eq!(
            TradingDaysToMonthEnd::new(nyse.clone(), slot).value(&may31),
            Some(0.0)
        );
        assert_eq!(DayOfMonth::new(nyse.clone(), slot).value(&may1), Some(1.0));
        assert_eq!(
            TradingDayOfMonth::new(nyse.clone(), slot).value(&may1),
            Some(1.0)
        );
        assert_eq!(
            TradingDaysToMonthEnd::new(nyse, slot).value(&may1),
            Some(21.0)
        );
    }

    #[test]
    fn local_dates_are_exchange_dates() {
        let nyse = Session::nyse();
        let local = BarDates::Local;
        // 23:30 UTC on May 31 is 19:30 in New York: still May 31.
        let late = utc(datetime!(2024-05-31 23:30));
        assert_eq!(bar_date(&nyse, local, late), date!(2024 - 05 - 31));
        // 01:00 UTC on June 1 is 21:00 on May 31 in New York.
        let after_midnight_utc = utc(datetime!(2024-06-01 01:00));
        assert_eq!(
            bar_date(&nyse, local, after_midnight_utc),
            date!(2024 - 05 - 31)
        );
        assert_eq!(
            bar_date(&nyse, BarDates::Slot, after_midnight_utc),
            date!(2024 - 06 - 01)
        );
        let bars = [bar_at(after_midnight_utc)];
        assert_eq!(
            DayOfMonth::new(nyse.clone(), local).value(&bars),
            Some(31.0)
        );
        assert_eq!(
            TradingDayOfMonth::new(nyse.clone(), local).value(&bars),
            Some(22.0)
        );
        assert_eq!(
            TradingDaysToMonthEnd::new(nyse, local).value(&bars),
            Some(0.0)
        );
    }

    #[test]
    fn memorial_day_is_not_a_trading_day() {
        let nyse = Session::nyse();
        let bars = [bar_at(utc(datetime!(2024-05-27 00:00)))];
        let slot = BarDates::Slot;
        assert_eq!(DayOfMonth::new(nyse.clone(), slot).value(&bars), Some(27.0));
        assert_eq!(
            TradingDayOfMonth::new(nyse.clone(), slot).value(&bars),
            None
        );
        assert_eq!(TradingDaysToMonthEnd::new(nyse, slot).value(&bars), None);
    }

    #[test]
    fn history_matches_value_on_every_prefix() {
        let nyse = Session::nyse();
        let base = utc(datetime!(2024-05-01 00:00));
        // May 1 to May 31 (Memorial Day included), one bar per day.
        let bars: Vec<Bar> = (0..31).map(|i| bar_at(base + i * 86_400)).collect();
        check_prefixes(&DayOfMonth::new(nyse.clone(), BarDates::Slot), &bars);
        check_prefixes(&TradingDayOfMonth::new(nyse.clone(), BarDates::Slot), &bars);
        check_prefixes(&TradingDaysToMonthEnd::new(nyse, BarDates::Local), &bars);
        // The history itself, against the calendar: May 2 is trading day 2.
        let h =
            TradingDayOfMonth::new(Session::nyse(), BarDates::Slot).history(&Series::new(&bars));
        approx(h[1].unwrap_or(f64::NAN), 2.0);
        assert_eq!(h[26], None);
    }
}
