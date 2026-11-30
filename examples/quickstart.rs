//! Quick start: a trend-following strategy on three years of Yahoo data,
//! with costs and a metrics report. Needs network access.
//!
//! `cargo run --example quickstart`

mod common;

use common::{BuyPercent, ExitAll};
use time::{Duration, OffsetDateTime};
use woulda::prelude::*;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Buy dips in an uptrend; leave when the trend breaks.
    let entry = Source::Close
        .above(Sma::new(200))
        .and(Rsi::default().below(40.0))
        .then(BuyPercent(0.95));
    let exit = Source::Close.below(Ema::new(50)).then(ExitAll);
    let strategy = entry.also(exit);

    let end = OffsetDateTime::now_utc();
    let config = Config::new(
        ["SPY"],
        Fee(FeeKind::Percentage(0.0005)), // 0.05% per trade
        DateRange::new(end - Duration::days(3 * 365), end)?,
        Interval::D1,
    )
    .with_cash(10_000.0)
    .with_slippage(0.0005)
    .with_warmup(Warmup::Bars(200)) // SMA(200) is ready on day one
    .with_data_policy(DataPolicy::Lenient); // drop Yahoo's odd bars

    let mut engine = Engine::new(config, strategy);
    engine.fetch_data().await?;
    let result = engine.run()?;

    println!("{}", Metrics::compute(&result, 0.04));
    println!(
        "{} trades, {} data warnings",
        result.trades.len(),
        result.data_warnings.len()
    );
    Ok(())
}
