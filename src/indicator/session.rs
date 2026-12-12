//! Intraday session indicators: clock values, levels that reset every
//! session (VWAP, high, low), the opening range, and any indicator read on
//! daily bars built from intraday ones ([`Daily`]).
//!
//! Each takes the exchange [`Session`] and the bar [`Interval`] (bars only
//! carry their start time; the interval gives their end). "Today's session"
//! is the regular session of the bar's local date. Bars outside regular
//! hours (extended hours) give `None`, except for [`Daily`], which is
//! defined on every bar.
//!
//! Every indicator here overrides [`Indicator::history`] with one pass over
//! the bars, and keys on its `Debug` text.

use time::Date;

use crate::calendar::{Hours, Session};
use crate::data::{Bar, BarData, Interval};
use crate::indicator::{Indicator, Series, finite};

/// Minutes from today's open to the bar's start: 0 on the first bar.
#[derive(Debug, Clone, PartialEq)]
pub struct MinutesSinceOpen {
    session: Session,
    interval: Interval,
}

/// Minutes from the bar's end to today's close (early closes included):
/// 0 on the last bar.
#[derive(Debug, Clone, PartialEq)]
pub struct MinutesToClose {
    session: Session,
    interval: Interval,
}

/// Index of the bar among today's regular bars present in the data, 0 for
/// the first. Counts bars, not time: a missing bar does not leave a gap.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionBar {
    session: Session,
    interval: Interval,
}

/// Today's regular-session levels so far, this bar included.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionLevels {
    session: Session,
    interval: Interval,
}

/// Output of [`SessionLevels`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Levels {
    /// Open of today's first regular bar.
    pub open: f64,
    /// Highest high so far.
    pub high: f64,
    /// Lowest low so far.
    pub low: f64,
    /// Volume-weighted typical price `(h + l + c) / 3` so far; with zero
    /// volume so far, the mean typical price.
    pub vwap: f64,
}

/// High and low of the first `minutes` of today's session. `None` until
/// the range is complete: from the first bar that starts at or after
/// `open + minutes`.
#[derive(Debug, Clone, PartialEq)]
pub struct OpeningRange {
    session: Session,
    interval: Interval,
    minutes: u32,
}

/// Output of [`OpeningRange`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Range {
    /// Highest high of the range.
    pub high: f64,
    /// Lowest low of the range.
    pub low: f64,
}

/// `inner` computed on daily bars built from the regular-session bars
/// (open of the first, highest high, lowest low, close and adjclose of the
/// last, summed volume; timestamp: UTC midnight of the local date), and
/// read on each intraday bar at the last session that closed at or before
/// the bar's start. No look-ahead: during a session it reads yesterday.
///
/// `inner` sees plain daily bars, without a [`Market`](crate::indicator::Market):
/// indicators that read other tickers ([`Indicator::of`]) give `None`.
#[derive(Debug, Clone, PartialEq)]
pub struct Daily<I> {
    inner: I,
    session: Session,
    interval: Interval,
}

impl MinutesSinceOpen {
    /// See the type.
    pub fn new(session: Session, interval: Interval) -> Self {
        Self { session, interval }
    }
}

impl MinutesToClose {
    /// See the type.
    pub fn new(session: Session, interval: Interval) -> Self {
        Self { session, interval }
    }
}

impl SessionBar {
    /// See the type.
    pub fn new(session: Session, interval: Interval) -> Self {
        Self { session, interval }
    }
}

impl SessionLevels {
    /// See the type.
    pub fn new(session: Session, interval: Interval) -> Self {
        Self { session, interval }
    }
}

impl OpeningRange {
    /// Range of the first `minutes` of the session.
    ///
    /// # Panics
    ///
    /// Panics if `minutes` is 0.
    pub fn new(session: Session, interval: Interval, minutes: u32) -> Self {
        assert!(minutes > 0, "OpeningRange minutes must be at least 1");
        Self {
            session,
            interval,
            minutes,
        }
    }
}

impl<I> Daily<I> {
    /// See the type.
    pub fn new(inner: I, session: Session, interval: Interval) -> Self {
        Self {
            inner,
            session,
            interval,
        }
    }
}

/// Single-day session cache for sequential intraday scans: consecutive bars
/// in the same regular session hit in two integer comparisons instead of
/// repeating timezone conversions and holiday lookups.
struct RegularCache<'a> {
    session: &'a Session,
    secs: i64,
    cached: Option<(Date, Hours)>,
}

impl<'a> RegularCache<'a> {
    #[inline]
    fn new(session: &'a Session, interval: Interval) -> Self {
        Self {
            session,
            secs: interval.seconds(),
            cached: None,
        }
    }

    #[inline]
    fn get(&mut self, ts: i64) -> Option<(Date, Hours)> {
        let end = ts.saturating_add(self.secs);
        if let Some((date, hours)) = self.cached
            && hours.open <= ts
            && end <= hours.close
        {
            return Some((date, hours));
        }
        let date = self.session.local_date(ts);
        let hours = self.session.hours(date)?;
        self.cached = Some((date, hours));
        (hours.open <= ts && end <= hours.close).then_some((date, hours))
    }
}

/// Daily bars from the regular-session bars of `bars`, and for each bar of
/// `bars` the index of the last daily bar whose session closed at or before
/// that bar's start (`None` before the first close).
///
/// Exposed for interpreters that evaluate their own value trees on daily
/// bars, like [`Daily`] does.
pub fn daily_bars(
    bars: &[Bar],
    session: &Session,
    interval: Interval,
) -> (Vec<Bar>, Vec<Option<usize>>) {
    // Date and close of each daily bar, and the bar being built.
    let mut days: Vec<(Date, i64, DayBar)> = Vec::new();
    let mut cache = RegularCache::new(session, interval);
    for bar in bars {
        let Some((date, hours)) = cache.get(bar.timestamp()) else {
            continue;
        };
        match days.last_mut() {
            Some((last, close, day)) if *last == date => {
                day.high = day.high.max(bar.high());
                day.low = day.low.min(bar.low());
                day.close = bar.close();
                day.adjclose = bar.adjclose();
                day.volume = day.volume.saturating_add(bar.volume());
                *close = hours.close;
            }
            _ => days.push((
                date,
                hours.close,
                DayBar {
                    timestamp: date
                        .with_time(time::Time::MIDNIGHT)
                        .assume_utc()
                        .unix_timestamp(),
                    open: bar.open(),
                    high: bar.high(),
                    low: bar.low(),
                    close: bar.close(),
                    adjclose: bar.adjclose(),
                    volume: bar.volume(),
                },
            )),
        }
    }
    let daily: Vec<Bar> = days.iter().map(|(_, _, day)| day.to_bar()).collect();
    let closes: Vec<i64> = days.iter().map(|(_, close, _)| *close).collect();
    // Closes are in order, so the closed sessions are a prefix of `closes`.
    let mut closed = 0;
    let idx = bars
        .iter()
        .map(|bar| {
            while closes
                .get(closed)
                .is_some_and(|&close| close <= bar.timestamp())
            {
                closed += 1;
            }
            closed.checked_sub(1)
        })
        .collect();
    (daily, idx)
}

/// The local date and regular hours of the bar starting at `ts`, if the bar
/// lies wholly inside them. Same test as [`Session::is_regular`].
fn regular(session: &Session, interval: Interval, ts: i64) -> Option<(Date, Hours)> {
    let date = session.local_date(ts);
    let hours = session.hours(date)?;
    (hours.open <= ts && ts.saturating_add(interval.seconds()) <= hours.close)
        .then_some((date, hours))
}

/// A daily bar's fields, before it becomes a [`Bar`].
struct DayBar {
    timestamp: i64,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
    adjclose: f64,
    volume: u64,
}

impl BarData for DayBar {
    fn timestamp(&self) -> i64 {
        self.timestamp
    }
    fn open(&self) -> f64 {
        self.open
    }
    fn high(&self) -> f64 {
        self.high
    }
    fn low(&self) -> f64 {
        self.low
    }
    fn volume(&self) -> u64 {
        self.volume
    }
    fn close(&self) -> f64 {
        self.close
    }
    fn adjclose(&self) -> f64 {
        self.adjclose
    }
}

impl MinutesSinceOpen {
    fn at(&self, ts: i64) -> Option<f64> {
        let (_, hours) = regular(&self.session, self.interval, ts)?;
        Some((ts - hours.open) as f64 / 60.0)
    }
}

impl MinutesToClose {
    fn at(&self, ts: i64) -> Option<f64> {
        let (_, hours) = regular(&self.session, self.interval, ts)?;
        let end = ts.saturating_add(self.interval.seconds());
        Some((hours.close - end) as f64 / 60.0)
    }
}

impl Indicator for MinutesSinceOpen {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        let bar = series.last()?;
        self.at(bar.timestamp())
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let mut cache = RegularCache::new(&self.session, self.interval);
        series
            .iter()
            .map(|b| {
                let ts = b.timestamp();
                let (_, hours) = cache.get(ts)?;
                Some((ts - hours.open) as f64 / 60.0)
            })
            .collect()
    }
}

impl Indicator for MinutesToClose {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        let bar = series.last()?;
        self.at(bar.timestamp())
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let mut cache = RegularCache::new(&self.session, self.interval);
        let secs = self.interval.seconds();
        series
            .iter()
            .map(|b| {
                let ts = b.timestamp();
                let (_, hours) = cache.get(ts)?;
                let end = ts.saturating_add(secs);
                Some((hours.close - end) as f64 / 60.0)
            })
            .collect()
    }
}

impl Indicator for SessionBar {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        self.history(&Series::new(series)).pop().flatten()
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let mut out = Vec::with_capacity(series.len());
        let mut cache = RegularCache::new(&self.session, self.interval);
        let mut day: Option<Date> = None;
        let mut count = 0u32;
        for bar in series.iter() {
            let Some((date, _)) = cache.get(bar.timestamp()) else {
                out.push(None);
                continue;
            };
            if day != Some(date) {
                day = Some(date);
                count = 0;
            }
            out.push(Some(f64::from(count)));
            count += 1;
        }
        out
    }
}

impl Indicator for SessionLevels {
    type Output = Levels;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<Levels> {
        self.history(&Series::new(series)).pop().flatten()
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<Levels>> {
        let mut out = Vec::with_capacity(series.len());
        let mut cache = RegularCache::new(&self.session, self.interval);
        let mut day: Option<Date> = None;
        let (mut open, mut high, mut low) = (0.0, 0.0, 0.0);
        // Sum of typical price times volume, total volume, sum of typical
        // prices and their count (for the zero-volume fallback).
        let (mut pv, mut vol, mut tp_sum, mut n) = (0.0f64, 0.0f64, 0.0f64, 0u32);
        for bar in series.iter() {
            let Some((date, _)) = cache.get(bar.timestamp()) else {
                out.push(None);
                continue;
            };
            if day != Some(date) {
                day = Some(date);
                open = bar.open();
                high = bar.high();
                low = bar.low();
                pv = 0.0;
                vol = 0.0;
                tp_sum = 0.0;
                n = 0;
            }
            high = high.max(bar.high());
            low = low.min(bar.low());
            let tp = (bar.high() + bar.low() + bar.close()) / 3.0;
            let v = bar.volume() as f64;
            pv += tp * v;
            vol += v;
            tp_sum += tp;
            n += 1;
            let vwap = if vol > 0.0 {
                pv / vol
            } else {
                tp_sum / f64::from(n)
            };
            out.push(finite(vwap).map(|vwap| Levels {
                open,
                high,
                low,
                vwap,
            }));
        }
        out
    }
}

impl Indicator for OpeningRange {
    type Output = Range;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<Range> {
        self.history(&Series::new(series)).pop().flatten()
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<Range>> {
        let mut out = Vec::with_capacity(series.len());
        let mut cache = RegularCache::new(&self.session, self.interval);
        let mut day: Option<Date> = None;
        let mut range: Option<Range> = None;
        for bar in series.iter() {
            let Some((date, hours)) = cache.get(bar.timestamp()) else {
                out.push(None);
                continue;
            };
            if day != Some(date) {
                day = Some(date);
                range = None;
            }
            let cutoff = hours
                .open
                .saturating_add(i64::from(self.minutes).saturating_mul(60));
            if bar.timestamp() < cutoff {
                range = Some(match range {
                    None => Range {
                        high: bar.high(),
                        low: bar.low(),
                    },
                    Some(r) => Range {
                        high: r.high.max(bar.high()),
                        low: r.low.min(bar.low()),
                    },
                });
                out.push(None);
            } else {
                out.push(range);
            }
        }
        out
    }
}

impl<I: Indicator + std::fmt::Debug> Indicator for Daily<I> {
    type Output = I::Output;

    fn key(&self) -> Option<String> {
        let inner = self.inner.key()?;
        Some(format!(
            "Daily({inner}, {:?}, {:?})",
            self.session, self.interval
        ))
    }

    fn value(&self, series: &[Bar]) -> Option<I::Output> {
        self.history(&Series::new(series)).pop().flatten()
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<I::Output>> {
        let (daily, idx) = daily_bars(series.bars(), &self.session, self.interval);
        let values = self.inner.history(&Series::new(&daily));
        idx.iter()
            .map(|i| values.get((*i)?).copied().flatten())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::Source;
    use crate::indicator::test_util::approx;

    /// A bar with every field given; adjclose is half the close, so that
    /// adjusted values are told apart from raw ones.
    struct Raw {
        ts: i64,
        open: f64,
        high: f64,
        low: f64,
        close: f64,
        volume: u64,
    }

    impl BarData for Raw {
        fn timestamp(&self) -> i64 {
            self.ts
        }
        fn open(&self) -> f64 {
            self.open
        }
        fn high(&self) -> f64 {
            self.high
        }
        fn low(&self) -> f64 {
            self.low
        }
        fn volume(&self) -> u64 {
            self.volume
        }
        fn close(&self) -> f64 {
            self.close
        }
        fn adjclose(&self) -> f64 {
            self.close * 0.5
        }
    }

    fn bar(ts: i64, open: f64, high: f64, low: f64, close: f64, volume: u64) -> Bar {
        Raw {
            ts,
            open,
            high,
            low,
            close,
            volume,
        }
        .to_bar()
    }

    /// UTC seconds of a New York wall-clock time on July `day`, 2024
    /// (EDT, four hours behind UTC).
    fn et(day: u8, hour: u8, minute: u8) -> i64 {
        let date = time::Date::from_calendar_date(2024, time::Month::July, day).unwrap();
        date.with_hms(hour + 4, minute, 0)
            .unwrap()
            .assume_utc()
            .unix_timestamp()
    }

    fn nyse() -> Session {
        Session::nyse()
    }

    fn m5() -> Interval {
        Interval::M5
    }

    /// One session of 5-minute bars: 08:00, then every bar from 09:30 up to
    /// `close_hour`, then 16:30. Prices and volumes grow with the index.
    fn day(d: u8, close_hour: u32) -> Vec<Bar> {
        let mut starts = vec![(8u32, 0u32)];
        let mut m = 9 * 60 + 30;
        while m < close_hour * 60 {
            starts.push((m / 60, m % 60));
            m += 5;
        }
        starts.push((16, 30));
        starts
            .iter()
            .enumerate()
            .map(|(i, &(h, mi))| {
                let base = 100.0 + f64::from(d) + i as f64 * 0.1;
                bar(
                    et(d, h as u8, mi as u8),
                    base - 0.1,
                    base + 0.5,
                    base - 0.5,
                    base + 0.2,
                    1_000 + i as u64 * 10,
                )
            })
            .collect()
    }

    /// July 1 (normal), July 3 (13:00 close), July 5 (normal).
    fn sample() -> Vec<Bar> {
        [day(1, 16), day(3, 13), day(5, 16)].concat()
    }

    /// The value at the bar starting at `ts`.
    fn at<T: Copy>(values: &[Option<T>], bars: &[Bar], ts: i64) -> Option<T> {
        let i = bars.iter().position(|b| b.timestamp() == ts).unwrap();
        values[i]
    }

    fn close_at(bars: &[Bar], ts: i64) -> f64 {
        bars.iter()
            .find(|b| b.timestamp() == ts)
            .map(|b| b.close())
            .unwrap()
    }

    /// Range of the bars starting in 09:30..10:00 on July `d`.
    fn opening(bars: &[Bar], d: u8) -> Range {
        let window = bars
            .iter()
            .filter(|b| b.timestamp() >= et(d, 9, 30) && b.timestamp() < et(d, 10, 0));
        Range {
            high: window
                .clone()
                .map(|b| b.high())
                .fold(f64::NEG_INFINITY, f64::max),
            low: window.map(|b| b.low()).fold(f64::INFINITY, f64::min),
        }
    }

    fn assert_levels(got: Option<Levels>, open: f64, high: f64, low: f64, vwap: f64) {
        let Some(l) = got else {
            panic!("no levels");
        };
        approx(l.open, open);
        approx(l.high, high);
        approx(l.low, low);
        approx(l.vwap, vwap);
    }

    /// `history[i]` must equal `value(&bars[..=i])` for every prefix.
    fn check_prefixes<I>(ind: &I, bars: &[Bar])
    where
        I: Indicator,
        I::Output: PartialEq + std::fmt::Debug,
    {
        let h = ind.history(&Series::new(bars));
        assert_eq!(h.len(), bars.len());
        for (i, v) in h.iter().enumerate() {
            assert_eq!(*v, ind.value(&bars[..=i]), "bar {i}");
        }
    }

    #[test]
    fn minutes_since_open_counts_from_the_open() {
        let bars = sample();
        let ind = MinutesSinceOpen::new(nyse(), m5());
        let h = ind.history(&Series::new(&bars));
        assert_eq!(at(&h, &bars, et(1, 9, 30)), Some(0.0));
        assert_eq!(at(&h, &bars, et(1, 10, 0)), Some(30.0));
        assert_eq!(at(&h, &bars, et(3, 12, 55)), Some(205.0));
        assert_eq!(at(&h, &bars, et(1, 8, 0)), None);
        assert_eq!(at(&h, &bars, et(1, 16, 30)), None);
        assert_eq!(ind.value(&bars[..1]), None);
    }

    #[test]
    fn minutes_to_close_counts_to_the_close() {
        let bars = sample();
        let ind = MinutesToClose::new(nyse(), m5());
        let h = ind.history(&Series::new(&bars));
        assert_eq!(at(&h, &bars, et(1, 15, 55)), Some(0.0));
        assert_eq!(at(&h, &bars, et(1, 15, 0)), Some(55.0));
        assert_eq!(at(&h, &bars, et(3, 12, 55)), Some(0.0));
        assert_eq!(at(&h, &bars, et(1, 16, 30)), None);
        assert_eq!(at(&h, &bars, et(1, 8, 0)), None);
    }

    #[test]
    fn session_bar_counts_regular_bars_and_resets_each_day() {
        let bars = sample();
        let ind = SessionBar::new(nyse(), m5());
        let h = ind.history(&Series::new(&bars));
        assert_eq!(at(&h, &bars, et(1, 9, 30)), Some(0.0));
        assert_eq!(at(&h, &bars, et(1, 9, 35)), Some(1.0));
        assert_eq!(at(&h, &bars, et(1, 15, 55)), Some(77.0));
        assert_eq!(at(&h, &bars, et(3, 9, 30)), Some(0.0));
        assert_eq!(at(&h, &bars, et(3, 12, 55)), Some(41.0));
        assert_eq!(at(&h, &bars, et(5, 9, 30)), Some(0.0));
        assert_eq!(at(&h, &bars, et(5, 8, 0)), None);
        assert_eq!(at(&h, &bars, et(5, 16, 30)), None);
    }

    #[test]
    fn session_bar_counts_bars_not_time() {
        let bars: Vec<Bar> = sample()
            .into_iter()
            .filter(|b| b.timestamp() != et(1, 9, 35))
            .collect();
        let h = SessionBar::new(nyse(), m5()).history(&Series::new(&bars));
        assert_eq!(at(&h, &bars, et(1, 9, 40)), Some(1.0));
    }

    /// Explicit bars: day 1 with volume, day 3 first bar, day 5 with no
    /// volume at all.
    fn levels_bars() -> Vec<Bar> {
        vec![
            bar(et(1, 8, 0), 5.0, 5.0, 5.0, 5.0, 100),
            bar(et(1, 9, 30), 10.0, 12.0, 9.0, 11.0, 100),
            bar(et(1, 9, 35), 11.0, 13.0, 10.5, 12.0, 300),
            bar(et(1, 9, 40), 12.0, 12.5, 8.0, 9.0, 200),
            bar(et(1, 16, 30), 9.0, 9.5, 8.5, 9.0, 100),
            bar(et(3, 9, 30), 20.0, 21.0, 19.0, 20.5, 50),
            bar(et(5, 9, 30), 10.0, 10.0, 10.0, 10.0, 0),
            bar(et(5, 9, 35), 20.0, 20.0, 20.0, 20.0, 0),
        ]
    }

    #[test]
    fn session_levels_track_the_session_so_far() {
        let bars = levels_bars();
        let ind = SessionLevels::new(nyse(), m5());
        let h = ind.history(&Series::new(&bars));
        // Typical prices 32/3, 71/6, 59/6 with volumes 100, 300, 200.
        assert_levels(at(&h, &bars, et(1, 9, 30)), 10.0, 12.0, 9.0, 32.0 / 3.0);
        assert_levels(at(&h, &bars, et(1, 9, 35)), 10.0, 13.0, 9.0, 277.0 / 24.0);
        assert_levels(at(&h, &bars, et(1, 9, 40)), 10.0, 13.0, 8.0, 395.0 / 36.0);
        // Resets on the next session.
        assert_levels(at(&h, &bars, et(3, 9, 30)), 20.0, 21.0, 19.0, 121.0 / 6.0);
        assert_eq!(at(&h, &bars, et(1, 8, 0)), None);
        assert_eq!(at(&h, &bars, et(1, 16, 30)), None);
        check_prefixes(&ind, &bars);
    }

    #[test]
    fn session_levels_use_the_mean_price_without_volume() {
        let bars = levels_bars();
        let h = SessionLevels::new(nyse(), m5()).history(&Series::new(&bars));
        assert_levels(at(&h, &bars, et(5, 9, 30)), 10.0, 10.0, 10.0, 10.0);
        // Mean of typical prices 10 and 20.
        assert_levels(at(&h, &bars, et(5, 9, 35)), 10.0, 20.0, 10.0, 15.0);
    }

    #[test]
    fn opening_range_is_complete_from_its_end() {
        let bars = sample();
        let ind = OpeningRange::new(nyse(), m5(), 30);
        let h = ind.history(&Series::new(&bars));
        for ts in [et(1, 9, 30), et(1, 9, 55)] {
            assert_eq!(at(&h, &bars, ts), None);
        }
        assert_eq!(at(&h, &bars, et(1, 10, 0)), Some(opening(&bars, 1)));
        assert_eq!(at(&h, &bars, et(1, 10, 5)), Some(opening(&bars, 1)));
        assert_eq!(at(&h, &bars, et(3, 9, 55)), None);
        assert_eq!(at(&h, &bars, et(3, 10, 0)), Some(opening(&bars, 3)));
        assert_eq!(at(&h, &bars, et(1, 16, 30)), None);
        assert_eq!(at(&h, &bars, et(1, 8, 0)), None);
        check_prefixes(&ind, &bars);
    }

    #[test]
    fn daily_reads_the_last_closed_session() {
        let bars = sample();
        let ind = Daily::new(Source::Close, nyse(), m5());
        let h = ind.history(&Series::new(&bars));
        let day1 = close_at(&bars, et(1, 15, 55));
        let day3 = close_at(&bars, et(3, 12, 55));
        // Nothing has closed yet on day 1; the session is still open.
        assert_eq!(at(&h, &bars, et(1, 8, 0)), None);
        assert_eq!(at(&h, &bars, et(1, 9, 30)), None);
        assert_eq!(at(&h, &bars, et(1, 15, 55)), None);
        // Day 1 has closed by its 16:30 bar.
        assert_eq!(at(&h, &bars, et(1, 16, 30)), Some(day1));
        assert_eq!(at(&h, &bars, et(3, 8, 0)), Some(day1));
        assert_eq!(at(&h, &bars, et(3, 9, 30)), Some(day1));
        // Day 3 closes at 13:00.
        assert_eq!(at(&h, &bars, et(3, 12, 55)), Some(day1));
        assert_eq!(at(&h, &bars, et(3, 16, 30)), Some(day3));
        assert_eq!(at(&h, &bars, et(5, 9, 30)), Some(day3));
        check_prefixes(&ind, &bars);
    }

    #[test]
    fn daily_bars_aggregate_regular_bars_only() {
        let bars = sample();
        let (daily, idx) = daily_bars(&bars, &nyse(), m5());
        assert_eq!(daily.len(), 3);
        let regular: Vec<Bar> = bars
            .iter()
            .filter(|b| b.timestamp() >= et(1, 9, 30) && b.timestamp() < et(1, 16, 0))
            .copied()
            .collect();
        let first = daily[0];
        assert_eq!(
            first.timestamp(),
            time::macros::datetime!(2024-07-01 00:00)
                .assume_utc()
                .unix_timestamp()
        );
        assert_eq!(first.open(), regular[0].open());
        assert_eq!(
            first.high(),
            regular
                .iter()
                .map(|b| b.high())
                .fold(f64::NEG_INFINITY, f64::max)
        );
        assert_eq!(
            first.low(),
            regular
                .iter()
                .map(|b| b.low())
                .fold(f64::INFINITY, f64::min)
        );
        assert_eq!(first.close(), regular[regular.len() - 1].close());
        assert_eq!(first.adjclose(), regular[regular.len() - 1].adjclose());
        assert_eq!(
            first.volume(),
            regular.iter().map(|b| b.volume()).sum::<u64>()
        );
        assert_eq!(at(&idx, &bars, et(1, 8, 0)), None);
        assert_eq!(at(&idx, &bars, et(1, 9, 30)), None);
        assert_eq!(at(&idx, &bars, et(1, 16, 30)), Some(0));
        assert_eq!(at(&idx, &bars, et(3, 9, 30)), Some(0));
        assert_eq!(at(&idx, &bars, et(3, 16, 30)), Some(1));
        assert_eq!(at(&idx, &bars, et(5, 9, 30)), Some(1));
    }

    #[test]
    fn history_matches_value_on_every_prefix() {
        let bars = sample();
        check_prefixes(&MinutesSinceOpen::new(nyse(), m5()), &bars);
        check_prefixes(&MinutesToClose::new(nyse(), m5()), &bars);
        check_prefixes(&SessionBar::new(nyse(), m5()), &bars);
        check_prefixes(&SessionLevels::new(nyse(), m5()), &bars);
        check_prefixes(&OpeningRange::new(nyse(), m5(), 30), &bars);
        check_prefixes(&Daily::new(Source::Close, nyse(), m5()), &bars);
    }
}
