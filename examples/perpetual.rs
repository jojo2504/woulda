//! Perpetual swaps (feature `crypto`): leverage, cross and isolated margin,
//! maintenance tiers, funding payments, and losses capped at the margin
//! (the exchange's insurance fund covers the rest).
//!
//! `cargo run --example perpetual --features crypto`

mod common;

use std::ops::ControlFlow;

use common::{bar, daily, day};
use woulda::{
    backtest::{
        Ctx, Engine,
        instrument::{Instrument, Perpetual, Tier},
    },
    result::Event,
    rule::{Payable, Stop},
};

/// Buys 1 BTC on the first bar and prints its liquidation price.
#[derive(Debug, Clone, Copy)]
struct Long1;

impl Payable for Long1 {
    type State = ();
    fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
        match ctx.series().len() {
            1 => {
                ctx.buy(1.0);
            }
            2 => println!(
                "  liquidation price {:.2?}, isolated margin {:.2}",
                ctx.liquidation_price(ctx.ticker()),
                ctx.portfolio().position(ctx.ticker()).isolated_margin()
            ),
            _ => {}
        }
        ControlFlow::Continue(())
    }
}

/// Runs `perp` on four bars plus a day-3 bar `(open, high, low, close)`.
fn run(label: &str, perp: Perpetual, day3: (f64, f64, f64, f64), funding: Option<Vec<(i64, f64)>>) {
    println!("{label}");
    let (o, h, l, c) = day3;
    let bars = vec![
        bar(0, 60_000.0, 60_500.0, 59_500.0, 60_000.0),
        bar(1, 60_000.0, 60_800.0, 59_800.0, 60_200.0),
        bar(2, 60_200.0, 61_000.0, 60_000.0, 60_800.0),
        bar(3, o, h, l, c),
        bar(4, c, c * 1.01, c * 0.99, c),
    ];
    let config = daily(&["BTCUSDT"], 5)
        .with_cash(10_000.0)
        .with_fractional_shares(true)
        .with_instrument("BTCUSDT", Instrument::Perpetual(perp))
        .with_liquidation_penalty(0.005);
    let mut engine = Engine::new(config, Long1);
    engine.add_data("BTCUSDT", bars).unwrap();
    if let Some(rates) = funding {
        engine.add_funding("BTCUSDT", rates).unwrap();
    }
    let result = engine.run().unwrap();
    for e in &result.events {
        match e {
            Event::Liquidation { price, penalty, .. } => {
                println!("  liquidated at {price:.2}, penalty {penalty:.2}")
            }
            Event::InsuranceFund { amount, .. } => println!("  insurance fund covered {amount:.2}"),
            _ => {}
        }
    }
    println!(
        "  end: cash {:.2}, equity {:.2}\n",
        result.portfolio.cash(),
        result.portfolio.equity()
    );
}

fn main() {
    // Binance-style tiers: the bigger the position, the higher the
    // maintenance rate and the lower the maximum leverage.
    let tiers = vec![
        Tier {
            max_notional: 50_000.0,
            maintenance_rate: 0.004,
            maintenance_amount: 0.0,
            max_leverage: 125.0,
        },
        Tier {
            max_notional: 250_000.0,
            maintenance_rate: 0.005,
            maintenance_amount: 50.0,
            max_leverage: 100.0,
        },
    ];

    // Cross margin: the whole 10,000 backs the position, which survives
    // a fall to 52,250.
    run(
        "cross, 10x, 0.01% funding every 8 hours, a fall to 52,250:",
        Perpetual::new(10.0)
            .with_tiers(tiers.clone())
            .with_funding(0.0001, 8 * 3_600),
        (60_800.0, 61_000.0, 52_250.0, 53_000.0),
        None,
    );
    // Isolated: only notional / leverage (6,000) backs it, and it is
    // liquidated alone, at its liquidation price, during the bar.
    run(
        "isolated, 10x, the same fall:",
        Perpetual::new(10.0).isolated().with_tiers(tiers.clone()),
        (60_800.0, 61_000.0, 52_250.0, 53_000.0),
        None,
    );
    // A gap past the bankruptcy price: the loss stops at the margin, the
    // insurance fund pays the rest.
    run(
        "isolated, 20x, opening at 51,000:",
        Perpetual::new(20.0).isolated().with_tiers(tiers.clone()),
        (51_000.0, 51_500.0, 50_000.0, 51_200.0),
        None,
    );
    // Funding from a series of real rates replaces the constant one.
    run(
        "cross, 10x, funding series:",
        Perpetual::new(10.0).with_tiers(tiers),
        (60_800.0, 61_200.0, 60_500.0, 61_000.0),
        Some(vec![
            (day(1) + 8 * 3_600, 0.0003),
            (day(2), -0.0001),
            (day(2) + 16 * 3_600, 0.0005),
        ]),
    );
}
