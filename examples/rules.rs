//! Rules (conditions) and payables (actions): combining them, writing a
//! rule with per-ticker state, and stopping an action with `Stop`.
//!
//! - `a.and(b)`, `a.or(b)`, `a.not()` combine rules.
//! - `rule.then(payable)` runs the payable where the rule holds.
//! - `p.also(q)` runs payables one after the other.
//!
//! `cargo run --example rules`

mod common;

use std::ops::ControlFlow;

use common::{BuyPercent, ExitAll, daily, walk};
use time::{OffsetDateTime, Weekday};
use woulda::{
    backtest::{Ctx, Engine, View},
    data::BarData,
    indicator::{Indicator, Series, Source, average::Sma, momentum::Rsi},
    rule::{Payable, Rule, Stop},
};

/// Rule without state: holds on one day of the week.
#[derive(Debug, Clone, Copy)]
struct On(Weekday);

impl Rule for On {
    type State = ();

    fn holds(&self, view: &View<'_>, _: &mut ()) -> bool {
        OffsetDateTime::from_unix_timestamp(view.timestamp()).is_ok_and(|t| t.weekday() == self.0)
    }
}

/// Rule with state: the close made a new `period`-bar high. The flags are
/// computed once per ticker in `prepare`, then read in O(1).
#[derive(Debug, Clone, Copy)]
struct NewHigh(usize);

#[derive(Default)]
struct Flags(Vec<bool>);
impl woulda::rule::State for Flags {}

impl Rule for NewHigh {
    type State = Flags;

    fn prepare(&self, series: &Series<'_>, state: &mut Flags) {
        // Bar i may only depend on bars 0..=i: no look-ahead.
        state.0 = (0..series.len())
            .map(|i| {
                let start = (i + 1).saturating_sub(self.0);
                let best = series[start..i]
                    .iter()
                    .map(|b| b.close())
                    .fold(f64::MIN, f64::max);
                i >= self.0 && series[i].close() > best
            })
            .collect();
    }

    fn holds(&self, view: &View<'_>, state: &mut Flags) -> bool {
        let i = view.series().len() - 1;
        state.0.get(i).copied().unwrap_or(false)
    }

    // Known in advance: the engine skips bars where it fails.
    fn known(&self, state: &Flags, i: usize) -> Option<bool> {
        state.0.get(i).copied()
    }
}

/// Payable that vetoes the whole step for its ticker: every order of this
/// step is withdrawn and the actions after it do not run.
#[derive(Debug, Clone, Copy)]
struct NoTradingOnFridays;

impl Payable for NoTradingOnFridays {
    type State = ();

    fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
        let friday = OffsetDateTime::from_unix_timestamp(ctx.timestamp())
            .is_ok_and(|t| t.weekday() == Weekday::Friday);
        if friday {
            ControlFlow::Break(Stop::Veto)
        } else {
            ControlFlow::Continue(())
        }
    }
}

fn main() {
    let uptrend = Source::Close.above(Sma::new(100));
    let pullback = Rsi::default()
        .below(45.0)
        .or(Source::Close.below(Sma::new(20)));
    let not_monday = On(Weekday::Monday).not();

    let entry = uptrend
        .and(pullback.or(NewHigh(50)))
        .and(not_monday)
        .then(BuyPercent(1.0));
    let exit = Source::Close.below(Sma::new(100)).then(ExitAll);
    // The veto runs first: on Fridays nothing after it runs.
    let strategy = NoTradingOnFridays.also(entry).also(exit);

    let mut engine = Engine::new(daily(&["X"], 500), strategy);
    engine.add_data("X", walk(11, 500, 100.0)).unwrap();
    let result = engine.run().unwrap();
    for f in &result.fills {
        let date = OffsetDateTime::from_unix_timestamp(f.timestamp).unwrap();
        // Orders decided on a Friday would fill on the next bar: none were.
        println!(
            "{} {:?} {:?} {:.0}",
            date.date(),
            date.weekday(),
            f.side,
            f.quantity
        );
    }
}
