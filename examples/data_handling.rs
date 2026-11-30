//! Data handling: the date range, warm-up history for indicators, and what
//! happens to bad bars (strict: refuse to run; lenient: drop and report).
//!
//! - Timestamps are snapped to the interval grid (daily bars to 00:00 UTC).
//! - The range is `[start, end)`: a bar at `end` is not simulated.
//! - Warm-up bars feed indicators; no rule runs and nothing fills on them.
//! - Today's unfinished bar is dropped.
//!
//! `cargo run --example data_handling`

mod common;

use std::ops::ControlFlow;

use common::{START, bar_at, day, walk};
use time::Duration;
use woulda::{
    backtest::{
        Config, Ctx, Engine,
        config::{DataPolicy, DateRange, Fee, FeeKind, Warmup},
    },
    data::{Bar, Interval},
    indicator::{Indicator, average::Sma},
    rule::{Payable, Stop},
};

/// Prints the first bar a rule runs on, and whether SMA(50) is ready.
#[derive(Debug, Clone, Copy)]
struct FirstBar;

impl Payable for FirstBar {
    type State = ();
    fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
        if ctx.portfolio().cash() > 0.0
            && ctx.pending_orders().next().is_none()
            && !ctx.portfolio().holds(ctx.ticker())
        {
            let first = (ctx.timestamp() - day(0)) / common::DAY;
            println!(
                "  first rule call: day {first}, {} bars visible, SMA(50) = {:?}",
                ctx.series().len(),
                Sma::new(50)
                    .value(ctx.series())
                    .map(|v| (v * 100.0).round() / 100.0)
            );
            ctx.buy(1.0); // so the next calls stay quiet
        }
        ControlFlow::Continue(())
    }
}

fn config(warmup: Warmup) -> Config {
    // Trade from day 100 to day 200 of the data.
    let range = DateRange::new(START + Duration::days(100), START + Duration::days(200)).unwrap();
    Config::new(["X"], Fee(FeeKind::Constant(0.0)), range, Interval::D1).with_warmup(warmup)
}

fn main() {
    let bars = walk(3, 300, 100.0);

    for (label, warmup) in [
        ("no warm-up", Warmup::None),
        ("60 bars", Warmup::Bars(60)),
        ("30 days", Warmup::Duration(Duration::days(30))),
    ] {
        println!("{label}:");
        let mut engine = Engine::new(config(warmup), FirstBar);
        engine.add_data("X", bars.clone()).unwrap();
        engine.run().unwrap();
    }

    // Bad bars: a high below the low, and a duplicate of a day.
    let mut bad: Vec<Bar> = walk(3, 300, 100.0);
    bad[150] = bar_at(day(150), 10.0, 9.0, 11.0, 10.0);
    // 15:30 UTC on day 160: snapped to day 160, which is already there.
    bad.push(bar_at(day(160) + 15 * 3_600 + 1_800, 1.0, 1.0, 1.0, 1.0));

    let mut strict = Engine::new(config(Warmup::None), FirstBar);
    strict.add_data("X", bad.clone()).unwrap();
    println!("strict:  {:?}", strict.run().err());

    let lenient_config = config(Warmup::None).with_data_policy(DataPolicy::Lenient);
    let mut lenient = Engine::new(lenient_config, FirstBar);
    lenient.add_data("X", bad).unwrap();
    let result = lenient.run().unwrap();
    for w in &result.data_warnings {
        println!(
            "lenient: dropped {} at day {}: {}",
            w.ticker,
            (w.timestamp - day(0)) / common::DAY,
            w.issue
        );
    }
}
