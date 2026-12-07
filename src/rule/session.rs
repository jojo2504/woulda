//! Intraday position rules from the exchange clock: [`FlatBefore`] closes
//! positions before a time of day or before every session's close, and
//! [`InSession`] holds on regular-session bars, or within a time window.

use std::ops::ControlFlow;

use time::Time;

use crate::backtest::ctx::{Ctx, View};
use crate::calendar::Session;
use crate::data::{BarData, Interval};
use crate::rule::{Payable, Rule, Stop};

/// When [`FlatBefore`] closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlatTime {
    /// Filled by each session's last regular bar: the close goes in on the
    /// second-to-last regular bar (early closes included) and fills at the
    /// last bar's open.
    Close,
    /// From the first bar of the day that ends at or after this local
    /// time: the close fills at the next bar's open.
    At(Time),
}

/// Cancels the ticker's open orders and closes its position once the
/// session reaches [`FlatTime`], on every bar until the next session.
/// Compose it first, `FlatBefore::close(..).also(strategy)`, and keep the
/// strategy from entering late with [`InSession`] or
/// [`FlatBefore::is_late`].
#[derive(Debug, Clone, PartialEq)]
pub struct FlatBefore {
    session: Session,
    interval: Interval,
    time: FlatTime,
}

impl FlatBefore {
    /// Flat by every session's close, see [`FlatTime::Close`].
    pub fn close(session: Session, interval: Interval) -> Self {
        Self {
            session,
            interval,
            time: FlatTime::Close,
        }
    }

    /// Flat from local time `at`, see [`FlatTime::At`].
    pub fn at(session: Session, interval: Interval, at: Time) -> Self {
        Self {
            session,
            interval,
            time: FlatTime::At(at),
        }
    }

    /// Whether a bar starting at `ts` is at or past the flat time of its
    /// session: for [`FlatTime::Close`], its end plus one interval reaches
    /// the session's close (it is the second-to-last regular bar or later);
    /// for [`FlatTime::At`], its end reaches `at`. Bars on non-trading days
    /// and before the open are never late; extended-hours bars after the
    /// close are late.
    pub fn is_late(&self, ts: i64) -> bool {
        let date = self.session.local_date(ts);
        let Some(hours) = self.session.hours(date) else {
            return false;
        };
        if ts < hours.open {
            return false;
        }
        let secs = self.interval.seconds();
        let end = ts.saturating_add(secs);
        match self.time {
            FlatTime::Close => end.saturating_add(secs) >= hours.close,
            FlatTime::At(at) => {
                // The end is on a later date only when the bar crosses midnight.
                self.session.local_date(end) > date
                    || self.session.local_minute(end) >= minute_of(at)
            }
        }
    }
}

/// Minutes after local midnight of `t` (seconds ignored).
fn minute_of(t: Time) -> u16 {
    u16::from(t.hour()) * 60 + u16::from(t.minute())
}

impl Payable for FlatBefore {
    type State = ();

    fn execute(&self, ctx: &mut Ctx<'_>, _state: &mut ()) -> ControlFlow<Stop> {
        let Some(bar) = ctx.bar() else {
            return ControlFlow::Continue(());
        };
        if self.is_late(bar.timestamp()) {
            ctx.cancel_all();
            if ctx.portfolio().position(ctx.ticker()).quantity() != 0.0 {
                ctx.close_position();
            }
        }
        ControlFlow::Continue(())
    }
}

/// Holds on bars inside the regular session, optionally only those
/// starting in `[from, to)` local time.
#[derive(Debug, Clone, PartialEq)]
pub struct InSession {
    session: Session,
    interval: Interval,
    window: Option<(Time, Time)>,
}

impl InSession {
    /// Bars wholly inside the regular session.
    pub fn regular(session: Session, interval: Interval) -> Self {
        Self {
            session,
            interval,
            window: None,
        }
    }

    /// Regular bars whose start is in `[from, to)` local time.
    pub fn between(session: Session, interval: Interval, from: Time, to: Time) -> Self {
        Self {
            session,
            interval,
            window: Some((from, to)),
        }
    }

    /// Whether a bar starting at `ts` passes.
    pub fn passes(&self, ts: i64) -> bool {
        if !self.session.is_regular(ts, self.interval.seconds()) {
            return false;
        }
        match self.window {
            None => true,
            Some((from, to)) => {
                let minute = self.session.local_minute(ts);
                minute_of(from) <= minute && minute < minute_of(to)
            }
        }
    }
}

impl Rule for InSession {
    type State = ();

    fn holds(&self, view: &View<'_>, _state: &mut ()) -> bool {
        view.series()
            .last()
            .is_some_and(|b| self.passes(b.timestamp()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backtest::Engine;
    use crate::backtest::config::{Config, DateRange, Fee, FeeKind};
    use crate::data::test_bar;
    use time::OffsetDateTime;

    /// Payable from a closure, no state.
    struct FnPay<F>(F);

    impl<F: Fn(&mut Ctx) -> ControlFlow<Stop>> Payable for FnPay<F> {
        type State = ();
        fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
            (self.0)(ctx)
        }
    }

    fn nyse() -> Session {
        Session::nyse()
    }

    fn m5() -> Interval {
        Interval::M5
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

    /// Regular 5-minute bars of July `day` up to `close_hour`, then one
    /// extended-hours bar at 16:30.
    fn session_bars(day: u8, close_hour: u32) -> Vec<crate::data::Bar> {
        let mut out = Vec::new();
        let mut m = 9 * 60 + 30;
        while m < close_hour * 60 {
            out.push(test_bar(
                et(day, (m / 60) as u8, (m % 60) as u8),
                10.0,
                11.0,
                9.0,
                10.5,
            ));
            m += 5;
        }
        out.push(test_bar(et(day, 16, 30), 10.0, 11.0, 9.0, 10.5));
        out
    }

    #[test]
    fn flat_at_close_is_late_on_the_second_to_last_bar() {
        let f = FlatBefore::close(nyse(), m5());
        // 2024-07-01: the close is 16:00, so 15:50 (ends 15:55, plus one
        // interval reaches 16:00) is late and 15:45 is not.
        assert!(f.is_late(et(1, 15, 50)));
        assert!(!f.is_late(et(1, 15, 45)));
        // Extended hours after the close are late; before the open, not.
        assert!(f.is_late(et(1, 16, 30)));
        assert!(!f.is_late(et(1, 8, 0)));
        // Saturday is not a trading day.
        assert!(!f.is_late(et(6, 10, 0)));
    }

    #[test]
    fn flat_at_close_follows_early_closes() {
        let f = FlatBefore::close(nyse(), m5());
        // 2024-07-03 closes at 13:00.
        assert!(f.is_late(et(3, 12, 50)));
        assert!(!f.is_late(et(3, 12, 45)));
        assert!(f.is_late(et(3, 16, 30)));
    }

    #[test]
    fn flat_at_time_is_late_once_the_bar_ends_at_it() {
        let f = FlatBefore::at(nyse(), m5(), time::macros::time!(15:00));
        assert!(f.is_late(et(1, 14, 55)));
        assert!(!f.is_late(et(1, 14, 50)));
        assert!(f.is_late(et(1, 15, 30)));
        assert!(!f.is_late(et(1, 8, 0)));
        assert!(!f.is_late(et(6, 15, 30)));
    }

    #[test]
    fn in_session_regular_needs_the_whole_bar_inside_hours() {
        let r = InSession::regular(nyse(), m5());
        assert!(r.passes(et(1, 9, 30)));
        assert!(!r.passes(et(1, 9, 25)));
        assert!(r.passes(et(1, 15, 55)));
        assert!(!r.passes(et(1, 16, 0)));
        assert!(!r.passes(et(1, 16, 30)));
        assert!(!r.passes(et(6, 10, 0)));
    }

    #[test]
    fn in_session_between_uses_a_half_open_window() {
        let w = InSession::between(
            nyse(),
            m5(),
            time::macros::time!(9:30),
            time::macros::time!(12:30),
        );
        assert!(w.passes(et(1, 12, 25)));
        assert!(!w.passes(et(1, 12, 30)));
        assert!(w.passes(et(1, 9, 30)));
        assert!(!w.passes(et(1, 9, 25)));
    }

    #[test]
    fn flat_before_close_ends_every_day_flat() {
        let clock = nyse();
        // Buys one share on the first bar of each day, when flat.
        let buy_first_bar = {
            let clock = clock.clone();
            FnPay(move |ctx: &mut Ctx| {
                let Some(bar) = ctx.bar() else {
                    return ControlFlow::Continue(());
                };
                let today = clock.local_date(bar.timestamp());
                let first = ctx
                    .series()
                    .iter()
                    .rev()
                    .nth(1)
                    .is_none_or(|prev| clock.local_date(prev.timestamp()) != today);
                let flat = ctx.portfolio().position(ctx.ticker()).quantity() == 0.0;
                if first && flat {
                    _ = ctx.buy(1.0);
                }
                ControlFlow::Continue(())
            })
        };
        let rule = FlatBefore::close(clock.clone(), m5()).also(buy_first_bar);
        let range = DateRange::new(
            OffsetDateTime::from_unix_timestamp(et(1, 0, 0)).unwrap(),
            OffsetDateTime::from_unix_timestamp(et(5, 0, 0)).unwrap(),
        )
        .unwrap();
        let cfg = Config::new(vec!["A"], Fee(FeeKind::Constant(0.0)), range, Interval::M5)
            .with_cash(1_000.0);
        let bars = [
            session_bars(1, 16),
            session_bars(2, 16),
            session_bars(3, 13),
        ]
        .concat();
        let mut e = Engine::new(cfg, rule);
        e.add_data("A", bars).unwrap();
        let r = e.run().unwrap();
        // One round trip per day, each closed the same local day.
        assert_eq!(r.trades.len(), 3);
        for t in &r.trades {
            let exit = t.exit_time.unwrap();
            assert_eq!(clock.local_date(exit), clock.local_date(t.entry_time));
        }
    }
}
