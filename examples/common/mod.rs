//! Shared by the examples: synthetic bars, so they run offline, and two
//! basic actions. `custom_action.rs` shows how actions like these are
//! written.

#![allow(dead_code)]

use std::ops::ControlFlow;

use time::{OffsetDateTime, macros::datetime};
use woulda::{
    backtest::{
        Config, Ctx,
        config::{DateRange, Fee, FeeKind},
    },
    data::{Bar, BarData, Interval},
    result::BacktestResult,
    rule::{Payable, Stop},
};

/// First day of every example: 2024-01-01.
pub const START: OffsetDateTime = datetime!(2024-01-01 0:00 UTC);

/// Seconds in a day.
pub const DAY: i64 = 86_400;

/// UTC timestamp of day `n` after [`START`].
pub fn day(n: i64) -> i64 {
    START.unix_timestamp() + n * DAY
}

/// A bar from your own source. Any type implementing `BarData` works.
#[derive(Debug, Clone, Copy)]
pub struct Candle {
    pub time: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: u64,
}

impl BarData for Candle {
    fn timestamp(&self) -> i64 {
        self.time
    }
    fn open(&self) -> f64 {
        self.open
    }
    fn high(&self) -> f64 {
        self.high
    }
    fn low(&self) -> f64 {
        self.low
    }
    fn volume(&self) -> u64 {
        self.volume
    }
    fn close(&self) -> f64 {
        self.close
    }
    fn adjclose(&self) -> f64 {
        self.close
    }
}

/// One daily bar on day `n`.
pub fn bar(n: i64, open: f64, high: f64, low: f64, close: f64) -> Bar {
    bar_at(day(n), open, high, low, close)
}

/// One bar starting at UTC timestamp `time`.
pub fn bar_at(time: i64, open: f64, high: f64, low: f64, close: f64) -> Bar {
    Candle {
        time,
        open,
        high,
        low,
        close,
        volume: 10_000,
    }
    .to_bar()
}

/// `days` daily bars of a random walk from `price` that trends up and down
/// in waves. The same `seed` gives the same bars.
pub fn walk(seed: u64, days: usize, price: f64) -> Vec<Bar> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut random = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as f64 / (1u64 << 53) as f64
    };
    let mut close = price;
    (0..days as i64)
        .map(|n| {
            let wave = (n as f64 / 40.0).sin() * 0.004;
            let open = close * (1.0 + (random() - 0.5) * 0.01);
            close = open * (1.0 + wave + (random() - 0.5) * 0.03);
            let high = open.max(close) * (1.0 + random() * 0.01);
            let low = open.min(close) * (1.0 - random() * 0.01);
            Candle {
                time: day(n),
                open,
                high,
                low,
                close,
                volume: 5_000 + (random() * 10_000.0) as u64,
            }
            .to_bar()
        })
        .collect()
}

/// Daily config for `tickers` over `days` days from [`START`], no fees.
pub fn daily(tickers: &[&str], days: i64) -> Config {
    let end = START + time::Duration::days(days);
    Config::new(
        tickers.iter().copied(),
        Fee(FeeKind::Constant(0.0)),
        DateRange::new(START, end).unwrap(),
        Interval::D1,
    )
}

/// Action: buys `fraction` of the equity at market, if flat with no order
/// waiting. Fails otherwise, so nothing is sent twice.
#[derive(Debug, Clone, Copy)]
pub struct BuyPercent(pub f64);

impl Payable for BuyPercent {
    type State = ();

    fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
        let ticker = ctx.ticker();
        if ctx.portfolio().holds(ticker) || ctx.pending_orders().next().is_some() {
            return ControlFlow::Break(Stop::Fail);
        }
        match ctx.buy_percent(self.0) {
            Some(_) => ControlFlow::Continue(()),
            None => ControlFlow::Break(Stop::Fail),
        }
    }
}

/// Action: closes the position and cancels its orders. Fails when flat.
#[derive(Debug, Clone, Copy)]
pub struct ExitAll;

impl Payable for ExitAll {
    type State = ();

    fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
        match ctx.close_position() {
            Some(_) => ControlFlow::Continue(()),
            None => ControlFlow::Break(Stop::Fail),
        }
    }
}

/// Prints one line per fill.
pub fn print_fills(result: &BacktestResult, names: &[&str]) {
    for f in &result.fills {
        let date = OffsetDateTime::from_unix_timestamp(f.timestamp)
            .unwrap()
            .date();
        println!(
            "  {date} {:<5} {:?} {:>8.2} @ {:>9.2}  fee {:.2}",
            names.get(f.ticker.index()).unwrap_or(&"?"),
            f.side,
            f.quantity,
            f.price,
            f.fee
        );
    }
}
