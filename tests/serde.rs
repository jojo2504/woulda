#![cfg(feature = "serde")]

use time::macros::datetime;
use woulda::backtest::Config;
use woulda::backtest::config::TickerId;
use woulda::backtest::config::{DateRange, Fee, FeeKind};
use woulda::data::Interval;
use woulda::metrics::Metrics;
use woulda::result::{BacktestResult, Direction, EquityPoint, Trade};

fn range() -> DateRange {
    DateRange::new(
        datetime!(2020-01-01 0:00 UTC),
        datetime!(2021-01-01 0:00 UTC),
    )
    .unwrap()
}

#[test]
fn config_round_trips() {
    let range = range();
    let config = Config::new(
        ["AAPL", "SPY"],
        Fee(FeeKind::Percentage(0.001)),
        range,
        Interval::D1,
    )
    .with_slippage(0.001)
    .with_references(["QQQ"]);

    let json = serde_json::to_string(&config).unwrap();
    let back: Config = serde_json::from_str(&json).unwrap();

    assert_eq!(back.tickers(), config.tickers());
    assert_eq!(back.date_range(), config.date_range());
}

#[test]
fn date_range_is_rfc3339() {
    let json = serde_json::to_string(&range()).unwrap();
    assert!(json.contains("2020-01-01T00:00:00Z"), "{json}");
}

#[test]
fn result_round_trips() {
    let equity_curve = vec![
        EquityPoint {
            timestamp: 1_577_836_800,
            equity: 100_000.0,
            cash: 100_000.0,
            gross_exposure: 0.0,
            cash_return: 0.0,
        },
        EquityPoint {
            timestamp: 1_609_459_200,
            equity: 110_000.0,
            cash: 90_000.0,
            gross_exposure: 20_000.0,
            cash_return: 0.0,
        },
    ];
    let trades = vec![Trade {
        // TickerId's field is crate-private, so build it through its serde form.
        ticker: serde_json::from_str::<TickerId>("0").unwrap(),
        direction: Direction::Long,
        entry_time: 1_577_836_800,
        exit_time: Some(1_609_459_200),
        quantity: 10.0,
        entry_price: 100.0,
        exit_price: Some(110.0),
        pnl: 100.0,
        fees: 1.0,
        cost: 1_000.0,
    }];
    let result = BacktestResult {
        equity_curve,
        trades,
        ..Default::default()
    };

    let json = serde_json::to_string(&result).unwrap();
    let back: BacktestResult = serde_json::from_str(&json).unwrap();
    assert_eq!(back, result);
}

#[test]
fn metrics_round_trip() {
    let equity_curve = vec![
        EquityPoint {
            timestamp: 1_577_836_800,
            equity: 100_000.0,
            cash: 100_000.0,
            gross_exposure: 0.0,
            cash_return: 0.0,
        },
        EquityPoint {
            timestamp: 1_609_459_200,
            equity: 110_000.0,
            cash: 110_000.0,
            gross_exposure: 0.0,
            cash_return: 0.0,
        },
    ];
    let result = BacktestResult {
        equity_curve,
        ..Default::default()
    };
    let metrics = Metrics::compute(&result, 0.0);

    let json = serde_json::to_string(&metrics).unwrap();
    let back: Metrics = serde_json::from_str(&json).unwrap();
    assert_eq!(back, metrics);
}

#[test]
fn portfolio_position_flags_round_trip() {
    use std::ops::ControlFlow;
    use woulda::backtest::{Config, Ctx, Engine};
    use woulda::data::BarData;
    use woulda::rule::Payable;

    struct Raw(i64, f64);
    impl BarData for Raw {
        fn timestamp(&self) -> i64 {
            self.0
        }
        fn open(&self) -> f64 {
            self.1
        }
        fn high(&self) -> f64 {
            self.1
        }
        fn low(&self) -> f64 {
            self.1
        }
        fn close(&self) -> f64 {
            self.1
        }
        fn adjclose(&self) -> f64 {
            self.1
        }
        fn volume(&self) -> u64 {
            1_000
        }
    }
    struct BuyOnce;
    impl Payable for BuyOnce {
        type State = ();
        fn execute(&self, ctx: &mut Ctx<'_>, _: &mut ()) -> ControlFlow<woulda::rule::Stop> {
            if !ctx.portfolio().holds(ctx.ticker()) && ctx.pending_orders().next().is_none() {
                ctx.buy(10.0);
            }
            ControlFlow::Continue(())
        }
    }

    let cfg = Config::new(["AAPL"], Fee(FeeKind::Constant(1.0)), range(), Interval::D1);
    let mut eng = Engine::new(cfg, BuyOnce);
    let start = range().start.unix_timestamp();
    eng.add_data(
        "AAPL",
        vec![
            Raw(start, 100.0),
            Raw(start + 86_400, 105.0),
            Raw(start + 2 * 86_400, 110.0),
        ],
    )
    .unwrap();
    let res = eng.run().unwrap();
    let pos = res
        .portfolio
        .position(serde_json::from_str::<TickerId>("0").unwrap());
    assert_eq!(pos.last_price(), Some(110.0));
    assert_eq!(pos.last_update(), Some(start + 2 * 86_400));

    let json = serde_json::to_string(&res).unwrap();
    let back: BacktestResult = serde_json::from_str(&json).unwrap();
    assert_eq!(back, res);
}
