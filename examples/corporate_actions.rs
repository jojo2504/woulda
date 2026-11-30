//! Dividends, splits and delistings. Yahoo data comes with its dividends
//! (`fetch_data` adds them); for your own data, add them yourself.
//!
//! - Dividend: longs receive it, shorts pay it, on the ex-date.
//! - Split: positions and open orders are adjusted. Only for unadjusted
//!   prices (Yahoo prices already include splits).
//! - Delisting: the position closes at the given price, open orders are
//!   cancelled, later bars are ignored.
//!
//! `cargo run --example corporate_actions`

mod common;

use std::ops::ControlFlow;

use common::{bar, daily, day};
use woulda::{
    backtest::{Ctx, Engine},
    data::{CorporateAction, CorporateActionKind},
    result::Event,
    rule::{Payable, Stop},
};

#[derive(Debug, Clone, Copy)]
struct BuyFirstBar;

impl Payable for BuyFirstBar {
    type State = ();
    fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
        if ctx.series().len() == 1 {
            ctx.buy(10.0);
        }
        ControlFlow::Continue(())
    }
}

fn main() {
    // Unadjusted prices: the split on day 5 divides the price by 4.
    let acme: Vec<_> = (0..10)
        .map(|d| {
            let p = if d < 5 { 200.0 } else { 50.0 };
            bar(d, p, p, p, p)
        })
        .collect();
    let gone: Vec<_> = (0..10).map(|d| bar(d, 20.0, 20.0, 20.0, 20.0)).collect();

    let mut engine = Engine::new(daily(&["ACME", "GONE"], 10), BuyFirstBar);
    engine.add_data("ACME", acme).unwrap();
    engine.add_data("GONE", gone).unwrap();
    engine
        .add_corporate_actions(
            "ACME",
            vec![
                CorporateAction {
                    timestamp: day(3),
                    kind: CorporateActionKind::Dividend { amount: 1.5 },
                },
                CorporateAction {
                    timestamp: day(5),
                    kind: CorporateActionKind::Split { ratio: 4.0 },
                },
            ],
        )
        .unwrap();
    engine
        .add_corporate_actions(
            "GONE",
            vec![CorporateAction {
                timestamp: day(6),
                kind: CorporateActionKind::Delisting { price: Some(18.0) },
            }],
        )
        .unwrap();
    let result = engine.run().unwrap();

    for event in &result.events {
        println!("{event:?}");
    }
    let acme = &result.portfolio.positions()[0];
    println!(
        "ACME: {} shares at an average of {:?}",
        acme.quantity(),
        acme.avg_price()
    );
    println!("GONE held: {}", result.portfolio.positions()[1].quantity());
    println!("cash {:.2}", result.portfolio.cash());
    let _ = matches!(result.events[0], Event::Dividend { .. });
}
