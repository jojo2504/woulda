//! Position sizing helpers: `buy_value`, `buy_percent`, `target_percent`,
//! `shares_for`, `risk_size`, and fractional shares. Here, a monthly
//! rebalance to 60% / 40% between two tickers.
//!
//! `cargo run --example sizing`

mod common;

use std::ops::ControlFlow;

use common::{daily, walk};
use time::OffsetDateTime;
use woulda::{
    backtest::{Ctx, Engine},
    rule::{Payable, State, Stop},
};

/// Keeps each ticker at its target weight, rebalanced on the first bar of
/// every month.
#[derive(Debug, Clone, Copy)]
struct Rebalance;

#[derive(Default)]
struct Month(Option<time::Month>);
impl State for Month {}

impl Payable for Rebalance {
    type State = Month;

    fn execute(&self, ctx: &mut Ctx, last: &mut Month) -> ControlFlow<Stop> {
        let month = OffsetDateTime::from_unix_timestamp(ctx.timestamp())
            .unwrap()
            .month();
        if last.0 == Some(month) {
            return ControlFlow::Continue(());
        }
        last.0 = Some(month);
        let weight = if ctx.ticker_name() == "STOCKS" {
            0.6
        } else {
            0.4
        };
        // A market order for the difference: buys or sells, or nothing.
        ctx.target_percent(weight);
        ControlFlow::Continue(())
    }
}

/// Shows the other helpers once, on the first bar.
#[derive(Debug, Clone, Copy)]
struct Show;

impl Payable for Show {
    type State = ();

    fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
        if ctx.series().len() == 1 && ctx.ticker_name() == "STOCKS" {
            let t = ctx.ticker();
            println!("shares for 1000:          {}", ctx.shares_for(t, 1_000.0));
            println!("risk 100 with a 2.5 stop: {}", ctx.risk_size(100.0, 2.5));
            // `buy_value(1000.0)` and `buy_percent(0.1)` would buy now; they
            // return `None` when the size rounds to nothing.
        }
        ControlFlow::Continue(())
    }
}

fn main() {
    let config = daily(&["STOCKS", "BONDS"], 365)
        .with_cash(10_000.0)
        .with_fractional_shares(true); // sizes are not rounded to whole shares
    let mut engine = Engine::new(config, Show.also(Rebalance));
    engine.add_data("STOCKS", walk(31, 365, 50.0)).unwrap();
    engine.add_data("BONDS", walk(32, 365, 20.0)).unwrap();
    let result = engine.run().unwrap();

    let p = &result.portfolio;
    let equity = p.equity();
    for (i, name) in ["STOCKS", "BONDS"].iter().enumerate() {
        let pos = &p.positions()[i];
        println!(
            "{name:<6} {:>9.3} shares, {:>5.1}% of equity",
            pos.quantity(),
            100.0 * pos.market_value() / equity
        );
    }
    println!("{} rebalancing fills", result.fills.len());
}
