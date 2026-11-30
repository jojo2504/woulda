//! Bring your own data: any type implementing `BarData` can be added to
//! the engine. Here, bars parsed from CSV text.
//!
//! `cargo run --example custom_data`

mod common;

use common::{BuyPercent, ExitAll, daily};
use woulda::{
    backtest::Engine,
    data::BarData,
    indicator::{Indicator, Source, average::Sma},
    rule::{Payable, Rule},
};

/// Your own bar type, e.g. a row of your database.
struct Row {
    unix: i64,
    o: f64,
    h: f64,
    l: f64,
    c: f64,
    v: u64,
}

impl BarData for Row {
    fn timestamp(&self) -> i64 {
        self.unix
    }
    fn open(&self) -> f64 {
        self.o
    }
    fn high(&self) -> f64 {
        self.h
    }
    fn low(&self) -> f64 {
        self.l
    }
    fn volume(&self) -> u64 {
        self.v
    }
    fn close(&self) -> f64 {
        self.c
    }
    // No dividend adjustment in this source.
    fn adjclose(&self) -> f64 {
        self.c
    }
}

const CSV: &str = "\
time,open,high,low,close,volume
1704067200,100.0,101.0,99.0,100.5,1000
1704153600,100.5,102.0,100.0,101.8,1200
1704240000,101.8,103.5,101.5,103.0,1500
1704326400,103.0,103.2,100.8,101.0,1300
1704412800,101.0,101.5,99.5,99.8,1100
1704499200,99.8,100.2,98.0,98.5,1400
1704585600,98.5,101.0,98.2,100.9,1600
1704672000,100.9,102.5,100.5,102.2,1500";

fn parse(csv: &str) -> Vec<Row> {
    csv.lines()
        .skip(1)
        .map(|line| {
            let f: Vec<&str> = line.split(',').collect();
            Row {
                unix: f[0].parse().unwrap(),
                o: f[1].parse().unwrap(),
                h: f[2].parse().unwrap(),
                l: f[3].parse().unwrap(),
                c: f[4].parse().unwrap(),
                v: f[5].parse().unwrap(),
            }
        })
        .collect()
}

fn main() {
    let strategy = Source::Close
        .above(Sma::new(3))
        .then(BuyPercent(1.0))
        .also(Source::Close.below(Sma::new(3)).then(ExitAll));

    // Timestamps are snapped to the daily grid (00:00 UTC), whatever time
    // of day the source uses. Bars are validated when the run starts.
    let mut engine = Engine::new(daily(&["ACME"], 30), strategy);
    engine
        .add_data("ACME", parse(CSV))
        .expect("ACME is in the config");
    let result = engine.run().expect("valid data");

    for point in &result.equity_curve {
        let date = time::OffsetDateTime::from_unix_timestamp(point.timestamp)
            .unwrap()
            .date();
        println!(
            "{date}  equity {:>9.2}  cash {:>9.2}",
            point.equity, point.cash
        );
    }
    common::print_fills(&result, &["ACME"]);
}
