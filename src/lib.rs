//! # woulda
//!
//! A backtesting library: what *would* a trading strategy have done on past
//! market data?
//!
//! A strategy has two kinds of parts:
//!
//! - [`Rule`](rule::Rule)s are conditions. They read the market and the
//!   portfolio and answer `true` or `false`, and cannot trade: they only get
//!   a read-only [`View`](backtest::View). Most come from
//!   [indicators](indicator) compared with `.above()`, `.below()`,
//!   `.crosses_above()` and `.crosses_below()`, and combine with `.and()`,
//!   `.or()` and `.not()`.
//! - [`Payable`](rule::Payable)s may open and close positions, through a
//!   [`Ctx`](backtest::Ctx). `rule.then(payable)` runs one where a rule holds,
//!   and `payable.also(other)` runs several.
//!
//! The [`Engine`](backtest::Engine) runs a payable over every ticker's bars
//! and returns a [`BacktestResult`](result::BacktestResult), which
//! [`Metrics`](metrics::Metrics) summarizes.
//!
//! ```ignore
//! use woulda::prelude::*; // the traits, engine, settings and indicators
//!
//! // Buy 10% of equity on an RSI dip in an uptrend, while SPY is not weak.
//! let entry = Source::Close
//!     .above(Sma::new(200))
//!     .and(Rsi::default().below(30.0))
//!     .and(Rsi::default().of("SPY").above(45.0))
//!     .then(BuyTenPercent);        // your own payable: ctx.buy_percent(0.1)
//!
//! let config = Config::new(vec!["AAPL", "NVDA"], Fee(FeeKind::Constant(1.0)), range, Interval::D1)
//!     .with_references(vec!["SPY"])   // data only, never traded
//!     .with_warmup(Warmup::Bars(250)); // indicators ready on day one
//!
//! let mut engine = Engine::new(config, entry);
//! engine.fetch_data().await?;          // Yahoo Finance (feature `yahoo`)
//! let result = engine.run_parallel()?; // or `run()`
//! println!("{}", Metrics::compute(&result, 0.03));
//! ```
//!
//! ## How a run works
//!
//! 1. **Data** is snapped to the bar grid, filtered to the date range,
//!    sorted and validated ([`data`]). Bad bars stop the run, or are dropped
//!    and reported under [`DataPolicy::Lenient`](backtest::config::DataPolicy).
//! 2. **Prepare**: [`Payable::prepare`](rule::Payable::prepare) runs once per
//!    ticker, so every indicator is computed once per run, not per bar.
//! 3. **The slot loop** walks every timestamp any ticker has a bar on. On
//!    each slot, open orders fill on the new bars, the account is valued,
//!    then the rule runs once per ticker that has a bar, with that ticker's
//!    own state. Orders fill from the next bar on, so a decision never
//!    trades on the bar it saw. See [`backtest::engine`] for the details.
//!
//! ## What is modelled
//!
//! - Market, limit, stop, stop-limit, trailing orders, brackets, time in
//!   force, cancel and modify ([`backtest::order`]).
//! - Fees, slippage, volume limits with partial fills, fitting orders to
//!   the cash available ([`backtest::config`]).
//! - Cash or margin accounts: short selling, leverage, interest, borrow
//!   fees. Margin calls during the bar fill at the liquidation price (or
//!   the open after a gap), with an optional penalty, partial liquidation,
//!   and finer bars to resolve what happened inside a bar.
//! - Futures and perpetual swaps (features `futures` and `crypto`):
//!   multipliers, per-contract margins, leverage, cross or isolated margin,
//!   maintenance tiers, funding and bankruptcy ([`backtest::instrument`]).
//! - Several currencies, converted at an exchange-rate ticker.
//! - Dividends, splits and delistings ([`data::CorporateAction`]).
//! - Round-trip trades and performance [`metrics`].
//!
//! ## Writing your own pieces
//!
//! - An **indicator** implements [`Indicator::value`](indicator::Indicator::value)
//!   over the bars up to now. It then compares, combines and nests like the
//!   built-in ones.
//! - A **rule** (condition) implements [`Rule::holds`](rule::Rule::holds)
//!   on a read-only [`View`](backtest::View).
//! - A **payable** (action) implements [`Payable::execute`](rule::Payable::execute)
//!   on a [`Ctx`](backtest::Ctx). It returns `Continue` when done,
//!   `Break(Stop::Fail)` to withdraw its own orders, or `Break(Stop::Veto)`
//!   to cancel the ticker's step.
//! - Both keep per-ticker memory in their [`State`](rule::State), and
//!   precomputed indicator values in a [`Column`](indicator::Column).
//!
//! ## Features
//!
//! - `yahoo` (default): download data with [`Engine::fetch_data`](backtest::Engine::fetch_data).
//! - `parallel` (default): [`Engine::run_parallel`](backtest::Engine::run_parallel)
//!   and [`Engine::sweep`](backtest::Engine::sweep), with rayon.
//! - `futures`: futures contracts (`Instrument::Future`).
//! - `crypto`: perpetual swaps (`Instrument::Perpetual`).
//! - `serde`: `Serialize` and `Deserialize` on [`Config`](backtest::Config),
//!   [`BacktestResult`](result::BacktestResult), [`Metrics`](metrics::Metrics)
//!   and every type they hold. Dates are RFC 3339 strings.

#![warn(missing_docs)]

pub mod backtest;
pub mod calendar;
pub mod data;
pub mod indicator;
pub mod metrics;
pub mod portfolio;
pub mod prelude;
pub mod result;
pub mod rule;
#[cfg(feature = "serde")]
mod serde_util;
