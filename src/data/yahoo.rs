//! Market data from Yahoo Finance (feature `yahoo`).
//!
//! [`Engine::fetch_data`](crate::backtest::Engine::fetch_data) uses this.
//! Yahoo prices are adjusted for splits, not for dividends: dividends come
//! as corporate actions and are paid in cash. Yahoo sometimes adds a live,
//! off-grid bar or empty bars; [`DataPolicy::Lenient`](crate::backtest::config::DataPolicy::Lenient)
//! drops them.

use time::OffsetDateTime;
use yahoo_finance_api::{self, Quote, YahooConnector, YahooError};

use crate::data::{Bar, CorporateAction, CorporateActionKind, Interval};

impl From<Quote> for Bar {
    fn from(q: Quote) -> Self {
        Self {
            timestamp: q.timestamp,
            open: q.open,
            high: q.high,
            low: q.low,
            volume: q.volume,
            close: q.close,
            adjclose: q.adjclose,
            known_at: q.timestamp,
        }
    }
}

impl Interval {
    /// Yahoo's name for this interval, e.g. `"1d"`.
    pub fn as_yahoo(&self) -> &'static str {
        match self {
            Self::M1 => "1m",
            Self::M5 => "5m",
            Self::M15 => "15m",
            Self::M30 => "30m",
            Self::H1 => "1h",
            Self::D1 => "1d",
            Self::W1 => "1wk",
        }
    }
}

/// A Yahoo connector, for calling [`get_data`] directly.
///
/// # Errors
///
/// If the HTTP client cannot be built.
pub fn init_yahoo() -> Result<YahooConnector, YahooError> {
    YahooConnector::new()
}

/// Downloads the bars and dividends of `ticker` between `start` and `end`.
///
/// Yahoo prices are adjusted for splits but not for dividends, so the
/// dividends are returned as corporate actions to be paid in cash. Splits
/// are not returned: applying them would count them twice.
pub async fn get_data(
    provider: &YahooConnector,
    ticker: &str,
    start: OffsetDateTime,
    end: OffsetDateTime,
    interval: Interval,
) -> Result<(Vec<Bar>, Vec<CorporateAction>), YahooError> {
    let resp = provider
        .get_quote_history_interval(ticker, start, end, interval.as_yahoo())
        .await?;
    let bars = resp.quotes()?.into_iter().map(Bar::from).collect();
    // A ticker without dividends has no dividend section.
    let dividends = resp
        .dividends()
        .unwrap_or_default()
        .into_iter()
        .map(|d| CorporateAction {
            timestamp: d.date,
            kind: CorporateActionKind::Dividend { amount: d.amount },
        })
        .collect();
    Ok((bars, dividends))
}
