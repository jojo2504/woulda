//! Backtest settings.

use time::OffsetDateTime;

use crate::backtest::instrument::Instrument;
use crate::backtest::order::Side;
use crate::data::Interval;

/// Ticker symbol, e.g. `"AAPL"`.
///
/// Symbols are interned: every API that takes a symbol accepts any
/// `AsRef<str>` (`&str`, `String`) and stores it once for the whole program
/// (see [`intern`]), so a `Ticker` is a cheap copyable `&'static str`.
pub type Ticker = &'static str;

/// Currency code, e.g. `"USD"`. Interned like [`Ticker`].
pub type Currency = &'static str;

/// Interns a symbol or currency code: returns the one `&'static str` kept
/// for it, storing it on first use. Each distinct name is stored once for
/// the life of the program.
pub fn intern(name: &str) -> &'static str {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static NAMES: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let mut names = NAMES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(&known) = names.get(name) {
        return known;
    }
    let stored: &'static str = Box::leak(name.to_owned().into_boxed_str());
    names.insert(stored);
    stored
}

/// Position of a ticker in the [`Config`] ticker list.
///
/// The engine hands these out (see [`View::ticker`](crate::backtest::View::ticker)
/// and [`View::ticker_id`](crate::backtest::View::ticker_id)).
/// Tickers are always processed in this order, so runs are reproducible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TickerId(pub(crate) usize);

impl TickerId {
    /// Index in the config's ticker list.
    pub fn index(self) -> usize {
        self.0
    }
}

/// Time span of a backtest, as the half-open interval `[start, end)`.
///
/// `start` is inclusive and `end` is exclusive: a bar at exactly `end` is not
/// simulated. To cover a whole month, set `end` to the first instant of the
/// next month instead of `23:59:59.99`.
///
/// A bar belongs to the range when the start of its slot (see
/// [`Interval::slot`]) is inside it.
///
/// # Example
///
/// ```
/// use time::macros::datetime;
/// use woulda::backtest::config::DateRange;
///
/// // All of January 2024.
/// let january = DateRange::new(
///     datetime!(2024-01-01 0:00 UTC),
///     datetime!(2024-02-01 0:00 UTC),
/// ).unwrap();
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DateRange {
    /// First instant included in the backtest.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub start: OffsetDateTime,
    /// First instant excluded from the backtest.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub end: OffsetDateTime,
}

/// A [`DateRange`] would be empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("empty date range: start {start} is not before end {end}")]
pub struct DateRangeError {
    /// The start given.
    pub start: OffsetDateTime,
    /// The end given.
    pub end: OffsetDateTime,
}

impl DateRange {
    /// Creates a range from `start` (inclusive) to `end` (exclusive).
    ///
    /// # Errors
    ///
    /// [`DateRangeError`] if `start >= end`, because the range would be empty.
    pub fn new(start: OffsetDateTime, end: OffsetDateTime) -> Result<Self, DateRangeError> {
        if start < end {
            Ok(Self { start, end })
        } else {
            Err(DateRangeError { start, end })
        }
    }
}

/// How a trade's fee is computed from its notional (`price * quantity`).
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FeeKind {
    /// Constant fee per trade, like Trade Republic.
    Constant(f64),
    /// Fraction of the notional: `0.001` is 0.1%.
    Percentage(f64),
    /// Flat `fee_before_limit` while the notional is at most `limit`,
    /// then `fee_after_limit` as a fraction of the notional.
    FlatThenPercentage {
        /// Notional up to which the flat fee applies.
        limit: f64,
        /// Flat fee for trades up to `limit`.
        fee_before_limit: f64,
        /// Fraction of the notional for trades above `limit`.
        fee_after_limit: f64,
    },
    /// Fee per unit traded (share or contract), like futures commissions.
    PerUnit(f64),
}

/// Trading fees.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Fee(pub FeeKind);

impl Fee {
    /// Fee for one trade of `quantity` units and the given notional.
    pub fn on(&self, notional: f64, quantity: f64) -> f64 {
        match self.0 {
            FeeKind::Constant(fee) => fee,
            FeeKind::PerUnit(fee) => fee * quantity,
            FeeKind::Percentage(rate) => notional * rate,
            FeeKind::FlatThenPercentage {
                limit,
                fee_before_limit,
                fee_after_limit,
            } => {
                if notional <= limit {
                    fee_before_limit
                } else {
                    notional * fee_after_limit
                }
            }
        }
    }
}

/// Default pip size: one cent, the tick of most stocks.
pub const DEFAULT_PIP_SIZE: f64 = 0.01;

/// Default starting cash.
pub const DEFAULT_CASH: f64 = 10_000.0;

/// History loaded before the start date, so indicators are ready when
/// trading starts. Warm-up bars feed [`Rule::prepare`](crate::rule::Rule::prepare)
/// and [`View::series`](crate::backtest::View::series), but no order fills and
/// no rule runs on them, and they are not in the equity curve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Warmup {
    /// No history before the start date.
    #[default]
    None,
    /// Exactly this many bars per ticker before the start date (fewer if
    /// the data does not go back that far).
    Bars(usize),
    /// Every bar in this span before the start date.
    Duration(time::Duration),
}

/// What to do with bad bars (see [`DataIssue`](crate::data::DataIssue)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DataPolicy {
    /// Refuse to run: the first bad bar is a [`SetupError`](crate::backtest::errors::SetupError).
    #[default]
    Strict,
    /// Drop bad bars and report them in
    /// [`BacktestResult::data_warnings`](crate::result::BacktestResult::data_warnings).
    /// When two bars share a slot, the one whose original timestamp is on
    /// the grid is kept (data sources often append a live, off-grid bar).
    Lenient,
}

/// Order of new entries that tie on priority: which ones
/// [`Config::with_max_positions`] admits when it cannot admit them all, and
/// the order in which the kept ones fill (see
/// [`Ctx::set_priority`](crate::backtest::Ctx::set_priority)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EntryTiebreak {
    /// A pseudo-random order drawn from the seed, the slot and the ticker
    /// symbol. Runs are reproducible, no ticker is favoured by its name or
    /// its place in the config, and reordering the tickers changes nothing.
    /// Running several seeds shows how much results depend on which ties
    /// won.
    Seeded(u64),
    /// Tickers listed first in the config go first, for configs listed in
    /// order of preference.
    TickerOrder,
}

impl Default for EntryTiebreak {
    fn default() -> Self {
        Self::Seeded(0)
    }
}

/// Annual interest rate: either a fixed fraction or read from a reference
/// ticker's close (quoted in percent, e.g. `^IRX` at `4.5` means `4.5%` = `0.045`).
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Rate {
    /// Constant annual rate as a fraction (`0.05` = 5%).
    Fixed(f64),
    /// Reference ticker's close divided by `100.0`, plus `spread`, floored at
    /// `floor`: `((close / 100.0) + spread).max(floor)`.
    Series {
        /// Reference ticker symbol (added as a reference automatically).
        #[cfg_attr(feature = "serde", serde(with = "crate::serde_util::interned"))]
        ticker: Ticker,
        /// Spread added to the series rate as a fraction (may be negative).
        spread: f64,
        /// Lower bound on the resulting annual rate, as a fraction.
        floor: f64,
    },
}

impl Default for Rate {
    fn default() -> Self {
        Self::Fixed(0.0)
    }
}

impl Rate {
    /// Convenience constructor for [`Rate::Series`] that interns `ticker`.
    pub fn series(ticker: &str, spread: f64, floor: f64) -> Self {
        Self::Series {
            ticker: intern(ticker),
            spread,
            floor,
        }
    }

    fn validate(self) {
        match self {
            Self::Fixed(r) => {
                assert!(r.is_finite() && r >= 0.0, "rate must be finite and >= 0");
            }
            Self::Series { spread, floor, .. } => {
                assert!(
                    spread.is_finite() && floor.is_finite() && floor >= 0.0,
                    "rate series spread must be finite and floor must be finite and >= 0"
                );
            }
        }
    }
}

/// Margin account settings. Without them the account is cash only: long
/// positions, paid in full.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Margin {
    /// Equity needed to add exposure, as a fraction of the gross exposure
    /// after the trade: `0.5` allows 2x leverage.
    pub initial: f64,
    /// Equity below which positions are liquidated, as a fraction of
    /// the gross exposure. Checked during every bar (against worst prices
    /// or finer intrabar bars) and at every close.
    pub maintenance: f64,
    /// Annual interest charged on negative free cash (cash excluding spot
    /// short-sale proceeds), as a fraction. Overridden when
    /// [`Config::with_margin_rate`] is set.
    pub interest_rate: f64,
    /// Annual fee on the value of short positions, as a fraction.
    pub borrow_rate: f64,
    /// Annual interest rebate earned on spot short-sale proceeds, as a
    /// fraction. Default `0.0`.
    #[cfg_attr(feature = "serde", serde(default))]
    pub short_rebate: f64,
}

impl Margin {
    /// US Reg T style: 50% initial, 25% maintenance, no interest, borrow fee,
    /// or short rebate.
    pub fn reg_t() -> Self {
        Self {
            initial: 0.5,
            maintenance: 0.25,
            interest_rate: 0.0,
            borrow_rate: 0.0,
            short_rebate: 0.0,
        }
    }

    /// Sets the interest on borrowed cash.
    pub fn with_interest_rate(mut self, rate: f64) -> Self {
        self.interest_rate = rate;
        self
    }

    /// Sets the fee on short positions.
    pub fn with_borrow_rate(mut self, rate: f64) -> Self {
        self.borrow_rate = rate;
        self
    }

    /// Sets the annual rebate earned on spot short-sale proceeds.
    pub fn with_short_rebate(mut self, rate: f64) -> Self {
        self.short_rebate = rate;
        self
    }
}

/// What happens when margin runs out. See
/// [`Config::with_liquidation_penalty`] and [`Config::with_partial_liquidation`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Liquidation {
    /// Fraction of the closed notional charged on top of the fee.
    pub penalty: f64,
    /// Close the largest losers first, only as much as needed, instead of
    /// every position.
    pub partial: bool,
}

/// Backtest settings.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Config {
    /// Every ticker: traded ones first, then references, in id order.
    #[cfg_attr(feature = "serde", serde(with = "crate::serde_util::interned_vec"))]
    pub(crate) ticker: Vec<Ticker>,
    /// Whether each ticker is data only.
    pub(crate) reference: Vec<bool>,
    /// Currency each ticker trades in.
    #[cfg_attr(feature = "serde", serde(with = "crate::serde_util::interned_vec"))]
    pub(crate) currency: Vec<Currency>,
    /// Local time of each ticker's exchange: UTC + this many seconds.
    pub(crate) session_offset: Vec<i64>,
    /// Currency of the cash account.
    #[cfg_attr(feature = "serde", serde(with = "crate::serde_util::interned"))]
    pub(crate) base_currency: Currency,
    /// Ticker quoting each foreign currency in the base currency.
    #[cfg_attr(feature = "serde", serde(with = "crate::serde_util::interned_pairs"))]
    pub(crate) fx: Vec<(Currency, Ticker)>,
    /// Fraction of the converted amount paid on every foreign trade.
    pub(crate) fx_fee: f64,
    /// Fees of the trades
    pub(crate) fee: Fee,
    pub(crate) date_range: DateRange,
    pub(crate) interval: Interval,
    pub(crate) initial_cash: f64,
    pub(crate) slippage: f64,
    /// Slippage in pips, on top of `slippage`.
    pub(crate) slippage_pips: f64,
    /// Required intrabar trade-through fraction for passive limit fills.
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) limit_penetration: f64,
    /// Price of one pip for each ticker.
    pub(crate) pip_size: Vec<f64>,
    pub(crate) margin: Option<Margin>,
    /// Annual interest rate earned on positive free cash.
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) cash_rate: Rate,
    /// Optional dynamic or fixed override for margin debit interest.
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) margin_rate: Option<Rate>,
    /// Kind of each ticker.
    pub(crate) instrument: Vec<Instrument>,
    pub(crate) liquidation: Liquidation,
    /// Finer bars that resolve what happened inside a bar.
    pub(crate) intrabar: Option<Interval>,
    pub(crate) volume_limit: Option<f64>,
    pub(crate) warmup: Warmup,
    pub(crate) data_policy: DataPolicy,
    pub(crate) fractional: bool,
    pub(crate) fit_to_cash: bool,
    /// Current time for dropping unfinished bars. `None` reads the clock.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub(crate) now: Option<i64>,
    /// Most positions open at once, over all tickers.
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) max_positions: Option<usize>,
    /// Order of tied entries beyond `max_positions`.
    #[cfg_attr(feature = "serde", serde(default))]
    pub(crate) entry_tiebreak: EntryTiebreak,
}

impl Config {
    /// Settings with [`DEFAULT_CASH`] in USD, a cash account, no slippage,
    /// no warm-up and [`DataPolicy::Strict`].
    pub fn new<S: AsRef<str>>(
        tickers: impl IntoIterator<Item = S>,
        fee: Fee,
        date_range: DateRange,
        interval: Interval,
    ) -> Self {
        let ticker: Vec<Ticker> = tickers.into_iter().map(|t| intern(t.as_ref())).collect();
        let n = ticker.len();
        Self {
            ticker,
            reference: vec![false; n],
            currency: vec!["USD"; n],
            session_offset: vec![0; n],
            base_currency: "USD",
            fx: Vec::new(),
            fx_fee: 0.0,
            fee,
            date_range,
            interval,
            initial_cash: DEFAULT_CASH,
            slippage: 0.0,
            slippage_pips: 0.0,
            limit_penetration: 0.0,
            pip_size: vec![DEFAULT_PIP_SIZE; n],
            margin: None,
            cash_rate: Rate::Fixed(0.0),
            margin_rate: None,
            instrument: vec![Instrument::Spot; n],
            liquidation: Liquidation::default(),
            intrabar: None,
            volume_limit: None,
            warmup: Warmup::None,
            data_policy: DataPolicy::Strict,
            fractional: false,
            fit_to_cash: false,
            now: None,
            max_positions: None,
            entry_tiebreak: EntryTiebreak::default(),
        }
    }

    /// Sets the starting cash.
    ///
    /// # Panics
    ///
    /// Panics if `cash` is negative or not finite.
    pub fn with_cash(mut self, cash: f64) -> Self {
        assert!(
            cash.is_finite() && cash >= 0.0,
            "cash must be finite and >= 0"
        );
        self.initial_cash = cash;
        self
    }

    /// Sets the slippage, as a fraction of the price: `0.001` makes buys
    /// fill 0.1% higher and sells 0.1% lower. It applies to market, stop,
    /// trailing-stop, triggered stop-limit and gap-through limit fills.
    /// Passive intrabar limit fills never get a worse price than the limit.
    ///
    /// # Panics
    ///
    /// Panics if `slippage` is not in `[0, 1)`.
    pub fn with_slippage(mut self, slippage: f64) -> Self {
        assert!((0.0..1.0).contains(&slippage), "slippage must be in [0, 1)");
        self.slippage = slippage;
        self
    }

    /// Requires passive intrabar limit fills (including take-profits and
    /// already-triggered stop-limits) to trade through the limit price by at
    /// least `penetration` as a fraction of the limit price: a buy limit at
    /// `p` requires `low <= p * (1 - penetration)` and a sell limit requires
    /// `high >= p * (1 + penetration)`. Gap-through opens still fill at the
    /// open (with slippage). Default `0.0` (bare touch fills).
    ///
    /// # Panics
    ///
    /// Panics if `penetration` is not in `[0, 1)`.
    pub fn with_limit_penetration(mut self, penetration: f64) -> Self {
        assert!(
            (0.0..1.0).contains(&penetration),
            "limit penetration must be in [0, 1)"
        );
        self.limit_penetration = penetration;
        self
    }

    /// Sets the slippage as a number of pips: buys fill `pips * pip size`
    /// higher and sells that much lower, like TradingView's `slippage`
    /// (in ticks). The pip size is set per ticker with
    /// [`with_pip_size`](Self::with_pip_size), [`DEFAULT_PIP_SIZE`] otherwise.
    /// It adds to [`with_slippage`](Self::with_slippage) and applies to the
    /// same fills. A sell never fills below one pip (or below its price
    /// before slippage, when that is under one pip).
    ///
    /// # Panics
    ///
    /// Panics if `pips` is negative or not finite.
    pub fn with_slippage_pips(mut self, pips: f64) -> Self {
        assert!(
            pips.is_finite() && pips >= 0.0,
            "slippage pips must be finite and >= 0"
        );
        self.slippage_pips = pips;
        self
    }

    /// Sets the price of one pip (or tick) for `ticker`, used by
    /// [`with_slippage_pips`](Self::with_slippage_pips): `0.0001` for most
    /// currency pairs, `0.25` for an E-mini future.
    ///
    /// # Panics
    ///
    /// Panics if `ticker` is not in the config, or `size` is not positive
    /// and finite.
    pub fn with_pip_size(mut self, ticker: &str, size: f64) -> Self {
        assert!(
            size.is_finite() && size > 0.0,
            "pip size must be finite and > 0"
        );
        let i = self.index(ticker).expect("with_pip_size: unknown ticker");
        self.pip_size[i] = size;
        self
    }

    /// Fill price of ticker `k` after slippage, from the price `raw` the
    /// fill model chose.
    pub(crate) fn slipped(&self, k: usize, side: Side, raw: f64) -> f64 {
        let pip = self.pip_size.get(k).copied().unwrap_or(DEFAULT_PIP_SIZE);
        let amount = self.slippage_pips * pip;
        match side {
            Side::Buy => raw * (1.0 + self.slippage) + amount,
            Side::Sell => (raw * (1.0 - self.slippage) - amount).max(pip.min(raw)),
        }
    }

    /// Adds data-only tickers, e.g. an index for
    /// [`Indicator::of`](crate::indicator::Indicator::of) or an FX rate.
    /// Rules never run on them, and orders on them are rejected.
    pub fn with_references<S: AsRef<str>>(mut self, tickers: impl IntoIterator<Item = S>) -> Self {
        for t in tickers {
            self.add_reference(intern(t.as_ref()));
        }
        self
    }

    /// Sets the currency of the cash account (default `"USD"`). Tickers
    /// whose currency was not set follow it.
    pub fn with_base_currency(mut self, currency: &str) -> Self {
        let currency = intern(currency);
        for (c, _) in self.currency.iter_mut().zip(&self.reference) {
            if *c == self.base_currency {
                *c = currency;
            }
        }
        self.base_currency = currency;
        self
    }

    /// Sets the currency `ticker` trades in. Trades are converted to the
    /// base currency at the rate of [`with_fx`](Self::with_fx).
    ///
    /// # Panics
    ///
    /// Panics if `ticker` is not in the config.
    pub fn with_currency(mut self, ticker: &str, currency: &str) -> Self {
        let i = self.index(ticker).expect("with_currency: unknown ticker");
        self.currency[i] = intern(currency);
        self
    }

    /// Uses the close of `ticker` as the price of one unit of `currency`
    /// in the base currency, e.g. `.with_fx("EUR", "EURUSD=X")` for a USD
    /// account. The ticker is added as a reference if needed.
    pub fn with_fx(mut self, currency: &str, ticker: &str) -> Self {
        let (currency, ticker) = (intern(currency), intern(ticker));
        self.add_reference(ticker);
        self.fx.retain(|(c, _)| *c != currency);
        self.fx.push((currency, ticker));
        self
    }

    /// Sets the local time of `ticker`'s exchange, e.g. `UtcOffset::from_hms(10, 0, 0)`
    /// for Sydney. Daily and weekly bars then go to the slot of their local
    /// trading date (see [`Interval::slot_at`]), and `Day` orders expire at
    /// the end of the local date. Default UTC, which is right for the
    /// Americas, Europe and most of Asia. A fixed offset is enough even with
    /// daylight saving time, since sessions are far from local midnight.
    ///
    /// # Panics
    ///
    /// Panics if `ticker` is not in the config.
    pub fn with_session_offset(mut self, ticker: &str, offset: time::UtcOffset) -> Self {
        let i = self
            .index(ticker)
            .expect("with_session_offset: unknown ticker");
        self.session_offset[i] = i64::from(offset.whole_seconds());
        self
    }

    /// Sets the fee on currency conversion, as a fraction of the converted
    /// amount, paid in the base currency on every foreign trade.
    ///
    /// # Panics
    ///
    /// Panics if `fee` is not in `[0, 1)`.
    pub fn with_fx_fee(mut self, fee: f64) -> Self {
        assert!((0.0..1.0).contains(&fee), "fx fee must be in [0, 1)");
        self.fx_fee = fee;
        self
    }

    /// Uses a margin account: short selling and leverage are allowed.
    ///
    /// # Panics
    ///
    /// Panics unless `0 < maintenance <= initial <= 1` and the rates are
    /// finite and not negative.
    pub fn with_margin(mut self, margin: Margin) -> Self {
        assert!(
            0.0 < margin.maintenance
                && margin.maintenance <= margin.initial
                && margin.initial <= 1.0,
            "margin needs 0 < maintenance <= initial <= 1"
        );
        assert!(
            [
                margin.interest_rate,
                margin.borrow_rate,
                margin.short_rebate
            ]
            .iter()
            .all(|r| r.is_finite() && *r >= 0.0),
            "margin rates must be finite and >= 0"
        );
        self.margin = Some(margin);
        self
    }

    /// Sets the annual interest rate earned on positive free cash (excluding
    /// spot short-sale proceeds). Default [`Rate::Fixed`]`(0.0)`.
    ///
    /// For [`Rate::Series`], the rate ticker is added as a reference if not
    /// already present.
    ///
    /// # Panics
    ///
    /// Panics if the rate parameters are invalid (non-finite or negative rate/floor).
    pub fn with_cash_rate(mut self, rate: Rate) -> Self {
        rate.validate();
        if let Rate::Series { ticker, .. } = rate {
            self.add_reference(intern(ticker));
        }
        self.cash_rate = rate;
        self
    }

    /// Sets the annual interest rate charged on negative free cash (cash
    /// minus spot short-sale proceeds), overriding [`Margin::interest_rate`].
    ///
    /// For [`Rate::Series`], the rate ticker is added as a reference if not
    /// already present.
    ///
    /// # Panics
    ///
    /// Panics if the rate parameters are invalid (non-finite or negative rate/floor).
    pub fn with_margin_rate(mut self, rate: Rate) -> Self {
        rate.validate();
        if let Rate::Series { ticker, .. } = rate {
            self.add_reference(intern(ticker));
        }
        self.margin_rate = Some(rate);
        self
    }

    /// Current margin settings, if margin is enabled.
    pub fn margin(&self) -> Option<Margin> {
        self.margin
    }

    /// Current cash interest rate.
    pub fn cash_rate(&self) -> Rate {
        self.cash_rate
    }

    /// Current margin debit rate override, if set.
    pub fn margin_rate(&self) -> Option<Rate> {
        self.margin_rate
    }

    /// Current limit penetration fraction.
    pub fn limit_penetration(&self) -> f64 {
        self.limit_penetration
    }

    /// Current fractional slippage.
    pub fn slippage(&self) -> f64 {
        self.slippage
    }

    /// Current fee schedule.
    pub fn fee(&self) -> Fee {
        self.fee
    }

    /// Sets what `ticker` is: shares (the default), a future (feature
    /// `futures`) or a perpetual swap (feature `crypto`). See
    /// [`instrument`](crate::backtest::instrument).
    ///
    /// # Panics
    ///
    /// Panics if `ticker` is not in the config.
    pub fn with_instrument(mut self, ticker: &str, instrument: Instrument) -> Self {
        let i = self.index(ticker).expect("with_instrument: unknown ticker");
        self.instrument[i] = instrument;
        self
    }

    /// Charges `penalty` (a fraction of the closed notional) on every
    /// liquidation fill, on top of the fee, like a broker's or exchange's
    /// liquidation fee. Default 0.
    ///
    /// # Panics
    ///
    /// Panics if `penalty` is not in `[0, 1)`.
    pub fn with_liquidation_penalty(mut self, penalty: f64) -> Self {
        assert!(
            (0.0..1.0).contains(&penalty),
            "liquidation penalty must be in [0, 1)"
        );
        self.liquidation.penalty = penalty;
        self
    }

    /// On a margin call, closes the positions with the largest losses
    /// first, and only as much as needed for the rest to stay above
    /// maintenance through the bar's worst prices, instead of closing
    /// everything. Off by default.
    pub fn with_partial_liquidation(mut self, partial: bool) -> Self {
        self.liquidation.partial = partial;
        self
    }

    /// Uses bars of the finer `interval` to resolve fills, bracket exits and
    /// margin calls inside a bar: instead of assuming the worst case, the
    /// engine walks the finer bars in time order. Add them with
    /// [`Engine::add_intrabar_data`](crate::backtest::Engine::add_intrabar_data),
    /// or let [`Engine::fetch_data`](crate::backtest::Engine::fetch_data)
    /// try (Yahoo keeps 1-hour bars for about 2 years and minute bars for
    /// days). A bar whose finer bars are missing, or do not reach its high
    /// or low, falls back to the coarse-bar worst case.
    ///
    /// # Panics
    ///
    /// Panics if `interval` is not shorter than the backtest interval.
    pub fn with_intrabar(mut self, interval: Interval) -> Self {
        assert!(
            interval.seconds() < self.interval.seconds(),
            "intrabar interval must be shorter than the backtest interval"
        );
        self.intrabar = Some(interval);
        self
    }

    /// Caps each fill at `fraction` of the bar's volume. Orders bigger than
    /// that fill over several bars (see [`TimeInForce`](crate::backtest::order::TimeInForce)).
    ///
    /// # Panics
    ///
    /// Panics if `fraction` is not in `(0, 1]`.
    pub fn with_volume_limit(mut self, fraction: f64) -> Self {
        assert!(
            fraction > 0.0 && fraction <= 1.0,
            "volume limit must be in (0, 1]"
        );
        self.volume_limit = Some(fraction);
        self
    }

    /// Loads history before the start date. See [`Warmup`].
    pub fn with_warmup(mut self, warmup: Warmup) -> Self {
        self.warmup = warmup;
        self
    }

    /// Sets what happens to bad bars. See [`DataPolicy`].
    pub fn with_data_policy(mut self, policy: DataPolicy) -> Self {
        self.data_policy = policy;
        self
    }

    /// Allows fractional shares in the sizing helpers
    /// ([`Ctx::buy_value`](crate::backtest::Ctx::buy_value) and others) and
    /// in [`with_fit_to_cash`](Self::with_fit_to_cash). Off by default:
    /// they round down to whole shares. Orders with a fractional quantity
    /// are always accepted.
    pub fn with_fractional_shares(mut self, fractional: bool) -> Self {
        self.fractional = fractional;
        self
    }

    /// When an order cannot be paid in full (cash, or initial margin), fill
    /// the largest quantity that can be, instead of rejecting it. The rest
    /// leaves the book as [`UnfilledReason::InsufficientFunds`](crate::backtest::order::UnfilledReason::InsufficientFunds)
    /// or `InsufficientMargin`. In a cash account, a sale bigger than the
    /// position sells the position. Off by default.
    pub fn with_fit_to_cash(mut self, fit: bool) -> Self {
        self.fit_to_cash = fit;
        self
    }

    /// Caps the number of positions open at once, over all tickers. An
    /// order on a flat ticker with no order waiting is an entry. Open
    /// positions and flat tickers with an order waiting from an earlier
    /// slot take their places first; once every ticker has decided, the
    /// slot's new entries share what is left, highest
    /// [`Ctx::set_priority`](crate::backtest::Ctx::set_priority) first, ties
    /// ordered by [`with_entry_tiebreak`](Self::with_entry_tiebreak). The
    /// orders of entries that do not fit leave as
    /// [`UnfilledReason::MaxPositions`](crate::backtest::order::UnfilledReason::MaxPositions).
    /// Orders on tickers already held or waiting are never limited.
    ///
    /// # Panics
    ///
    /// Panics if `n` is 0.
    pub fn with_max_positions(mut self, n: usize) -> Self {
        assert!(n > 0, "max_positions must be > 0");
        self.max_positions = Some(n);
        self
    }

    /// Sets how new entries with the same priority are ordered, both for
    /// [`with_max_positions`](Self::with_max_positions) and for the order in
    /// which a slot's new entries fill. Defaults to [`EntryTiebreak::Seeded`]
    /// with seed 0.
    pub fn with_entry_tiebreak(mut self, tiebreak: EntryTiebreak) -> Self {
        self.entry_tiebreak = tiebreak;
        self
    }

    /// Sets the trading fees.
    pub fn with_fee(mut self, fee: Fee) -> Self {
        self.fee = fee;
        self
    }

    /// Dates the backtest trades on.
    pub fn date_range(&self) -> DateRange {
        self.date_range
    }

    /// Trades on `range` instead, and keeps every bar this config already
    /// loads before it as warm-up: indicators enter `range` with the same
    /// history they would have had in one long run, while orders and the
    /// equity curve only cover `range`. Useful to run one strategy on
    /// consecutive windows of the same data.
    ///
    /// Bars after `range.end` are never loaded, so a run on an early range
    /// cannot see later data.
    pub fn over(mut self, range: DateRange) -> Self {
        let load_start = self.load_start();
        let history = range.start.unix_timestamp().saturating_sub(load_start);
        self.warmup = if history > 0 {
            Warmup::Duration(time::Duration::seconds(history))
        } else {
            Warmup::None
        };
        self.date_range = range;
        self
    }

    /// Whether `other` loads and prepares the same data as `self`: same
    /// tickers, references, currencies, exchange rates, session offsets,
    /// date range, interval, warm-up, data policy and intrabar interval.
    /// Costs, margin, instruments and sizing may differ.
    pub fn same_data(&self, other: &Config) -> bool {
        self.ticker == other.ticker
            && self.reference == other.reference
            && self.currency == other.currency
            && self.base_currency == other.base_currency
            && self.fx == other.fx
            && self.session_offset == other.session_offset
            && self.date_range == other.date_range
            && self.interval == other.interval
            && self.warmup == other.warmup
            && self.data_policy == other.data_policy
            && self.intrabar == other.intrabar
            && self.now == other.now
    }

    /// Every ticker, in id order: traded ones, then references.
    pub fn tickers(&self) -> &[Ticker] {
        &self.ticker
    }

    /// Whether `ticker` is data only.
    pub fn is_reference(&self, ticker: TickerId) -> bool {
        self.reference.get(ticker.0).copied().unwrap_or(false)
    }

    /// First instant of data to load: the start date minus the warm-up.
    pub(crate) fn load_start(&self) -> i64 {
        let start = self.date_range.start.unix_timestamp();
        match self.warmup {
            Warmup::None => start,
            Warmup::Duration(d) => start - d.whole_seconds(),
            // Calendar time that surely holds `n` bars: weekends and
            // holidays for daily bars, closed hours for intraday bars.
            Warmup::Bars(n) => {
                let factor = match self.interval {
                    Interval::W1 => 1.2,
                    Interval::D1 => 1.6,
                    _ => 6.0,
                };
                let span = n as f64 * self.interval.seconds() as f64 * factor;
                start - span as i64 - 7 * 86_400
            }
        }
    }

    fn index(&self, ticker: &str) -> Option<usize> {
        self.ticker.iter().position(|&t| t == ticker)
    }

    fn add_reference(&mut self, ticker: Ticker) {
        if self.index(ticker).is_none() {
            self.ticker.push(ticker);
            self.reference.push(true);
            self.currency.push(self.base_currency);
            self.session_offset.push(0);
            self.pip_size.push(DEFAULT_PIP_SIZE);
            self.instrument.push(Instrument::Spot);
        }
    }
}
