//! Port of the "Maxou" TradingView strategy (Pine v5, © zkdev), run on
//! daily AAPL bars from Yahoo since 2025-01-01. Requires network access.
//!
//! ```pine
//! strategy("Maxou", overlay=true, commission_type=strategy.commission.percent,
//!          commission_value=0.1, slippage=3)
//! start_date = timestamp("2025-01-01T00:00:00")
//! if (time >= start_date)
//!     if (close > open)
//!         strategy.close("short")
//!         strategy.entry("Long", strategy.long)
//!     else if (close < open)
//!         strategy.close("long")
//!         strategy.entry("Short", strategy.short)
//! ```
//!
//! Pine semantics reproduced here:
//! - Decision at the bar close, market fill at the next bar's open.
//! - Default size: 1 contract. `strategy.entry` against an open position
//!   reverses it in one order (1 to close + 1 to open = 2), and is ignored
//!   when already in that direction (pyramiding = 0).
//! - `strategy.close("short")` / `("long")` never match the entry ids
//!   `"Short"` / `"Long"` (case differs), so they do nothing: the reversal
//!   comes from `strategy.entry` alone.
//! - Doji bars (`close == open`) do nothing.
//! - Commission 0.1% of the notional; initial capital 1,000,000 (Pine default).
//! - `time >= start_date`: the date range starts on 2025-01-01.
//! - No dividends: Pine strategies do not receive them.
//! - `slippage=3`: 3 ticks of 0.01 (AAPL's tick), worse for each fill.
//!
//! The chart line/label are drawing only.

#![cfg(feature = "yahoo")]

use std::{collections::HashSet, ops::ControlFlow};

use time::{OffsetDateTime, macros::datetime};
use woulda::{
    backtest::{
        Config, Ctx, Engine,
        config::{DataPolicy, DateRange, Fee, FeeKind, Margin},
        order::Side,
    },
    data::{Bar, BarData, Interval, yahoo},
    metrics::Metrics,
    rule::{Payable, Stop},
};

const TICKER: &str = "AAPL";
const COMMISSION: f64 = 0.001;
const CASH: f64 = 1_000_000.0;
/// Pine's `slippage=3`, in ticks of `TICK`.
const SLIPPAGE_TICKS: f64 = 3.0;
const TICK: f64 = 0.01;

/// The strategy: long 1 after a green candle, short 1 after a red one.
#[derive(Debug, Clone, Copy)]
struct Maxou;

impl Payable for Maxou {
    type State = ();

    fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
        let Some(bar) = ctx.bar() else {
            return ControlFlow::Continue(());
        };
        let held = ctx.portfolio().position(ctx.ticker()).quantity();
        if bar.close() > bar.open() {
            if held <= 0.0 {
                ctx.buy(1.0 - held); // strategy.entry("Long")
            }
        } else if bar.close() < bar.open() && held >= 0.0 {
            ctx.sell(1.0 + held); // strategy.entry("Short")
        }
        ControlFlow::Continue(())
    }
}

/// Expected fill: (slot it fills on, side, quantity, price).
type Expected = (i64, Side, f64, f64);

/// Pine's broker emulator for this strategy, written as a plain loop over
/// the bars, without the engine.
fn pine_reference(bars: &[Bar]) -> Vec<Expected> {
    let mut position = 0.0;
    let mut fills = Vec::new();
    for pair in bars.windows(2) {
        let (bar, next) = (pair[0], pair[1]);
        let order = if bar.close() > bar.open() && position <= 0.0 {
            Some((Side::Buy, 1.0 - position))
        } else if bar.close() < bar.open() && position >= 0.0 {
            Some((Side::Sell, 1.0 + position))
        } else {
            None
        };
        if let Some((side, quantity)) = order {
            position += if side == Side::Buy {
                quantity
            } else {
                -quantity
            };
            let slot = Interval::D1.slot(next.timestamp());
            let slip = SLIPPAGE_TICKS * TICK;
            let price = match side {
                Side::Buy => next.open() + slip,
                Side::Sell => next.open() - slip,
            };
            fills.push((slot, side, quantity, price));
        }
    }
    fills
}

#[tokio::test]
async fn maxou_matches_pine() {
    let start = datetime!(2025-01-01 0:00 UTC);
    let end = OffsetDateTime::now_utc();

    let provider = yahoo::init_yahoo().expect("Yahoo connector");
    let (bars, _dividends) = yahoo::get_data(&provider, TICKER, start, end, Interval::D1)
        .await
        .expect("fetch Yahoo data");

    let config = Config::new(
        vec![TICKER],
        Fee(FeeKind::Percentage(COMMISSION)),
        DateRange::new(start, end).unwrap(),
        Interval::D1,
    )
    .with_data_policy(DataPolicy::Lenient) // drop Yahoo's live or odd bars
    .with_cash(CASH)
    .with_slippage_pips(SLIPPAGE_TICKS)
    .with_pip_size(TICKER, TICK)
    .with_margin(Margin::reg_t()); // shorts need a margin account

    let mut engine = Engine::new(config, Maxou);
    engine.add_data(TICKER, bars.clone()).unwrap();
    let result = engine.run().expect("valid data");

    // The reference sees exactly the bars the engine simulated.
    let slots: HashSet<i64> = result.equity_curve.iter().map(|p| p.timestamp).collect();
    let kept: Vec<Bar> = bars
        .into_iter()
        .filter(|b| slots.contains(&Interval::D1.slot(b.timestamp())))
        .collect();
    assert_eq!(kept.len(), result.equity_curve.len());
    assert!(kept.len() > 200, "too few bars: {}", kept.len());

    // Same fills as Pine: same bar, side, quantity, and the next open
    // with slippage.
    let expected = pine_reference(&kept);
    assert!(!expected.is_empty());
    assert_eq!(result.fills.len(), expected.len());
    for (f, &(slot, side, quantity, price)) in result.fills.iter().zip(&expected) {
        assert_eq!(f.timestamp, slot, "fill on the next bar");
        assert_eq!(f.side, side);
        assert_eq!(f.quantity, quantity);
        assert!(
            (f.price - price).abs() < 1e-9,
            "next open, 3 ticks worse: {} != {price}",
            f.price
        );
        assert!((f.fee - price * quantity * COMMISSION).abs() < 1e-9);
    }
    assert!(result.unfilled.is_empty(), "{:#?}", result.unfilled);
    assert!(
        result
            .fills
            .iter()
            .all(|f| f.timestamp >= start.unix_timestamp())
    );

    // Ends with the position of the last order: +1 or -1.
    let held = result.portfolio.position(result.fills[0].ticker).quantity();
    let last_side = expected.last().unwrap().1;
    assert_eq!(held, if last_side == Side::Buy { 1.0 } else { -1.0 });

    // Cash: start - buys + sells - commissions.
    let cash = result.fills.iter().fold(CASH, |cash, f| {
        let notional = f.price * f.quantity;
        match f.side {
            Side::Buy => cash - notional - f.fee,
            Side::Sell => cash + notional - f.fee,
        }
    });
    assert!((cash - result.portfolio.cash()).abs() < 1e-6);

    // Net profit like Pine's: closed trades plus the open one at the last close.
    let net: f64 = result.trades.iter().map(|t| t.pnl).sum();
    let equity = result.equity_curve.last().unwrap().equity;
    assert!((CASH + net - equity).abs() < 1e-6);

    println!("{}", Metrics::compute(&result, 0.0));
    println!(
        "{TICKER}: {} bars, {} fills, {} trades, net profit {net:.2}",
        kept.len(),
        result.fills.len(),
        result.trades.len(),
    );
}
