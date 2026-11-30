//! Trading costs: every fee kind, slippage as a fraction or in pips,
//! volume limits with partial fills, and fitting orders to the cash. The
//! same strategy runs under each setting with `sweep_with`, which shares
//! the data and indicators between runs.
//!
//! `cargo run --example costs`

mod common;

use common::{BuyPercent, ExitAll, daily, walk};
use woulda::{
    backtest::{
        Config, Engine,
        config::{Fee, FeeKind},
    },
    indicator::{Indicator, average::Sma},
    rule::{Payable, Rule},
};

fn strategy() -> impl Payable<State: Send> + Sync {
    Sma::new(10)
        .crosses_above(Sma::new(30))
        .then(BuyPercent(1.0))
        .also(Sma::new(10).crosses_below(Sma::new(30)).then(ExitAll))
}

type Variant = (&'static str, fn(Config) -> Config);

fn main() {
    let variants: Vec<Variant> = vec![
        ("no costs", |c| c),
        ("1.00 per trade", |c| {
            c.with_fee(Fee(FeeKind::Constant(1.0)))
        }),
        ("0.1% of notional", |c| {
            c.with_fee(Fee(FeeKind::Percentage(0.001)))
        }),
        ("1.00 up to 1000, then 0.1%", |c| {
            c.with_fee(Fee(FeeKind::FlatThenPercentage {
                limit: 1_000.0,
                fee_before_limit: 1.0,
                fee_after_limit: 0.001,
            }))
        }),
        ("0.005 per share", |c| {
            c.with_fee(Fee(FeeKind::PerUnit(0.005)))
        }),
        ("slippage 0.05%", |c| c.with_slippage(0.0005)),
        ("slippage 3 pips of 0.01", |c| {
            c.with_slippage_pips(3.0).with_pip_size("X", 0.01)
        }),
        // 0.5% of each bar's volume: big orders fill over several bars.
        ("volume limit 0.5%", |c| c.with_volume_limit(0.005)),
        // Orders larger than the cash fill what the cash allows.
        ("fit to cash, 0.1% fee", |c| {
            c.with_fee(Fee(FeeKind::Percentage(0.001)))
                .with_fit_to_cash(true)
        }),
    ];

    let mut engine = Engine::new(daily(&["X"], 700), strategy());
    engine.add_data("X", walk(9, 700, 40.0)).unwrap();
    let results = engine.sweep_with(&variants, |(_, change), config| {
        (change(config), strategy())
    });

    for ((name, _), result) in variants.iter().zip(results) {
        let r = result.expect("valid data");
        let fees: f64 = r.fills.iter().map(|f| f.fee).sum();
        println!(
            "{name:<28} end equity {:>9.2}  fills {:>3}  fees {:>7.2}  unfilled {}",
            r.portfolio.equity(),
            r.fills.len(),
            fees,
            r.unfilled.len()
        );
    }
}
