//! Integration test: fetch real Yahoo data and simulate what the backtest
//! engine needs from it. Requires network access.

#![cfg(feature = "yahoo")]

use yahoo_finance_api::{Quote, YahooConnector, time::macros::datetime};

/// Fetch daily AAPL quotes for January 2024.
async fn fetch_quotes() -> Vec<Quote> {
    let provider = YahooConnector::new().expect("create Yahoo connector");
    let start = datetime!(2024-1-1 0:00:00.00 UTC);
    let end = datetime!(2024-1-31 23:59:59.99 UTC);

    provider
        .get_quote_history("AAPL", start, end)
        .await
        .expect("fetch quote history")
        .quotes()
        .expect("parse quotes")
}

/// Simple moving average of closes over the last `n` bars, if enough bars exist.
fn sma(history: &[Quote], n: usize) -> Option<f64> {
    if history.len() < n {
        return None;
    }
    let window = &history[history.len() - n..];
    Some(window.iter().map(|q| q.close).sum::<f64>() / n as f64)
}

#[tokio::test]
async fn yahoo_data_supports_backtest() {
    let quotes = fetch_quotes().await;

    // Data exists: January 2024 has about 21 trading days.
    assert!(quotes.len() >= 15, "too few bars: {}", quotes.len());

    // Bars are in time order with no duplicates (the engine loops in order).
    for pair in quotes.windows(2) {
        assert!(
            pair[0].timestamp < pair[1].timestamp,
            "timestamps not strictly increasing"
        );
    }

    // OHLC values are valid (fills use these prices).
    for q in &quotes {
        assert!(q.low > 0.0, "non-positive low at {}", q.timestamp);
        assert!(q.low <= q.open && q.open <= q.high, "open outside range");
        assert!(q.low <= q.close && q.close <= q.high, "close outside range");
        assert!(q.adjclose > 0.0, "non-positive adjclose");
    }

    // Simulate the engine loop: each bar sees only history up to now.
    let mut cash = 10_000.0;
    let mut shares = 0.0;
    let mut equity_curve = Vec::with_capacity(quotes.len());

    for i in 0..quotes.len() {
        let history = &quotes[..=i];
        let bar = history.last().unwrap();

        // No lookahead: the current bar is the last one visible.
        assert_eq!(bar.timestamp, quotes[i].timestamp);
        assert_eq!(history.len(), i + 1);

        // Indicator built from history only.
        if i < 4 {
            assert!(sma(history, 5).is_none());
        } else {
            assert!(sma(history, 5).unwrap() > 0.0);
        }

        // Buy and hold: buy everything with a market order at the first close.
        if i == 0 {
            shares = cash / bar.close;
            cash = 0.0;
        }

        // Mark to market each bar.
        equity_curve.push(cash + shares * bar.close);
    }

    // Results the backtest will report.
    let first = *equity_curve.first().unwrap();
    let last = *equity_curve.last().unwrap();
    let total_return = last / first - 1.0;

    let mut peak = f64::MIN;
    let mut max_drawdown = 0.0_f64;
    for &equity in &equity_curve {
        peak = peak.max(equity);
        max_drawdown = max_drawdown.max((peak - equity) / peak);
    }

    assert_eq!(equity_curve.len(), quotes.len());
    assert!(
        (first - 10_000.0).abs() < 1e-6,
        "first equity should equal start cash"
    );
    assert!(total_return.is_finite());
    assert!((0.0..1.0).contains(&max_drawdown));

    println!(
        "bars={} total_return={:.2}% max_drawdown={:.2}%",
        quotes.len(),
        total_return * 100.0,
        max_drawdown * 100.0
    );
}
