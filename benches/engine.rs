//! Criterion benchmarks of a full backtest on synthetic data.
//!
//! `cargo bench --bench engine`. For profiling, build with
//! `cargo bench --bench engine --profile profiling --no-run` and run the
//! binary under samply with `--bench --profile-time 10 <filter>`.

use std::ops::ControlFlow;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use time::OffsetDateTime;
use woulda::{
    backtest::{
        Config, Ctx, Engine, View,
        config::{DateRange, Fee, FeeKind},
    },
    data::{BarData, Interval},
    indicator::{
        Indicator, Source, average::Ema, average::Sma, momentum::Macd, momentum::Rsi, trend::Adx,
        volatility::Bollinger, volume::Obv,
    },
    rule::{Payable, Rule, Stop},
};

const DAY: i64 = 86_400;

/// Synthetic daily bar.
struct Raw {
    t: i64,
    o: f64,
    h: f64,
    l: f64,
    c: f64,
    v: u64,
}

impl BarData for Raw {
    fn timestamp(&self) -> i64 {
        self.t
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
    fn adjclose(&self) -> f64 {
        self.c
    }
}

/// Random walk from a seeded LCG, so every run gets the same data.
fn walk(seed: u64, bars: usize) -> Vec<Raw> {
    let mut s = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    let mut next = move || {
        s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (s >> 11) as f64 / (1u64 << 53) as f64
    };
    let mut price = 100.0;
    (0..bars)
        .map(|i| {
            let open = price;
            price *= 1.0 + (next() - 0.495) * 0.04;
            let close = price;
            let high = open.max(close) * (1.0 + next() * 0.01);
            let low = open.min(close) * (1.0 - next() * 0.01);
            Raw {
                t: i as i64 * DAY,
                o: open,
                h: high,
                l: low,
                c: close,
                v: 1_000 + (next() * 10_000.0) as u64,
            }
        })
        .collect()
}

/// Buys a fixed amount when flat and nothing is pending; sells when held.
struct Flip;

impl Payable for Flip {
    type State = ();
    fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
        let t = ctx.ticker();
        if ctx.pending_orders().next().is_some() {
            return ControlFlow::Break(Stop::Fail);
        }
        let Some(close) = ctx.bar().map(|b| b.close()) else {
            return ControlFlow::Break(Stop::Fail);
        };
        if ctx.portfolio().holds(t) {
            ctx.sell(ctx.portfolio().position(t).quantity());
        } else {
            ctx.buy((500.0 / close).floor().max(1.0));
        }
        ControlFlow::Continue(())
    }
}

/// The benchmark strategy, with `period` bars for the long-term trend.
fn strategy(period: usize) -> impl Payable<State: Send> + Sync + use<> {
    conditions(period).then(Flip)
}

/// The entry conditions of [`strategy`].
fn conditions(period: usize) -> impl Rule<State: Send> + Sync + use<> {
    let trend = Source::Close
        .above(Sma::new(period))
        .and(Ema::new(20).above(Ema::new(50)))
        .and(Adx::default().map(|a| a.adx).above(15.0));
    let pullback = Rsi::default()
        .below(45.0)
        .or(Source::Close.below(Bollinger::default().map(|b| b.lower)));
    let momentum = Macd::default()
        .map(|m| m.macd)
        .crosses_above(Macd::default().map(|m| m.signal))
        .and(Obv.above(Sma::new(20).on(Obv)));
    trend.and(pullback.or(momentum))
}

/// Config of the benchmark: daily bars from 1970, $1M cash, $1 fees.
fn engine_config(names: &[String], bars: usize) -> Config {
    let range = DateRange::new(
        OffsetDateTime::from_unix_timestamp(0).unwrap(),
        OffsetDateTime::from_unix_timestamp(bars as i64 * DAY).unwrap(),
    )
    .unwrap();
    Config::new(names, Fee(FeeKind::Constant(1.0)), range, Interval::D1).with_cash(1_000_000.0)
}

/// Engine for `rule` on the synthetic data of `tickers` tickers.
fn engine<R: Payable>(tickers: usize, bars: usize, rule: R) -> Engine<R> {
    let names: Vec<String> = (0..tickers).map(|i| format!("T{i}")).collect();
    let mut engine = Engine::new(engine_config(&names, bars), rule);
    for (i, name) in names.iter().enumerate() {
        engine
            .add_data(name, walk(i as u64, bars))
            .expect("ticker is in the config");
    }
    engine
}

/// Sweep variants: the trend period.
const PERIODS: [usize; 8] = [50, 75, 100, 125, 150, 175, 200, 250];

fn bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("engine");
    group.sample_size(20);
    for (tickers, bars) in [(20, 2_500), (100, 2_500)] {
        let id = format!("{tickers}x{bars}");
        let single = engine(tickers, bars, strategy(200));
        group.bench_with_input(BenchmarkId::new("run", &id), &single, |b, e| {
            b.iter(|| e.run().expect("valid data"))
        });
        group.bench_with_input(BenchmarkId::new("run_parallel", &id), &single, |b, e| {
            b.iter(|| e.run_parallel().expect("valid data"))
        });
        group.bench_with_input(BenchmarkId::new("sweep8", &id), &single, |b, e| {
            b.iter(|| e.sweep(&PERIODS, |&p| strategy(p)))
        });
    }
    // Where a run's time goes: the slot loop alone (no indicators, an order
    // every other bar), and indicator preparation alone (nothing trades).
    let flip = engine(20, 2_500, Flip);
    group.bench_function("loop_only/20x2500", |b| {
        b.iter(|| flip.run().expect("valid data"))
    });
    let prep = engine(20, 2_500, strategy(200));
    group.bench_function("prepare_only/20x2500", |b| {
        b.iter(|| prep.sweep(&[0usize], |_| conditions(200).and(Never).then(Flip)))
    });
    group.finish();
}

/// Never holds: nothing is ever submitted.
struct Never;

impl Rule for Never {
    type State = ();
    fn holds(&self, _: &View, _: &mut ()) -> bool {
        false
    }
    fn known(&self, _: &(), _: usize) -> Option<bool> {
        Some(false)
    }
}

/// One strategy of the grid: trend period, fast and slow EMA, RSI dip level.
type Params = (usize, (usize, usize), f64);

/// 64 combinations of rules and indicators, sharing some indicators and not
/// others, like a strategy search would generate.
fn grid() -> Vec<Params> {
    let mut grid = Vec::new();
    for trend in [50, 100, 200, 250] {
        for emas in [(5, 20), (10, 30), (20, 50), (50, 100)] {
            for rsi in [30.0, 40.0, 50.0, 60.0] {
                grid.push((trend, emas, rsi));
            }
        }
    }
    grid
}

/// Strategy of the grid.
fn grid_strategy(&(trend, (fast, slow), rsi): &Params) -> impl Payable<State: Send> + Sync + use<> {
    Source::Close
        .above(Sma::new(trend))
        .and(Ema::new(fast).above(Ema::new(slow)))
        .and(
            Rsi::default()
                .below(rsi)
                .or(Source::Close.below(Bollinger::default().map(|b| b.lower))),
        )
        .then(Flip)
}

/// Strategy search: many strategies over the same data. Throughput is in
/// strategies per second.
fn search(c: &mut Criterion) {
    let grid = grid();
    let mut group = c.benchmark_group("search");
    group.sample_size(10);
    group.throughput(Throughput::Elements(grid.len() as u64));
    for (tickers, bars) in [(100, 5_000), (500, 2_500)] {
        let e = engine(tickers, bars, grid_strategy(&grid[0]));
        group.bench_with_input(
            BenchmarkId::new("sweep64", format!("{tickers}x{bars}")),
            &e,
            |b, e| b.iter(|| e.sweep(&grid, grid_strategy)),
        );
    }
    group.finish();
}

criterion_group!(benches, bench, search);
criterion_main!(benches);
