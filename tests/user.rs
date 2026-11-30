//! Intended to simulate a real user of the crate: a daily swing strategy on
//! NVDA and AAPL over the last 2 years, with Yahoo data. Requires network
//! access.

#![cfg(feature = "yahoo")]

use std::ops::ControlFlow;

use time::{Duration, OffsetDateTime};
use woulda::{
    backtest::{
        Config, Ctx, Engine,
        config::{DataPolicy, DateRange, Fee, FeeKind, Warmup},
        order::{Bracket, Order, OrderKind, Side, Trail, UnfilledReason},
    },
    data::{Bar, BarData, Interval},
    indicator::{
        Column, Indicator, Series, Source, average::Ema, average::Sma, last_n, momentum::Macd,
        momentum::Roc, momentum::Rsi, trend::Adx, volatility::Atr, volatility::Bollinger,
        volume::Obv,
    },
    metrics::Metrics,
    result::Event,
    rule::{Payable, Rule, Stop},
};

// ---------------------------------------------------------------------------
// Custom indicator
// ---------------------------------------------------------------------------

/// How far the close is below the highest high of the last `period` bars:
/// 0 at a new high, -0.2 when 20% below it.
///
/// A custom indicator only implements `value`. Comparisons (`.above`),
/// arithmetic (`.minus`) and nesting (`Sma::new(5).on(..)`) come for free.
#[derive(Debug, Clone, Copy)]
struct DistanceFromHigh(usize);

impl Indicator for DistanceFromHigh {
    type Output = f64;

    fn value(&self, series: &[Bar]) -> Option<f64> {
        let window = last_n(series, self.0)?;
        let high = window.iter().map(|b| b.high()).fold(f64::MIN, f64::max);
        Some(series.last()?.close() / high - 1.0)
    }
}

// ---------------------------------------------------------------------------
// Custom rule
// ---------------------------------------------------------------------------

/// Action: buys `fraction` of the portfolio equity at market, with a bracket
/// attached:
/// - a trailing stop `stop_atr` ATRs below the best price,
/// - a take profit `target_atr` ATRs above the current close.
///
/// Fails (so nothing is submitted) when the ticker is already held, an order
/// is already waiting, or the size rounds to less than one share.
#[derive(Debug, Clone, Copy)]
struct EnterWithBracket {
    fraction: f64,
    stop_atr: f64,
    target_atr: f64,
}

impl Payable for EnterWithBracket {
    /// ATR of every bar, computed once per ticker in `prepare`.
    type State = Column<f64>;

    fn prepare(&self, series: &Series, atr: &mut Column<f64>) {
        *atr = Column::compute(&Atr::default(), series);
    }

    fn execute(&self, ctx: &mut Ctx, atr: &mut Column<f64>) -> ControlFlow<Stop> {
        let fail = ControlFlow::Break(Stop::Fail);
        let ticker = ctx.ticker();
        if ctx.portfolio().holds(ticker) || ctx.pending_orders().next().is_some() {
            return fail;
        }
        let (Some(bar), Some(atr)) = (ctx.bar(), atr.at(ctx)) else {
            return fail;
        };
        let close = bar.close();
        let quantity = (ctx.portfolio().equity() * self.fraction / close).floor();
        if quantity < 1.0 {
            return fail;
        }
        ctx.submit_bracket(Bracket {
            entry: Order::market(ticker, Side::Buy, quantity),
            take_profit: Some(OrderKind::Limit {
                price: close + self.target_atr * atr,
            }),
            stop_loss: Some(OrderKind::TrailingStop {
                offset: Trail::Amount(self.stop_atr * atr),
            }),
        });
        ControlFlow::Continue(())
    }
}

/// Action: closes the position and cancels its open orders (bracket exits
/// included). Fails when flat, which `then` contains.
#[derive(Debug, Clone, Copy)]
struct ExitAll;

impl Payable for ExitAll {
    type State = ();

    fn execute(&self, ctx: &mut Ctx, _state: &mut ()) -> ControlFlow<Stop> {
        match ctx.close_position() {
            Some(_) => ControlFlow::Continue(()),
            None => ControlFlow::Break(Stop::Fail),
        }
    }
}

// ---------------------------------------------------------------------------
// Backtest
// ---------------------------------------------------------------------------

#[tokio::test]
async fn swing_strategy_on_nvda_and_aapl() {
    // Trend: long-term uptrend, short EMA above long EMA, a real trend (ADX),
    // and price within 25% of its 52-week high (custom indicator).
    let trend = Sma::new(200)
        .below(Source::Close)
        .and(Ema::new(20).above(Ema::new(50)))
        .and(Adx::default().map(|a| a.adx).above(20.0))
        .and(DistanceFromHigh(252).above(-0.25));

    // Market: SPY is not weak (reference ticker, never traded), and the
    // stock beat SPY over the last quarter (relative strength).
    let market = Rsi::default().of("SPY").above(45.0).and(
        Roc::new(63)
            .on(Source::Close.divided_by(Source::Close.of("SPY")))
            .above(0.0),
    );

    // Trigger: a pullback (RSI low, or price under the lower Bollinger band),
    // or a fresh MACD cross confirmed by rising volume flow (OBV above its
    // own 20-bar average).
    let pullback = Rsi::default()
        .below(40.0)
        .or(Source::Close.below(Bollinger::default().map(|b| b.lower)));
    let momentum = Macd::default()
        .map(|m| m.macd)
        .crosses_above(Macd::default().map(|m| m.signal))
        .and(Obv.above(Sma::new(20).on(Obv)));

    let entry = trend
        .and(market)
        .and(pullback.or(momentum))
        .then(EnterWithBracket {
            fraction: 0.45,
            stop_atr: 3.0,
            target_atr: 6.0,
        });

    // Exit: the bracket's trailing stop and take profit, or the trend
    // breaking (close under the 50 EMA), which also cancels the bracket.
    let exit = Source::Close.below(Ema::new(50)).then(ExitAll);

    let strategy = entry.also(exit);
    println!("{:#?}", strategy);

    let end = OffsetDateTime::now_utc();
    let start = end - Duration::days(2 * 365);
    let config = Config::new(
        vec!["NVDA", "AAPL"],
        Fee(FeeKind::Constant(1.0)),
        DateRange::new(start, end).unwrap(),
        Interval::D1,
    )
    .with_references(vec!["SPY"])
    .with_warmup(Warmup::Bars(260)) // SMA(200) and the 52-week high are ready on day 1
    .with_data_policy(DataPolicy::Lenient) // drop Yahoo's odd bars, report them
    .with_cash(10_000.0)
    .with_slippage(0.0005);

    let mut engine = Engine::new(config, strategy);
    engine.fetch_data().await.expect("fetch Yahoo data");
    let result = engine.run_parallel().expect("valid data");

    // --- Sanity checks that hold whatever the market did ----------------

    let curve = &result.equity_curve;
    // About 250 trading days a year; warm-up slots are not in the curve.
    assert!(curve.len() > 450, "too few slots: {}", curve.len());
    assert!(curve.first().unwrap().timestamp >= start.unix_timestamp() - 86_400);
    assert!(
        curve.windows(2).all(|w| w[0].timestamp < w[1].timestamp),
        "slots out of order"
    );
    assert!(curve.iter().all(|p| p.equity.is_finite() && p.equity > 0.0));
    assert_eq!(
        curve[0].equity, 10_000.0,
        "nothing can fill on the first slot"
    );

    // The last equity point is the final portfolio.
    let last = curve.last().unwrap().equity;
    assert!((last - result.portfolio.equity()).abs() < 1e-6);

    // Cash reconciles with the fills and the dividends received.
    let mut cash = 10_000.0;
    for event in &result.events {
        if let Event::Dividend { amount, .. } = event {
            cash += amount;
        }
    }
    for f in &result.fills {
        assert!(
            f.timestamp > curve[0].timestamp,
            "filled on the bar it was decided"
        );
        assert!(f.quantity >= 1.0 && f.price > 0.0 && f.fee == 1.0 && f.fx == 1.0);
        match f.side {
            Side::Buy => cash -= f.price * f.quantity + f.fee,
            Side::Sell => cash += f.price * f.quantity - f.fee,
        }
    }
    assert!(
        (cash - result.portfolio.cash()).abs() < 1e-6,
        "cash does not reconcile"
    );
    assert!(result.portfolio.cash() >= 0.0, "cash account: no borrowing");

    // Trades reconcile with the equity: start + sum of trade P&L = end.
    let pnl: f64 = result.trades.iter().map(|t| t.pnl).sum();
    assert!(
        (10_000.0 + pnl - last).abs() < 1e-6,
        "trades do not reconcile"
    );

    // SPY is data only; every order the strategy builds is valid.
    assert!(result.fills.iter().all(|f| f.ticker.index() < 2));
    assert!(
        result
            .unfilled
            .iter()
            .all(|u| u.reason != UnfilledReason::Invalid)
    );

    // --- Report ----------------------------------------------------------

    let names = ["NVDA", "AAPL"];
    let day = |t: i64| OffsetDateTime::from_unix_timestamp(t).unwrap().date();
    println!("{}", Metrics::compute(&result, 0.03));
    println!("data warnings: {}", result.data_warnings.len());
    let dividends: f64 = result
        .events
        .iter()
        .map(|e| match e {
            Event::Dividend { amount, .. } => *amount,
            _ => 0.0,
        })
        .sum();
    println!("dividends received: {dividends:.2}");
    for t in &result.trades {
        println!(
            "  {:<4} {:?} {} -> {} qty {:>3} @ {:.2} -> {} pnl {:>8.2} ({:+.2}%)",
            names[t.ticker.index()],
            t.direction,
            day(t.entry_time),
            t.exit_time.map_or("open".into(), |e| day(e).to_string()),
            t.quantity,
            t.entry_price,
            t.exit_price.map_or("-".into(), |p| format!("{p:.2}")),
            t.pnl,
            t.return_pct() * 100.0,
        );
    }
}
