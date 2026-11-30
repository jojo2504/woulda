//! Everything a run returns: the equity curve, fills, orders that did not
//! fill, round-trip trades, engine events, data warnings, the final
//! portfolio, and the metrics computed from them.
//!
//! `cargo run --example results`

mod common;

use common::{BuyPercent, ExitAll, daily, walk};
use time::OffsetDateTime;
use woulda::{
    backtest::Engine,
    indicator::{Indicator, average::Ema},
    metrics::Metrics,
    rule::{Payable, Rule},
};

fn date(t: i64) -> time::Date {
    OffsetDateTime::from_unix_timestamp(t).unwrap().date()
}

fn main() {
    let strategy = Ema::new(10)
        .crosses_above(Ema::new(40))
        .then(BuyPercent(0.9))
        .also(Ema::new(10).crosses_below(Ema::new(40)).then(ExitAll));
    let mut engine = Engine::new(daily(&["X"], 500), strategy);
    engine.add_data("X", walk(13, 500, 60.0)).unwrap();
    let r = engine.run().unwrap();

    // One point per slot from the start date: equity, cash, gross exposure.
    let last = r.equity_curve.last().unwrap();
    println!(
        "equity curve: {} points, last {} equity {:.2} cash {:.2} exposure {:.2}",
        r.equity_curve.len(),
        date(last.timestamp),
        last.equity,
        last.cash,
        last.gross_exposure
    );

    // Every execution.
    println!("fills: {}", r.fills.len());
    if let Some(f) = r.fills.first() {
        println!(
            "  first: order {} {:?} {} @ {:.2} on {}",
            f.order_id,
            f.side,
            f.quantity,
            f.price,
            date(f.timestamp)
        );
    }

    // Orders that left the book without filling completely, and the ones
    // still waiting at the end.
    println!(
        "unfilled: {}, still open: {}",
        r.unfilled.len(),
        r.open_orders.len()
    );

    // Round trips: flat to flat. Open ones have no exit.
    for t in &r.trades {
        println!(
            "  {:?} {} -> {}  qty {} @ {:.2} -> {}  pnl {:>8.2} ({:+.1}%), fees {:.2}, held {} days",
            t.direction,
            date(t.entry_time),
            t.exit_time.map_or("open".into(), |e| date(e).to_string()),
            t.quantity,
            t.entry_price,
            t.exit_price.map_or("-".into(), |p| format!("{p:.2}")),
            t.pnl,
            t.return_pct() * 100.0,
            t.fees,
            t.duration().map_or(0, |d| d / common::DAY),
        );
    }

    // What the engine did on its own (margin calls, dividends...), and the
    // bars dropped by the data policy.
    println!("events: {:?}", r.events);
    println!("data warnings: {}", r.data_warnings.len());

    // Cash and positions at the end.
    let p = &r.portfolio;
    println!(
        "portfolio: cash {:.2}, equity {:.2}, {} open position(s)",
        p.cash(),
        p.equity(),
        p.open_positions()
    );

    // Metrics: print them, or read the fields.
    let m = Metrics::compute(&r, 0.03);
    println!("{m}");
    println!(
        "CAGR {:.2}%, max drawdown {:.2}%",
        m.cagr * 100.0,
        m.max_drawdown * 100.0
    );
}
