//! Writing your own action (`Payable`): precompute values once per ticker
//! in `prepare`, read them per bar from a `Column`, keep per-ticker state,
//! and declare idle bars so the engine skips them.
//!
//! `cargo run --example custom_action`

mod common;

use std::ops::ControlFlow;

use common::{daily, walk};
use woulda::{
    backtest::{
        Ctx, Engine,
        order::{Order, OrderKind, Side},
    },
    data::BarData,
    indicator::{Column, Series, average::Sma, volatility::Atr},
    metrics::Metrics,
    rule::{Payable, State, Stop},
};

/// Buys on a close above the 50-day SMA, with a stop 2 ATR below the
/// entry, sized to risk a fraction of the equity. Sells when the close
/// falls under the SMA.
#[derive(Debug, Clone, Copy)]
struct AtrTrend {
    risk_fraction: f64,
}

/// Per-ticker memory.
#[derive(Default)]
struct TrendState {
    /// ATR of every bar, computed once in `prepare`.
    atr: Column<f64>,
    /// Whether each bar closed above its SMA.
    above: Vec<bool>,
    /// Set when this action bought, cleared when it exited.
    in_trade: bool,
}
impl State for TrendState {}

impl Payable for AtrTrend {
    type State = TrendState;

    // Once per ticker, before the run, with every bar it will have. Store
    // only values where bar i depends on bars 0..=i.
    fn prepare(&self, series: &Series<'_>, state: &mut TrendState) {
        state.atr = Column::compute(&Atr::default(), series);
        let sma = Column::compute(&Sma::new(50), series);
        state.above = (0..series.len())
            .map(|i| sma.get(i).is_some_and(|s| series[i].close() > s))
            .collect();
    }

    fn execute(&self, ctx: &mut Ctx, state: &mut TrendState) -> ControlFlow<Stop> {
        let ticker = ctx.ticker();
        let i = ctx.series().len() - 1;
        let above = state.above[i];
        let held = ctx.portfolio().position(ticker).quantity();
        if held == 0.0 && above && ctx.pending_orders().next().is_none() {
            let (Some(atr), Some(bar)) = (state.atr.at(ctx), ctx.bar()) else {
                return ControlFlow::Continue(());
            };
            // Size so a stop hit loses `risk_fraction` of the equity.
            let distance = 2.0 * atr;
            let quantity = ctx.risk_size(ctx.portfolio().equity() * self.risk_fraction, distance);
            if quantity < 1.0 {
                // Withdraws anything this action submitted on this step.
                return ControlFlow::Break(Stop::Fail);
            }
            ctx.buy(quantity);
            let stop = OrderKind::Stop {
                trigger: bar.close() - distance,
            };
            ctx.submit(Order::new(ticker, Side::Sell, stop, quantity));
            state.in_trade = true;
        } else if held > 0.0 && !above {
            ctx.close_position(); // also cancels the stop
            state.in_trade = false;
        } else if held == 0.0 && state.in_trade && ctx.pending_orders().next().is_none() {
            state.in_trade = false; // the stop filled
        }
        ControlFlow::Continue(())
    }

    // Bars where nothing can happen: below the SMA and not in a trade. The
    // engine does not call `execute` there. Only answer `true` when sure.
    fn idle(&self, state: &TrendState, i: usize) -> bool {
        !state.in_trade && !state.above.get(i).copied().unwrap_or(false)
    }
}

fn main() {
    let strategy = AtrTrend {
        risk_fraction: 0.01,
    };
    let mut engine = Engine::new(daily(&["X", "Y"], 600), strategy);
    engine.add_data("X", walk(21, 600, 80.0)).unwrap();
    engine.add_data("Y", walk(22, 600, 30.0)).unwrap();
    let result = engine.run().unwrap();
    println!("{}", Metrics::compute(&result, 0.0));
    common::print_fills(&result, &["X", "Y"]);
}
