//! Several currencies: each ticker trades in its own currency, converted to
//! the account's base currency at an exchange-rate ticker, with an optional
//! conversion fee.
//!
//! `cargo run --example currencies`

mod common;

use std::ops::ControlFlow;

use common::{bar, daily};
use woulda::{
    backtest::{Ctx, Engine},
    rule::{Payable, Stop},
};

/// Buys 1000 of value (base currency) of every ticker on the first bar.
#[derive(Debug, Clone, Copy)]
struct BuyEach;

impl Payable for BuyEach {
    type State = ();
    fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
        if ctx.series().len() == 1 {
            // `buy_value` converts with the ticker's exchange rate.
            ctx.buy_value(1_000.0);
        }
        ControlFlow::Continue(())
    }
}

fn main() {
    // SAP trades in EUR, flat at 100. EURUSD moves from 1.10 to 1.20.
    let sap: Vec<_> = (0..5).map(|d| bar(d, 100.0, 100.0, 100.0, 100.0)).collect();
    let spy: Vec<_> = (0..5).map(|d| bar(d, 500.0, 500.0, 500.0, 500.0)).collect();
    let eurusd: Vec<_> = (0..5)
        .map(|d| {
            let r = 1.10 + d as f64 * 0.025;
            bar(d, r, r, r, r)
        })
        .collect();

    let config = daily(&["SAP", "SPY"], 5)
        .with_cash(10_000.0) // in the base currency, USD by default
        .with_currency("SAP", "EUR")
        .with_fx("EUR", "EURUSD") // price of 1 EUR in USD; added as a reference ticker
        .with_fx_fee(0.001); // 0.1% on every conversion
    let mut engine = Engine::new(config, BuyEach);
    engine.add_data("SAP", sap).unwrap();
    engine.add_data("SPY", spy).unwrap();
    engine.add_data("EURUSD", eurusd).unwrap();
    let result = engine.run().unwrap();

    for f in &result.fills {
        println!(
            "{} {} @ {} at fx {:.3}, fee {:.2} USD",
            ["SAP", "SPY"][f.ticker.index()],
            f.quantity,
            f.price,
            f.fx,
            f.fee
        );
    }
    // SAP did not move in EUR, but EUR rose: the position gained in USD.
    println!("SAP trade P&L in USD: {:.2}", result.trades[0].pnl);
    println!("equity {:.2} USD", result.portfolio.equity());

    // A EUR account holding a USD stock: set the base currency first.
    let _eur_account = daily(&["SPY"], 5)
        .with_base_currency("EUR")
        .with_currency("SPY", "USD")
        .with_fx("USD", "USDEUR");
}
