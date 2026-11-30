//! Every order type and time in force, plus modify and cancel, on a short
//! hand-made price path so each outcome is easy to follow.
//!
//! - Fills happen from the bar after the decision, never on the same bar.
//! - Market fills at the open; limit at its price or better; stop at its
//!   trigger (or the open after a gap); stop-limit becomes a limit once
//!   triggered; trailing stops follow the best price since submission.
//!
//! `cargo run --example orders`

mod common;

use std::{collections::HashMap, ops::ControlFlow};

use common::{bar, daily};
use time::OffsetDateTime;
use woulda::{
    backtest::{
        Ctx, Engine,
        order::{Modify, Order, OrderId, OrderKind, Side, TimeInForce, Trail},
    },
    rule::{Payable, State, Stop},
};

/// Places scripted orders on given bars, remembering their ids.
#[derive(Debug, Clone, Copy)]
struct Script;

#[derive(Default)]
struct Ids(HashMap<&'static str, OrderId>);
impl State for Ids {}

impl Payable for Script {
    type State = Ids;

    fn execute(&self, ctx: &mut Ctx, ids: &mut Ids) -> ControlFlow<Stop> {
        let t = ctx.ticker();
        let order = |kind, side, qty| Order::new(t, side, kind, qty);
        match ctx.series().len() {
            // Day 0.
            1 => {
                ids.0.insert("market", ctx.buy(10.0));
                let limit = OrderKind::Limit { price: 97.5 };
                ids.0
                    .insert("limit", ctx.submit(order(limit, Side::Buy, 10.0)));
                let breakout = OrderKind::Stop { trigger: 105.5 };
                ids.0
                    .insert("stop", ctx.submit(order(breakout, Side::Buy, 5.0)));
                let stop_limit = OrderKind::StopLimit {
                    trigger: 106.5,
                    price: 106.8,
                };
                ids.0
                    .insert("stop-limit", ctx.submit(order(stop_limit, Side::Buy, 5.0)));
                // Time in force.
                let low = OrderKind::Limit { price: 90.0 };
                let day = order(low, Side::Buy, 1.0).with_time_in_force(TimeInForce::Day);
                ids.0.insert("day", ctx.submit(day));
                let until = OffsetDateTime::from_unix_timestamp(common::day(4)).unwrap();
                let gtd = order(OrderKind::Limit { price: 95.0 }, Side::Buy, 1.0)
                    .with_time_in_force(TimeInForce::GTD(until.unix_timestamp()));
                ids.0.insert("gtd", ctx.submit(gtd));
                // The volume limit (10% of 10,000 per bar) splits big orders.
                let big = |tif| Order::market(t, Side::Buy, 1_500.0).with_time_in_force(tif);
                ids.0.insert("ioc", ctx.submit(big(TimeInForce::IOC)));
                ids.0.insert("fok", ctx.submit(big(TimeInForce::FOK)));
                ids.0.insert("aon", ctx.submit(big(TimeInForce::AON)));
                // Far below the market: cancelled later.
                ids.0.insert(
                    "cancel-me",
                    ctx.submit(order(OrderKind::Limit { price: 50.0 }, Side::Buy, 1.0)),
                );
                // Far above the market: moved closer later.
                ids.0.insert(
                    "modify-me",
                    ctx.submit(order(OrderKind::Limit { price: 120.0 }, Side::Sell, 10.0)),
                );
            }
            // Day 2.
            3 => {
                ctx.cancel(ids.0["cancel-me"]);
                let trailing = OrderKind::TrailingStop {
                    offset: Trail::Percent(0.03),
                };
                ids.0
                    .insert("trailing", ctx.submit(order(trailing, Side::Sell, 10.0)));
            }
            // Day 7.
            8 => ctx.modify(
                ids.0["modify-me"],
                Modify {
                    kind: Some(OrderKind::Limit { price: 102.5 }),
                    ..Modify::default()
                },
            ),
            _ => {}
        }
        ControlFlow::Continue(())
    }
}

/// Order ids are given in submission order.
const NAMES: [&str; 12] = [
    "market",
    "limit",
    "stop",
    "stop-limit",
    "day",
    "gtd",
    "ioc",
    "fok",
    "aon",
    "cancel-me",
    "modify-me",
    "trailing",
];

fn name(id: OrderId) -> &'static str {
    NAMES.get(id as usize).copied().unwrap_or("?")
}

fn main() {
    let bars = vec![
        bar(0, 100.0, 101.0, 99.0, 100.0),
        bar(1, 100.0, 102.0, 99.0, 101.0),
        bar(2, 101.0, 103.0, 100.0, 102.0),
        bar(3, 102.0, 106.0, 101.0, 105.0), // breakout
        bar(4, 105.0, 107.0, 103.0, 104.0),
        bar(5, 104.0, 104.0, 97.0, 98.0), // drop
        bar(6, 98.0, 99.0, 95.0, 96.0),
        bar(7, 96.0, 100.0, 95.0, 99.0),
        bar(8, 99.0, 103.0, 98.0, 102.0),
        bar(9, 102.0, 104.0, 101.0, 103.0),
    ];
    let config = daily(&["X"], 10)
        .with_cash(1_000_000.0)
        .with_volume_limit(0.1);
    let mut engine = Engine::new(config, Script);
    engine.add_data("X", bars).unwrap();
    let result = engine.run().unwrap();

    println!("Fills:");
    for f in &result.fills {
        println!(
            "  {:<10}  day {}  {:?} {:>6} @ {:.2}",
            name(f.order_id),
            (f.timestamp - common::day(0)) / common::DAY,
            f.side,
            f.quantity,
            f.price
        );
    }
    println!("Left the book without filling (completely):");
    for u in &result.unfilled {
        println!(
            "  {:<10}  {:?}, filled {}",
            name(u.order_id),
            u.reason,
            u.filled
        );
    }
    println!("Still open at the end:");
    for (id, order) in &result.open_orders {
        println!(
            "  {:<10}  {:?} {:?} {}",
            name(*id),
            order.kind,
            order.side,
            order.quantity
        );
    }
}
