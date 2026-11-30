//! Futures (feature `futures`): contract multiplier, exchange margins per
//! contract, per-contract commissions, and liquidation. Cash only moves by
//! profit and loss and fees: the notional is never paid.
//!
//! `cargo run --example futures --features futures`

mod common;

use std::ops::ControlFlow;

use common::{bar, daily};
use woulda::{
    backtest::{
        Ctx, Engine,
        config::{Fee, FeeKind},
        instrument::{Future, Instrument, MarginRate},
    },
    result::Event,
    rule::{Payable, Stop},
};

/// Buys 2 contracts on the first bar.
#[derive(Debug, Clone, Copy)]
struct Long2;

impl Payable for Long2 {
    type State = ();
    fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
        match ctx.series().len() {
            1 => {
                ctx.buy(2.0);
            }
            2 => println!(
                "liquidation price {:.2?}, multiplier {}",
                ctx.liquidation_price(ctx.ticker()),
                ctx.multiplier(ctx.ticker())
            ),
            _ => {}
        }
        ControlFlow::Continue(())
    }
}

fn main() {
    // E-mini S&P 500: 50 per point, 12,000 initial and 11,000 maintenance
    // margin per contract.
    let es = Future::new(
        50.0,
        MarginRate::PerContract(12_000.0),
        MarginRate::PerContract(11_000.0),
    );
    let bars = vec![
        bar(0, 5_000.0, 5_010.0, 4_990.0, 5_000.0),
        bar(1, 5_000.0, 5_020.0, 4_995.0, 5_015.0),
        bar(2, 5_015.0, 5_030.0, 4_980.0, 4_990.0),
        bar(3, 4_990.0, 4_995.0, 4_900.0, 4_920.0), // sell-off
        bar(4, 4_920.0, 4_930.0, 4_910.0, 4_925.0),
    ];
    let config = daily(&["ES"], 5)
        .with_cash(30_000.0)
        .with_instrument("ES", Instrument::Future(es))
        .with_fee(Fee(FeeKind::PerUnit(2.25))) // per contract
        .with_liquidation_penalty(0.0005);
    let mut engine = Engine::new(config, Long2);
    engine.add_data("ES", bars).unwrap();
    let result = engine.run().unwrap();

    for e in &result.events {
        if let Event::Liquidation {
            quantity,
            price,
            penalty,
            ..
        } = e
        {
            println!("liquidated {quantity} contracts at {price:.2}, penalty {penalty:.2}");
        }
    }
    common::print_fills(&result, &["ES"]);
    println!(
        "cash {:.2}, trade P&L {:.2}",
        result.portfolio.cash(),
        result.trades[0].pnl
    );
}
