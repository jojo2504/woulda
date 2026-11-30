//! Indicators: evaluating them on bars, composing them, and reading other
//! tickers. They are grouped by module: `average`, `trend`, `momentum`,
//! `volatility`, `volume` and `price`.
//!
//! `cargo run --example indicators`

mod common;

use common::walk;
use woulda::{
    data::Bar,
    indicator::{
        Indicator, Market, Series, Source,
        average::{Ema, Hma, Kama, Sma},
        momentum::{Macd, Rsi, StochRsi},
        price::{HeikinAshi, PivotPoints, ZigZag},
        trend::{Adx, Ichimoku, Supertrend},
        volatility::{Atr, Bollinger},
        volume::{Cmf, Obv, Vwap},
    },
};

fn main() {
    let bars: Vec<Bar> = walk(1, 300, 100.0);

    // Value at the last bar: `None` during warm-up.
    println!("SMA(20)          {:?}", Sma::new(20).value(&bars));
    println!("SMA(20), 5 bars  {:?}", Sma::new(20).value(&bars[..5]));
    println!("HMA(9)           {:?}", Hma::default().value(&bars));
    println!("KAMA(10, 2, 30)  {:?}", Kama::default().value(&bars));
    println!("ATR(14)          {:?}", Atr::default().value(&bars));
    println!("VWAP(20)         {:?}", Vwap::default().value(&bars));
    println!("CMF(20)          {:?}", Cmf::default().value(&bars));

    // Multi-line indicators return a struct.
    let macd = Macd::default().value(&bars).unwrap();
    println!(
        "MACD {:.3}, signal {:.3}, histogram {:.3}",
        macd.macd, macd.signal, macd.histogram
    );
    let bb = Bollinger::default().value(&bars).unwrap();
    println!(
        "Bollinger {:.2} / {:.2} / {:.2}",
        bb.lower, bb.middle, bb.upper
    );
    let adx = Adx::default().value(&bars).unwrap();
    println!(
        "ADX {:.1} (+DI {:.1}, -DI {:.1})",
        adx.adx, adx.plus_di, adx.minus_di
    );
    let st = Supertrend::default().value(&bars).unwrap();
    println!("SuperTrend {:.2}, uptrend {}", st.line, st.uptrend);
    let ich = Ichimoku::default().value(&bars).unwrap();
    println!("Ichimoku cloud {:.2} .. {:.2}", ich.span_a, ich.span_b);
    let stoch = StochRsi::default().value(&bars).unwrap();
    println!("Stochastic RSI k {:.1}, d {:.1}", stoch.k, stoch.d);
    let piv = PivotPoints::default().value(&bars).unwrap();
    println!(
        "Pivots S1 {:.2}, P {:.2}, R1 {:.2}",
        piv.s1, piv.pivot, piv.r1
    );
    let ha = HeikinAshi.value(&bars).unwrap();
    println!("Heikin Ashi candle green: {}", ha.is_green());
    if let Some(swing) = ZigZag::new(0.05).value(&bars) {
        println!(
            "Last swing {} at {:.2}, {} bars ago",
            if swing.high { "high" } else { "low" },
            swing.price,
            swing.bars_ago
        );
    }

    // Every bar at once: element i is the value over bars[..=i].
    let rsi = Rsi::default().history(&Series::new(&bars));
    let defined = rsi.iter().flatten().count();
    println!("RSI history: {} bars, {} defined", rsi.len(), defined);

    // Composition: arithmetic, nesting, mapping, combining.
    let spread = Ema::new(12).minus(Ema::new(26)); // a MACD line by hand
    let rsi_of_obv = Rsi::new(14).on(Obv); // RSI of on-balance volume
    let smooth_rsi = Ema::new(5).on(Rsi::default()); // indicator of an indicator
    let band_width = Bollinger::default().map(|b| (b.upper - b.lower) / b.middle);
    let median = Source::High.plus(Source::Low).scale(0.5);
    let atr_pct = Atr::default().divided_by(Source::Close);
    let higher = Sma::new(10).combine(Sma::new(30), f64::max);
    println!("EMA spread       {:?}", spread.value(&bars));
    println!("RSI of OBV       {:?}", rsi_of_obv.value(&bars));
    println!("EMA(5) of RSI    {:?}", smooth_rsi.value(&bars));
    println!("Band width       {:?}", band_width.value(&bars));
    println!("Median price     {:?}", median.value(&bars));
    println!("ATR % of close   {:?}", atr_pct.value(&bars));
    println!("max(SMA10,SMA30) {:?}", higher.value(&bars));

    // Comparisons are rules: `above`, `below`, `crosses_above`,
    // `crosses_below` (see rules.rs). Any `f64` is an indicator too.
    let _oversold = Rsi::default().below(30.0);
    let _golden_cross = Sma::new(50).crosses_above(Sma::new(200));

    // Another ticker's values: `of`. In a backtest the engine provides the
    // market; here one is built by hand.
    let names = ["AAPL", "SPY"];
    let data = vec![walk(2, 300, 180.0), walk(3, 300, 450.0)];
    let market = Market::new(&names, &data);
    let aapl = market.series(market.id("AAPL").unwrap()).unwrap();
    let relative = Source::Close.divided_by(Source::Close.of("SPY"));
    println!("AAPL / SPY       {:?}", relative.value_in(&aapl));
    println!(
        "RSI of SPY       {:?}",
        Rsi::default().of("SPY").value_in(&aapl)
    );
}
