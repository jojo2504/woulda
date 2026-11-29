//! Errors raised before a backtest starts.

use thiserror::Error;

use crate::backtest::config::{Currency, Ticker};
use crate::data::DataIssue;

/// The backtest cannot start.
#[derive(Debug, Clone, Error, PartialEq)]
pub enum SetupError {
    /// The config lists no ticker.
    #[error("no data in the engine, did you import data ?")]
    NoData,
    /// A ticker is listed twice in the config.
    #[error("ticker {0} is listed twice in the config")]
    DuplicateTicker(Ticker),
    /// Data was added for, or a rule reads (see
    /// [`Indicator::of`](crate::indicator::Indicator::of)), a ticker the
    /// config does not list.
    #[error("ticker {0} is not in the config")]
    UnknownTicker(String),
    /// A ticker has no bar inside the date range.
    #[error("no bars for {0} inside the date range")]
    MissingData(Ticker),
    /// A ticker trades in a currency with no exchange rate
    /// (see [`Config::with_fx`](crate::backtest::Config::with_fx)).
    #[error("no exchange rate for {0}: add one with Config::with_fx")]
    MissingFx(Currency),
    /// A corporate action has a non-finite, zero or negative amount.
    #[error("invalid corporate action for {ticker} at {timestamp}")]
    InvalidCorporateAction {
        /// Ticker of the action.
        ticker: Ticker,
        /// Its timestamp.
        timestamp: i64,
    },
    /// A [`sweep_with`](crate::backtest::Engine::sweep_with) variant
    /// changed a setting that decides which data is loaded.
    #[error("a sweep variant changed the tickers, dates, interval, warm-up or data policy")]
    SweepChangesData,
    /// A bar failed validation.
    #[error("invalid bar for {ticker} at {timestamp}: {issue}")]
    InvalidData {
        /// Ticker of the bad bar.
        ticker: Ticker,
        /// Slot of the bad bar (UTC seconds).
        timestamp: i64,
        /// What is wrong with it.
        issue: DataIssue,
    },
}
