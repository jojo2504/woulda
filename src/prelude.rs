//! Everything a strategy usually needs, in one import:
//!
//! ```
//! use woulda::prelude::*;
//!
//! let entry = Source::Close
//!     .above(Sma::new(200))
//!     .and(Rsi::default().below(30.0));
//! let config = Config::new(
//!     ["AAPL"],
//!     Fee(FeeKind::Percentage(0.001)),
//!     DateRange::new(
//!         time::macros::datetime!(2024-01-01 0:00 UTC),
//!         time::macros::datetime!(2025-01-01 0:00 UTC),
//!     )
//!     .unwrap(),
//!     Interval::D1,
//! )
//! .with_warmup(Warmup::Bars(200));
//! # let _ = (entry, config);
//! ```
//!
//! It brings in:
//! - the traits: [`Indicator`], [`Rule`], [`Payable`], [`State`], [`BarData`];
//! - the engine, its settings, orders and results;
//! - every built-in indicator, from all six groups.
//!
//! Names you define yourself take precedence over the indicators brought in
//! by the glob imports, so a local `Candle` type still works.

pub use crate::backtest::config::{
    DataPolicy, DateRange, EntryTiebreak, Fee, FeeKind, Liquidation, Margin, Rate, Ticker,
    TickerId, Warmup,
};
pub use crate::backtest::instrument::Instrument;
#[cfg(feature = "futures")]
pub use crate::backtest::instrument::{Future, MarginRate};
#[cfg(feature = "crypto")]
pub use crate::backtest::instrument::{MarginMode, Perpetual, Tier};
pub use crate::backtest::order::{
    Bracket, Fill, Modify, OpenOrder, Order, OrderId, OrderKind, Side, TimeInForce, Trail,
    Unfilled, UnfilledReason,
};
pub use crate::backtest::{Config, Ctx, Engine, PreparedData, View, errors::SetupError};
pub use crate::calendar::{Calendar, Hours, Session};
pub use crate::data::{Bar, BarData, CorporateAction, CorporateActionKind, Interval};
pub use crate::indicator::{
    Bands, Column, Indicator, Series, Source, average::*, calendar::*, momentum::*, price::*,
    session::*, transform::*, trend::*, volatility::*, volume::*,
};
pub use crate::metrics::Metrics;
pub use crate::portfolio::{Portfolio, Position};
pub use crate::result::{BacktestResult, Direction, EquityPoint, Event, Trade};
pub use crate::rule::session::{FlatBefore, FlatTime, InSession};
pub use crate::rule::{Payable, Rule, State, Stop};
