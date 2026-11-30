//! Margin accounts: leverage, short selling, interest and borrow fees, the
//! liquidation price, and margin calls with a liquidation penalty and
//! partial liquidation.
//!
//! During a bar, each price is assumed to move from its open to its worst
//! level (low for longs, high for shorts). The engine finds when the
//! account reaches maintenance and closes positions at that moment's
//! price, or at the open if the bar gapped past it.
//!
//! `cargo run --example margin`

mod common;

use std::ops::ControlFlow;

use common::{bar, daily};
use woulda::{
    backtest::{Ctx, Engine, config::Margin},
    result::Event,
    rule::{Payable, Stop},
};

/// 150% long LONG and 50% short SHORT on the first bar; prints the
/// liquidation price of LONG every 10 bars.
#[derive(Debug, Clone, Copy)]
struct Levered;

impl Payable for Levered {
    type State = ();

    fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
        let n = ctx.series().len();
        let long = ctx.ticker_name() == "LONG";
        if n == 1 {
            ctx.target_percent(if long { 1.5 } else { -0.5 });
        } else if long && n.is_multiple_of(10) {
            println!(
                "day {n:>2}: equity {:>9.2}, LONG liquidates at {:?}",
                ctx.portfolio().equity(),
                ctx.liquidation_price(ctx.ticker())
                    .map(|p| (p * 100.0).round() / 100.0)
            );
        }
        ControlFlow::Continue(())
    }
}

fn run(partial: bool) {
    // LONG drifts down, then crashes on day 45; SHORT drifts up.
    let long: Vec<_> = (0..60)
        .map(|d| {
            let p = 100.0 - d as f64 * 0.4;
            if d == 45 {
                bar(d, p, p, p * 0.6, p * 0.7)
            } else {
                bar(d, p, p + 0.5, p - 0.5, p)
            }
        })
        .collect();
    let short: Vec<_> = (0..60)
        .map(|d| {
            let p = 50.0 + d as f64 * 0.2;
            bar(d, p, p + 0.3, p - 0.3, p)
        })
        .collect();

    let margin = Margin::reg_t() // 50% initial, 25% maintenance
        .with_interest_rate(0.06) // on borrowed cash
        .with_borrow_rate(0.02); // on the value shorted
    let config = daily(&["LONG", "SHORT"], 60)
        .with_cash(10_000.0)
        .with_margin(margin)
        .with_liquidation_penalty(0.01) // 1% of what is liquidated
        .with_partial_liquidation(partial);
    let mut engine = Engine::new(config, Levered);
    engine.add_data("LONG", long).unwrap();
    engine.add_data("SHORT", short).unwrap();
    let result = engine.run().unwrap();

    for event in &result.events {
        match event {
            Event::MarginCall {
                equity,
                requirement,
                intrabar,
                ..
            } => println!(
                "margin call (during the bar: {intrabar}): equity fell to the maintenance requirement, {equity:.2} = {requirement:.2}"
            ),
            Event::Liquidation {
                ticker,
                quantity,
                price,
                penalty,
                ..
            } => println!(
                "  liquidated {quantity} of {} at {price:.2}, penalty {penalty:.2}",
                ["LONG", "SHORT"][ticker.index()]
            ),
            _ => {}
        }
    }
    println!(
        "end: equity {:.2}, LONG {} held, SHORT {} held\n",
        result.portfolio.equity(),
        result.portfolio.positions()[0].quantity(),
        result.portfolio.positions()[1].quantity()
    );
}

fn main() {
    println!("== Full liquidation");
    run(false);
    println!("== Partial liquidation: largest losers first, only as needed");
    run(true);
}
