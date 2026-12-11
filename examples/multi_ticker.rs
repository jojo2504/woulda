//! Several tickers: reference tickers (data only), reading another ticker
//! from a rule, exchanges in other time zones, what each rule may see, and
//! a cap on positions with entries ranked by strength.
//!
//! Every ticker's rule runs on its own bars, against the same portfolio.
//! A rule only sees another ticker's bars that were complete when its own
//! bar closed, so a European rule never sees the same day's US close.
//!
//! `cargo run --example multi_ticker`

mod common;

use std::ops::ControlFlow;

use common::{BuyPercent, ExitAll, daily, walk};
use time::UtcOffset;
use woulda::data::BarData;
use woulda::{
    backtest::{Ctx, Engine},
    indicator::{Indicator, Source, average::Sma, momentum::Rsi},
    rule::{Payable, Rule, Stop},
};

/// Prints what the first ticker's rule can see on its 30th bar.
#[derive(Debug, Clone, Copy)]
struct Peek;

impl Payable for Peek {
    type State = ();
    fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
        if ctx.series().len() == 30 && ctx.ticker_name() == "AAPL" {
            for (id, name) in ctx.tickers() {
                println!("{name:<5} bars visible: {}", ctx.series_of(id).len());
            }
            let spy = ctx.ticker_id("SPY").unwrap();
            println!(
                "SPY last close seen by AAPL: {:?}",
                ctx.series_of(spy).last().map(woulda::data::BarData::close)
            );
        }
        ControlFlow::Continue(())
    }
}

/// Ranks this ticker's entry by its 20-bar return: when the position cap
/// cannot take every entry of a bar, the strongest go first instead of
/// whichever ticker happens to be listed first.
#[derive(Debug, Clone, Copy)]
struct RankByReturn;

impl Payable for RankByReturn {
    type State = ();
    fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
        let bars = ctx.series();
        if bars.len() > 20 {
            let now = bars[bars.len() - 1].close();
            let start = bars[bars.len() - 21].close();
            ctx.set_priority(now / start - 1.0);
        }
        ControlFlow::Continue(())
    }
}

fn main() {
    // Trade the stocks only when the market (SPY, never traded) is strong,
    // and only the ones beating it over 20 days.
    let market_ok = Rsi::default().of("SPY").above(50.0);
    let beats_spy = Source::Close
        .divided_by(Source::Close.of("SPY"))
        .above(Sma::new(20).on(Source::Close.divided_by(Source::Close.of("SPY"))));
    let strategy = Peek
        .also(
            market_ok
                .and(beats_spy)
                .then(RankByReturn.also(BuyPercent(0.3))),
        )
        .also(Source::Close.below(Sma::new(50)).then(ExitAll));

    let config = daily(&["AAPL", "MSFT", "BHP"], 300)
        .with_references(["SPY"])
        // At most two stocks at once, strongest entries first.
        .with_max_positions(2)
        // BHP trades in Sydney: its daily bars belong to their local date.
        .with_session_offset("BHP", UtcOffset::from_hms(10, 0, 0).unwrap());
    let mut engine = Engine::new(config, strategy);
    engine.add_data("AAPL", walk(41, 300, 180.0)).unwrap();
    engine.add_data("MSFT", walk(42, 300, 400.0)).unwrap();
    engine.add_data("BHP", walk(43, 300, 45.0)).unwrap();
    engine.add_data("SPY", walk(44, 300, 450.0)).unwrap();
    let result = engine.run().unwrap();

    let names = ["AAPL", "MSFT", "BHP", "SPY"];
    println!("{} trades; tickers traded:", result.trades.len());
    for t in &result.trades {
        print!(" {}", names[t.ticker.index()]);
    }
    println!();
}
