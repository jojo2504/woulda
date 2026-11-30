//! Bracket orders: an entry with a take profit and a stop loss attached.
//! Once the entry fills, both exits are placed; when one fills, the other
//! is cancelled. If both could fill on one bar, the stop loss wins.
//!
//! `cargo run --example brackets`

mod common;

use std::ops::ControlFlow;

use common::{daily, walk};
use woulda::{
    backtest::{
        Ctx, Engine,
        order::{Bracket, Order, OrderKind, Side, Trail, UnfilledReason},
    },
    indicator::{Indicator, average::Sma},
    metrics::Metrics,
    rule::{Payable, Rule, Stop},
};

/// Buys 20% of the equity with a 6% take profit and a 3% trailing stop.
#[derive(Debug, Clone, Copy)]
struct EnterBracket;

impl Payable for EnterBracket {
    type State = ();

    fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
        let ticker = ctx.ticker();
        if ctx.portfolio().holds(ticker) || ctx.pending_orders().next().is_some() {
            return ControlFlow::Break(Stop::Fail);
        }
        let Some(close) = ctx.bar().map(woulda::data::BarData::close) else {
            return ControlFlow::Break(Stop::Fail);
        };
        let quantity = ctx.shares_for(ticker, ctx.portfolio().equity() * 0.2);
        if quantity < 1.0 {
            return ControlFlow::Break(Stop::Fail);
        }
        ctx.submit_bracket(Bracket {
            entry: Order::market(ticker, Side::Buy, quantity),
            take_profit: Some(OrderKind::Limit {
                price: close * 1.06,
            }),
            stop_loss: Some(OrderKind::TrailingStop {
                offset: Trail::Percent(0.03),
            }),
        });
        ControlFlow::Continue(())
    }
}

fn main() {
    let strategy = Sma::new(5).crosses_above(Sma::new(20)).then(EnterBracket);
    let mut engine = Engine::new(daily(&["X"], 500), strategy);
    engine.add_data("X", walk(5, 500, 100.0)).unwrap();
    let result = engine.run().unwrap();

    let siblings = result
        .unfilled
        .iter()
        .filter(|u| u.reason == UnfilledReason::BracketSibling)
        .count();
    println!(
        "{} round trips, {siblings} exits cancelled by their sibling",
        result.trades.len()
    );
    for t in result.trades.iter().take(10) {
        println!(
            "  entry {:.2} -> exit {:?}  {:+.2}%",
            t.entry_price,
            t.exit_price.map(|p| (p * 100.0).round() / 100.0),
            t.return_pct() * 100.0
        );
    }
    println!("{}", Metrics::compute(&result, 0.0));
}
