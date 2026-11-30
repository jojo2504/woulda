//! Running many backtests: `run_parallel` for one strategy over many
//! tickers, `sweep` for many strategies over the same data, and
//! `sweep_with` to vary the config too. Data is validated once, and the
//! indicators the variants share are computed once.
//!
//! `cargo run --release --example sweep`

mod common;

use std::time::Instant;

use common::{BuyPercent, ExitAll, daily, walk};
use woulda::{
    backtest::{
        Engine,
        config::{Fee, FeeKind},
    },
    indicator::{Indicator, Source, average::Sma, momentum::Rsi},
    metrics::Metrics,
    rule::{Payable, Rule},
};

/// The strategy, built from its parameters.
fn strategy(&(trend, rsi): &(usize, f64)) -> impl Payable<State: Send> + Sync + use<> {
    Source::Close
        .above(Sma::new(trend))
        .and(Rsi::default().below(rsi))
        .then(BuyPercent(0.1))
        .also(Source::Close.below(Sma::new(trend)).then(ExitAll))
}

fn main() {
    let names: Vec<String> = (0..50).map(|i| format!("T{i}")).collect();
    let mut engine = Engine::new(
        daily(&names.iter().map(String::as_str).collect::<Vec<_>>(), 1_500),
        strategy(&(200, 40.0)),
    );
    for (i, name) in names.iter().enumerate() {
        engine.add_data(name, walk(i as u64, 1_500, 50.0)).unwrap();
    }

    // One strategy: per-ticker preparation runs on every core.
    let started = Instant::now();
    let one = engine.run_parallel().unwrap();
    println!(
        "run_parallel: {:.2}% in {:?}",
        Metrics::compute(&one, 0.0).total_return * 100.0,
        started.elapsed()
    );

    // A grid of strategies.
    let mut grid = Vec::new();
    for trend in [50, 100, 150, 200, 250] {
        for rsi in [30.0, 35.0, 40.0, 45.0, 50.0] {
            grid.push((trend, rsi));
        }
    }
    let started = Instant::now();
    let results = engine.sweep(&grid, strategy);
    println!(
        "sweep: {} strategies in {:?}",
        grid.len(),
        started.elapsed()
    );
    let mut scored: Vec<_> = grid
        .iter()
        .zip(&results)
        .map(|(p, r)| (p, Metrics::compute(r.as_ref().unwrap(), 0.0).sharpe))
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    for ((trend, rsi), sharpe) in scored.iter().take(3) {
        println!("  SMA {trend:>3}, RSI < {rsi}: Sharpe {sharpe:.2}");
    }

    // The best one under several fee levels.
    let best = *scored[0].0;
    let fees = [0.0, 0.0005, 0.001, 0.002];
    let costed = engine.sweep_with(&fees, |&fee, config| {
        (
            config.with_fee(Fee(FeeKind::Percentage(fee))),
            strategy(&best),
        )
    });
    for (fee, r) in fees.iter().zip(costed) {
        let m = Metrics::compute(&r.unwrap(), 0.0);
        println!(
            "  fee {:.2}%: return {:.2}%",
            fee * 100.0,
            m.total_return * 100.0
        );
    }
}
