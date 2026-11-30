//! Writing your own indicator: implement `value`. Comparisons, arithmetic
//! and nesting then work like for the built-in ones. Indicators that
//! compute every bar in one pass can also override `history`.
//!
//! `cargo run --example custom_indicator`

mod common;

use common::{BuyPercent, ExitAll, daily, walk};
use woulda::{
    backtest::Engine,
    data::{Bar, BarData},
    indicator::{Indicator, Series, average::Sma, last_n},
    metrics::Metrics,
    rule::{Payable, Rule},
};

/// How far the close is below the highest high of the last `period` bars:
/// 0 at a new high, -0.2 when 20% below it.
#[derive(Debug, Clone, Copy)]
struct DistanceFromHigh(usize);

impl Indicator for DistanceFromHigh {
    type Output = f64;

    fn value(&self, series: &[Bar]) -> Option<f64> {
        // `None` until there are enough bars: that is the warm-up.
        let window = last_n(series, self.0)?;
        let high = window.iter().map(|b| b.high()).fold(f64::MIN, f64::max);
        Some(series.last()?.close() / high - 1.0)
    }

    // A key lets identical indicators share one computation per run.
    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }
}

/// Number of consecutive up closes. A running count: `history` computes
/// every bar in one pass instead of re-reading the past for each bar.
#[derive(Debug, Clone, Copy)]
struct UpStreak;

impl Indicator for UpStreak {
    type Output = f64;

    fn value(&self, series: &[Bar]) -> Option<f64> {
        self.history(&Series::new(series)).pop().flatten()
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let mut streak = 0.0;
        let mut prev: Option<f64> = None;
        series
            .iter()
            .map(|b| {
                streak = match prev {
                    Some(p) if b.close() > p => streak + 1.0,
                    _ => 0.0,
                };
                prev = Some(b.close());
                Some(streak)
            })
            .collect()
    }
}

fn main() {
    let bars = walk(7, 400, 50.0);
    println!(
        "distance from 50-day high: {:?}",
        DistanceFromHigh(50).value(&bars)
    );
    println!("up streak: {:?}", UpStreak.value(&bars));

    // Used like any indicator: compared, nested, combined.
    let near_high = DistanceFromHigh(50).above(-0.05);
    let momentum = UpStreak.above(2.0);
    let smooth = Sma::new(10).on(DistanceFromHigh(50)).above(-0.1);
    let strategy = near_high
        .and(momentum)
        .and(smooth)
        .then(BuyPercent(1.0))
        .also(DistanceFromHigh(50).below(-0.1).then(ExitAll));

    let mut engine = Engine::new(daily(&["X"], 400), strategy);
    engine.add_data("X", bars).unwrap();
    let result = engine.run().unwrap();
    println!("{}", Metrics::compute(&result, 0.0));
}
