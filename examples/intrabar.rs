//! Resolving what happened inside a bar with finer bars. With daily bars
//! alone, the engine assumes every price hit its daily low at the same
//! time. Hourly bars show when each low really happened.
//!
//! With `fetch_data`, the engine tries to download the finer bars from
//! Yahoo (1-hour bars go back about 2 years). Bars without finer data, or
//! whose finer bars miss the daily low or high, fall back to the worst case.
//!
//! `cargo run --example intrabar`

mod common;

use std::ops::ControlFlow;

use common::{bar, bar_at, daily, day};
use woulda::{
    backtest::{Ctx, Engine, config::Margin},
    data::{Bar, Interval},
    result::Event,
    rule::{Payable, Stop},
};

/// Buys 100 shares of each ticker on the first bar (2x leverage).
#[derive(Debug, Clone, Copy)]
struct BuyBoth;

impl Payable for BuyBoth {
    type State = ();
    fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
        if ctx.series().len() == 1 {
            ctx.buy(100.0);
        }
        ControlFlow::Continue(())
    }
}

/// Hourly bars of day 2: a dip to 6 during hour `dip`, flat otherwise.
fn hours(dip: i64) -> Vec<Bar> {
    (0..3)
        .map(|h| {
            let t = day(2) + h * 3_600;
            match h.cmp(&dip) {
                std::cmp::Ordering::Less => bar_at(t, 10.0, 10.0, 10.0, 10.0),
                std::cmp::Ordering::Equal => bar_at(t, 10.0, 10.0, 6.0, 9.0),
                std::cmp::Ordering::Greater => bar_at(t, 9.0, 9.0, 9.0, 9.0),
            }
        })
        .collect()
}

fn run(with_hours: bool) {
    // Both tickers dip to 6 on day 2. Both at 6 at once breaks the account;
    // one at a time does not.
    let daily_bars = || {
        vec![
            bar(0, 10.0, 10.0, 10.0, 10.0),
            bar(1, 10.0, 10.0, 10.0, 10.0),
            bar(2, 10.0, 10.0, 6.0, 9.0),
            bar(3, 9.0, 9.0, 9.0, 9.0),
        ]
    };
    let mut config = daily(&["A", "B"], 4)
        .with_cash(1_000.0)
        .with_margin(Margin::reg_t());
    if with_hours {
        config = config.with_intrabar(Interval::H1);
    }
    let mut engine = Engine::new(config, BuyBoth);
    engine.add_data("A", daily_bars()).unwrap();
    engine.add_data("B", daily_bars()).unwrap();
    // A dips in hour 0, B in hour 1.
    engine.add_intrabar_data("A", hours(0)).unwrap();
    engine.add_intrabar_data("B", hours(1)).unwrap();
    let result = engine.run().unwrap();

    let calls: Vec<_> = result
        .events
        .iter()
        .filter_map(|e| match e {
            Event::MarginCall { resolved, .. } => Some(*resolved),
            _ => None,
        })
        .collect();
    println!(
        "finer bars: {with_hours:<5}  margin calls: {}  (resolved by finer bars: {:?})  equity at the end: {:.2}",
        calls.len(),
        calls,
        result.portfolio.equity()
    );
}

fn main() {
    run(false);
    run(true);
}
