//! The simulation loop.
//!
//! Each ticker keeps its own bars and a cursor into them. A shared clock
//! walks every slot that any ticker has a bar on. Warm-up slots (before
//! the start date) only move the cursors. On each later slot, only the
//! tickers with a bar there take part:
//!
//! 1. **Advance**: their cursors move to the new bar.
//! 2. **Carry**: interest on negative free cash (cash excluding spot short
//!    proceeds), positive free-cash yield, short rebates and borrow fees
//!    accrue for the time since the last slot, and perpetuals pay their
//!    funding (feature `crypto`).
//! 3. **Fill**: open orders on them try to fill on that bar in four
//!    deterministic causal classes (at-open reducing, at-open opening,
//!    intrabar opening, intrabar reducing; submission order within each
//!    class), followed by an entry-bar pass for newly spawned bracket exits
//!    (or walked chronologically across finer bars under [`Config::with_intrabar`]).
//! 4. **Liquidate**: with margin (a margin account or derivatives), each
//!    price moves from its open to its worst price of the bar (or along
//!    finer bars, see [`Config::with_intrabar`]). An isolated position
//!    whose margin runs out closes at that moment's price. If the cross
//!    pool runs out (a margin call), every open order is cancelled, its
//!    positions close at their price at that moment (or partly, with
//!    [`Config::with_partial_liquidation`]), and no rule runs on this slot.
//! 5. **Value**: positions are marked at the bar's close, every position at
//!    the latest exchange rate, and the account is recorded. A pool below
//!    maintenance at the close gets liquidation orders for the next bar.
//! 6. **Decide**: the rule runs once per traded ticker, with that ticker's
//!    own state, against the same portfolio and book.
//! 7. **Apply**: the submissions, cancels and modifications the rules kept
//!    are applied in ticker order. New orders fill from the next bar of
//!    their ticker on.
//!
//! Before the first slot, [`Payable::prepare`] runs once per ticker with all of
//! its bars, so indicators are computed once per run, not once per bar.

use std::fmt;
use std::ops::ControlFlow;

use time::OffsetDateTime;
#[cfg(feature = "yahoo")]
use yahoo_finance_api::{YahooConnector, YahooError};

pub use crate::backtest::ctx::{Ctx, View};

use crate::backtest::config::{Config, DataPolicy, EntryTiebreak, Rate, Ticker, TickerId, Warmup};
use crate::backtest::ctx::{Action, SlotView};
use crate::backtest::errors::SetupError;
use crate::backtest::fill::{Attempt, Legs, NO_LEGS, Pending};
use crate::backtest::margin::{self, Totals};
use crate::backtest::order::{Fill, Order, OrderId, Side, TimeInForce, Unfilled, UnfilledReason};
#[cfg(feature = "yahoo")]
use crate::data::yahoo::get_data;
use crate::data::{self, Bar, BarData, CorporateAction, CorporateActionKind, Interval, Window};
use crate::indicator::{Market, Memo};
use crate::portfolio::{DUST, FillEffect, Portfolio};
use crate::result::{BacktestResult, DataWarning, Direction, EquityPoint, Event, Trade};
use crate::rule::Payable;

/// Seconds in a year of 365.25 days, for interest.
const YEAR: f64 = 31_557_600.0;

/// Seconds in a day.
const DAY: i64 = 86_400;

/// How close finer bars must come to a bar's worst price (as a fraction of
/// it) to resolve that bar: data sources aggregate slightly differently.
const INTRABAR_TOLERANCE: f64 = 1e-3;

/// Finer bars of one ticker, each with the slot of the bar it is in.
type SubBars = Vec<(i64, Bar)>;

/// One ticker's finer bar on a margin path: (ticker, open, worst, close).
type Step = (usize, f64, f64, f64);

/// One ticker's bars, corporate actions after validation, and the bars dropped.
type Checked = (Vec<Bar>, Vec<CorporateAction>, Vec<DataWarning>);

/// Validated data of every ticker, shared by every run of a sweep.
struct Prepared {
    data: Vec<Vec<Bar>>,
    actions: Vec<Vec<CorporateAction>>,
    warnings: Vec<DataWarning>,
    /// Every slot any ticker has a bar on.
    timeline: Vec<i64>,
    /// When all tickers share the exact timeline (`aligned`), closes laid out
    /// slot-major (`slot_closes[slot * n + k]`) so marking a slot streams
    /// contiguous memory instead of striding across `n` separate allocations.
    slot_closes: Vec<f64>,
    /// Same slot-major layout for opens (`slot_opens[slot * n + k]`), so
    /// market fills read 8 bytes from L1 instead of a 64-byte `Bar`.
    slot_opens: Vec<f64>,
    /// When the tickers do not share one timeline: which tickers have a bar
    /// on each slot, one bit per ticker (`slot_bits[slot * words + k / 64]`,
    /// `words = n.div_ceil(64)`), so moving the cursors reads one small row
    /// instead of one 64-byte `Bar` per ticker. Empty when aligned.
    slot_bits: Vec<u64>,
    /// Every corporate action as `(timestamp, ticker)`, sorted by timestamp
    /// then ticker; a ticker's own actions keep their order. Lets each slot
    /// find its due actions without visiting every ticker.
    action_order: Vec<(i64, u32)>,
    /// Finer bars of each ticker (empty without intrabar data).
    intrabar: Vec<SubBars>,
}

/// [`Prepared::slot_bits`] of `data` on `timeline` (every bar's timestamp
/// is on it, each ticker's strictly increasing).
fn slot_bits(data: &[Vec<Bar>], timeline: &[i64]) -> Vec<u64> {
    let words = data.len().div_ceil(64);
    let mut bits = vec![0u64; timeline.len() * words];
    for (k, bars) in data.iter().enumerate() {
        let (w, bit) = (k >> 6, 1u64 << (k & 63));
        let mut s = bars
            .first()
            .map_or(0, |b| timeline.partition_point(|&t| t < b.timestamp()));
        for b in bars {
            while timeline[s] < b.timestamp() {
                s += 1;
            }
            bits[s * words + w] |= bit;
        }
    }
    bits
}

/// Runs a rule over market data.
pub struct Engine<R: Payable> {
    inputs: Inputs,
    rule: R,
}

/// Everything an engine holds except the rule, so parallel code can share
/// it without requiring the rule to be `Sync`.
struct Inputs {
    config: Config,
    /// Raw bars per ticker, indexed like `config.ticker`.
    data: Vec<Option<Vec<Bar>>>,
    /// Corporate actions per ticker, indexed like `config.ticker`.
    actions: Vec<Vec<CorporateAction>>,
    /// Finer bars per ticker, for [`Config::with_intrabar`].
    intrabar: Vec<Option<Vec<Bar>>>,
    /// Funding rates per ticker: (UTC seconds, rate), sorted.
    funding: Vec<Vec<(i64, f64)>>,
}

impl<R: Payable> Engine<R> {
    /// Engine with no data yet.
    pub fn new(config: Config, rule: R) -> Self {
        let n = config.ticker.len();
        Self {
            inputs: Inputs {
                config,
                data: vec![None; n],
                actions: vec![Vec::new(); n],
                intrabar: vec![None; n],
                funding: vec![Vec::new(); n],
            },
            rule,
        }
    }

    /// Sets the bars of one ticker, replacing any previous data for it.
    /// Bars are checked when the backtest starts.
    ///
    /// # Errors
    ///
    /// [`SetupError::UnknownTicker`] if the config does not list `ticker`.
    pub fn add_data<D: BarData>(
        &mut self,
        ticker: &str,
        bars: impl IntoIterator<Item = D>,
    ) -> Result<(), SetupError> {
        let k = self.index(ticker)?;
        self.inputs.data[k] = Some(bars.into_iter().map(|b| b.to_bar()).collect());
        Ok(())
    }

    /// Sets the finer bars of one ticker, replacing any previous ones, for
    /// [`Config::with_intrabar`]. Bad bars are dropped. They resolve both
    /// order/bracket fills and margin calls inside a bar.
    ///
    /// # Errors
    ///
    /// [`SetupError::UnknownTicker`] if the config does not list `ticker`.
    pub fn add_intrabar_data<D: BarData>(
        &mut self,
        ticker: &str,
        bars: impl IntoIterator<Item = D>,
    ) -> Result<(), SetupError> {
        let k = self.index(ticker)?;
        self.inputs.intrabar[k] = Some(bars.into_iter().map(|b| b.to_bar()).collect());
        Ok(())
    }

    /// Sets the funding rates of a perpetual (feature `crypto`): one
    /// `(UTC seconds, rate)` per payment, replacing the instrument's
    /// constant rate. Longs pay `notional * rate` at each timestamp.
    ///
    /// # Errors
    ///
    /// [`SetupError::UnknownTicker`] if the config does not list `ticker`.
    #[cfg(feature = "crypto")]
    pub fn add_funding(
        &mut self,
        ticker: &str,
        mut rates: Vec<(i64, f64)>,
    ) -> Result<(), SetupError> {
        let k = self.index(ticker)?;
        rates.retain(|(_, r)| r.is_finite());
        rates.sort_by_key(|(t, _)| *t);
        self.inputs.funding[k] = rates;
        Ok(())
    }

    /// Sets the corporate actions (dividends, splits, delistings) of one
    /// ticker, replacing any previous ones. See [`CorporateActionKind`].
    ///
    /// # Errors
    ///
    /// [`SetupError::UnknownTicker`] if the config does not list `ticker`.
    pub fn add_corporate_actions(
        &mut self,
        ticker: &str,
        actions: Vec<CorporateAction>,
    ) -> Result<(), SetupError> {
        let k = self.index(ticker)?;
        self.inputs.actions[k] = actions;
        Ok(())
    }

    /// Downloads the bars and dividends of every ticker of the config
    /// (references included) from Yahoo Finance, warm-up included.
    #[cfg(feature = "yahoo")]
    pub async fn fetch_data(&mut self) -> Result<(), YahooError> {
        let provider = YahooConnector::new()?;
        let start = OffsetDateTime::from_unix_timestamp(self.inputs.config.load_start())
            .unwrap_or(self.inputs.config.date_range.start);
        for k in 0..self.inputs.config.ticker.len() {
            let (bars, dividends) = get_data(
                &provider,
                self.inputs.config.ticker[k],
                start,
                self.inputs.config.date_range.end,
                self.inputs.config.interval,
            )
            .await?;
            self.inputs.data[k] = Some(bars);
            self.inputs.actions[k] = dividends;
        }
        if let Some(fine) = self.inputs.config.intrabar {
            let end = self.inputs.config.date_range.end;
            // Yahoo keeps finer bars for a limited time: ask for what it has.
            let kept = match fine {
                Interval::M1 => time::Duration::days(7),
                Interval::H1 => time::Duration::days(729),
                Interval::D1 | Interval::W1 => time::Duration::days(365 * 100),
                _ => time::Duration::days(59),
            };
            let from = start.max(OffsetDateTime::now_utc() - kept);
            for k in 0..self.inputs.config.ticker.len() {
                if self.inputs.config.reference[k] || from >= end {
                    continue;
                }
                // Missing finer bars only mean the worst case is assumed.
                if let Ok((bars, _)) =
                    get_data(&provider, self.inputs.config.ticker[k], from, end, fine).await
                {
                    self.inputs.intrabar[k] = Some(bars);
                }
            }
        }
        Ok(())
    }

    /// Runs the backtest. The engine can run again: each run starts fresh.
    ///
    /// # Errors
    ///
    /// A [`SetupError`] if the config, the data or the rule's tickers are
    /// unusable.
    pub fn run(&self) -> Result<BacktestResult, SetupError> {
        check_rule(&self.inputs.config, &self.rule)?;
        let prepared = self.inputs.prepare_data(false, false)?;
        let memos = memos(prepared.data.len());
        let market = Market::new(&self.inputs.config.ticker, &prepared.data).with_memos(&memos);
        let states = (0..prepared.data.len())
            .map(|k| prepared_state(&self.rule, market, k))
            .collect();
        Ok(simulate(
            &self.inputs.config,
            &self.rule,
            &prepared,
            &self.inputs.funding,
            states,
        ))
    }

    /// Same as [`run`](Self::run), with data validation and
    /// [`Payable::prepare`] spread over all cores, one ticker per task. Those
    /// steps are most of a run's time. The slot loop stays sequential, so
    /// the result is identical to [`run`](Self::run).
    ///
    /// Needs a rule that can be shared between threads (`R: Sync`) and a
    /// state that can move between them (`R::State: Send`). Rules built
    /// from this crate's indicators qualify; rules holding `Rc` or
    /// `RefCell` do not.
    ///
    /// # Errors
    ///
    /// Same as [`run`](Self::run). With several bad tickers, the error is
    /// the one of the first in config order, as with `run`.
    #[cfg(feature = "parallel")]
    pub fn run_parallel(&self) -> Result<BacktestResult, SetupError>
    where
        R: Sync,
        R::State: Send,
    {
        use rayon::prelude::*;

        check_rule(&self.inputs.config, &self.rule)?;
        // Parallel transpose pays off once ticker working sets exceed L1d.
        let transpose = self.inputs.data.len() >= 32;
        let prepared = self.inputs.prepare_data(true, transpose)?;
        let memos = memos(prepared.data.len());
        let market = Market::new(&self.inputs.config.ticker, &prepared.data).with_memos(&memos);
        let states = (0..prepared.data.len())
            .into_par_iter()
            .map(|k| prepared_state(&self.rule, market, k))
            .collect();
        Ok(simulate(
            &self.inputs.config,
            &self.rule,
            &prepared,
            &self.inputs.funding,
            states,
        ))
    }

    /// Runs one backtest per parameter, in parallel, on this engine's
    /// config and data. `build` makes the rule for a parameter; the
    /// engine's own rule is not used. Data is validated once, and every
    /// indicator the variants have in common is computed once.
    ///
    /// Results are in the order of `params`, each identical to what
    /// [`run`](Self::run) gives for that rule.
    ///
    /// ```ignore
    /// let periods = [20, 50, 100, 200];
    /// let results = engine.sweep(&periods, |&p| Source::Close.above(Sma::new(p)).and(Buy));
    /// ```
    ///
    /// # Errors
    ///
    /// Each result is an error if the config or data is unusable (then all
    /// are) or if that rule reads an unknown ticker.
    #[cfg(feature = "parallel")]
    pub fn sweep<P, Q, F>(&self, params: &[P], build: F) -> Vec<Result<BacktestResult, SetupError>>
    where
        P: Sync,
        Q: Payable + Sync,
        Q::State: Send,
        F: Fn(&P) -> Q + Sync,
    {
        match self.prepare() {
            Ok(data) => data.sweep(params, build),
            Err(e) => params.iter().map(|_| Err(e.clone())).collect(),
        }
    }

    /// Like [`sweep`](Self::sweep), but each variant can also change the
    /// config: `build` gets a copy of this engine's config and returns the
    /// one to use, with the rule.
    ///
    /// Only settings that do not change which data is loaded may differ:
    /// cash, fees, slippage, margin, instruments (leverage, margins),
    /// liquidation, volume limit, FX fee, fractional shares and fit to cash. Changing the tickers, references,
    /// currencies, session offsets, date range, interval, warm-up or data
    /// policy makes that variant [`SetupError::SweepChangesData`].
    ///
    /// ```ignore
    /// let fees = [0.0, 1.0, 5.0];
    /// let results = engine.sweep_with(&fees, |&fee, config| {
    ///     (config.with_fee(Fee(FeeKind::Constant(fee))), strategy())
    /// });
    /// ```
    ///
    /// # Errors
    ///
    /// As [`sweep`](Self::sweep), plus `SweepChangesData`.
    #[cfg(feature = "parallel")]
    pub fn sweep_with<P, Q, F>(
        &self,
        params: &[P],
        build: F,
    ) -> Vec<Result<BacktestResult, SetupError>>
    where
        P: Sync,
        Q: Payable + Sync,
        Q::State: Send,
        F: Fn(&P, Config) -> (Config, Q) + Sync,
    {
        match self.prepare() {
            Ok(data) => data.sweep_with(params, build),
            Err(e) => params.iter().map(|_| Err(e.clone())).collect(),
        }
    }

    /// Validates the data once and returns it with an indicator cache, to
    /// run many sweeps on without validating again or recomputing shared
    /// indicators. See [`PreparedData`].
    ///
    /// # Errors
    ///
    /// A [`SetupError`] if the config or the data is unusable.
    pub fn prepare(&self) -> Result<PreparedData, SetupError> {
        let prepared = self.inputs.prepare_data(cfg!(feature = "parallel"), true)?;
        let memos = memos(prepared.data.len());
        Ok(PreparedData {
            config: self.inputs.config.clone(),
            funding: self.inputs.funding.clone(),
            prepared,
            memos,
        })
    }

    fn index(&self, ticker: &str) -> Result<usize, SetupError> {
        self.inputs
            .config
            .ticker
            .iter()
            .position(|&t| t == ticker)
            .ok_or_else(|| SetupError::UnknownTicker(ticker.to_owned()))
    }
}

/// Validated data of an engine, with an indicator cache, ready for many
/// runs and sweeps (from [`Engine::prepare`]).
///
/// Every run and sweep on it shares the cache: an indicator computed for
/// one sweep is reused by the next one, as long as its
/// [`key`](crate::indicator::Indicator::key) matches. The cache only
/// grows; call [`clear_cache`](Self::clear_cache) between unrelated
/// batches to bound memory (one `Option<f64>` per bar, ticker and
/// distinct indicator).
pub struct PreparedData {
    config: Config,
    funding: Vec<Vec<(i64, f64)>>,
    prepared: Prepared,
    memos: Vec<Memo>,
}

impl fmt::Debug for PreparedData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreparedData")
            .field("tickers", &self.config.ticker)
            .field("slots", &self.prepared.timeline.len())
            .field("cached", &self.cached())
            .finish()
    }
}

impl PreparedData {
    /// Settings the data was prepared for.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Number of cached indicator histories, over all tickers.
    pub fn cached(&self) -> usize {
        self.memos.iter().map(Memo::len).sum()
    }

    /// Empties the indicator cache.
    pub fn clear_cache(&mut self) {
        self.memos.iter_mut().for_each(Memo::clear);
    }

    /// Runs `rule` on this data, as [`Engine::run`] does.
    ///
    /// # Errors
    ///
    /// A [`SetupError`] if the config is unusable or the rule reads a
    /// ticker the config does not list.
    pub fn run<Q: Payable>(&self, rule: &Q) -> Result<BacktestResult, SetupError> {
        check_rule(&self.config, rule)?;
        let market = Market::new(&self.config.ticker, &self.prepared.data).with_memos(&self.memos);
        let states = (0..self.prepared.data.len())
            .map(|k| prepared_state(rule, market, k))
            .collect();
        Ok(simulate(
            &self.config,
            rule,
            &self.prepared,
            &self.funding,
            states,
        ))
    }

    /// [`Engine::sweep`] on this data.
    #[cfg(feature = "parallel")]
    pub fn sweep<P, Q, F>(&self, params: &[P], build: F) -> Vec<Result<BacktestResult, SetupError>>
    where
        P: Sync,
        Q: Payable + Sync,
        Q::State: Send,
        F: Fn(&P) -> Q + Sync,
    {
        use rayon::prelude::*;

        let market = Market::new(&self.config.ticker, &self.prepared.data).with_memos(&self.memos);
        let nested_par = params.len() < rayon::current_num_threads();
        params
            .par_iter()
            .map(|param| {
                let rule = build(param);
                check_rule(&self.config, &rule)?;
                let states = if nested_par {
                    (0..self.prepared.data.len())
                        .into_par_iter()
                        .map(|k| prepared_state(&rule, market, k))
                        .collect()
                } else {
                    (0..self.prepared.data.len())
                        .map(|k| prepared_state(&rule, market, k))
                        .collect()
                };
                Ok(simulate(
                    &self.config,
                    &rule,
                    &self.prepared,
                    &self.funding,
                    states,
                ))
            })
            .collect()
    }

    /// [`Engine::sweep_with`] on this data.
    #[cfg(feature = "parallel")]
    pub fn sweep_with<P, Q, F>(
        &self,
        params: &[P],
        build: F,
    ) -> Vec<Result<BacktestResult, SetupError>>
    where
        P: Sync,
        Q: Payable + Sync,
        Q::State: Send,
        F: Fn(&P, Config) -> (Config, Q) + Sync,
    {
        use rayon::prelude::*;

        let market = Market::new(&self.config.ticker, &self.prepared.data).with_memos(&self.memos);
        let nested_par = params.len() < rayon::current_num_threads();
        params
            .par_iter()
            .map(|param| {
                let (config, rule) = build(param, self.config.clone());
                if !self.config.same_data(&config) {
                    return Err(SetupError::SweepChangesData);
                }
                check_rule(&config, &rule)?;
                // Parallel inside each variant when fewer variants than cores.
                let states = if nested_par {
                    (0..self.prepared.data.len())
                        .into_par_iter()
                        .map(|k| prepared_state(&rule, market, k))
                        .collect()
                } else {
                    (0..self.prepared.data.len())
                        .map(|k| prepared_state(&rule, market, k))
                        .collect()
                };
                Ok(simulate(
                    &config,
                    &rule,
                    &self.prepared,
                    &self.funding,
                    states,
                ))
            })
            .collect()
    }
}

impl Inputs {}

/// Checks a config, and that `rule` only reads tickers it lists.
fn check_rule<Q: Payable>(c: &Config, rule: &Q) -> Result<(), SetupError> {
    if c.ticker.is_empty() {
        return Err(SetupError::NoData);
    }
    let mut read = Vec::new();
    rule.tickers(&mut read);
    if c.ticker.len() > 16 {
        let mut seen = std::collections::HashSet::with_capacity(c.ticker.len());
        for &name in &c.ticker {
            if !seen.insert(name) {
                return Err(SetupError::DuplicateTicker(name));
            }
        }
        if let Some(name) = read.into_iter().find(|t| !seen.contains(t)) {
            return Err(SetupError::UnknownTicker(name.to_owned()));
        }
    } else {
        for (i, name) in c.ticker.iter().enumerate() {
            if c.ticker[..i].contains(name) {
                return Err(SetupError::DuplicateTicker(name));
            }
        }
        if let Some(name) = read.into_iter().find(|t| !c.ticker.contains(t)) {
            return Err(SetupError::UnknownTicker(name.to_owned()));
        }
    }
    for &currency in &c.currency {
        if currency != c.base_currency && !c.fx.iter().any(|(fx, _)| *fx == currency) {
            return Err(SetupError::MissingFx(currency));
        }
    }
    Ok(())
}

impl Inputs {
    /// Validates every ticker, in parallel if asked. The error is the
    /// first in config order either way. Builds slot-major close/open arrays
    /// only when `transpose` is set (amortized across sweeps).
    fn prepare_data(&self, parallel: bool, transpose: bool) -> Result<Prepared, SetupError> {
        let n = self.data.len();
        #[cfg(feature = "parallel")]
        let checked: Vec<_> = if parallel {
            use rayon::prelude::*;
            (0..n).into_par_iter().map(|k| self.validate(k)).collect()
        } else {
            (0..n).map(|k| self.validate(k)).collect()
        };
        #[cfg(not(feature = "parallel"))]
        let checked: Vec<_> = {
            let _ = parallel;
            (0..n).map(|k| self.validate(k)).collect()
        };
        let mut prepared = Prepared {
            data: Vec::with_capacity(n),
            actions: Vec::with_capacity(n),
            warnings: Vec::new(),
            timeline: Vec::new(),
            slot_closes: Vec::new(),
            slot_opens: Vec::new(),
            slot_bits: Vec::new(),
            action_order: Vec::new(),
            intrabar: Vec::new(),
        };
        for result in checked {
            let (bars, actions, warnings) = result?;
            prepared.data.push(bars);
            prepared.actions.push(actions);
            prepared.warnings.extend(warnings);
        }
        prepared.timeline = timeline(&prepared.data);
        let t_len = prepared.timeline.len();
        if transpose && n > 0 && t_len > 0 && prepared.data.iter().all(|b| b.len() == t_len) {
            let mut slot_closes = vec![0.0; t_len * n];
            let mut slot_opens = vec![0.0; t_len * n];
            // Cache-friendly tiled transpose: keeps both reads and writes in L1/L2.
            const S_TILE: usize = 64;
            const K_TILE: usize = 16;
            #[cfg(feature = "parallel")]
            if parallel && t_len >= S_TILE * 2 {
                use rayon::prelude::*;
                let data_ref = &prepared.data;
                slot_closes
                    .par_chunks_mut(S_TILE * n)
                    .zip(slot_opens.par_chunks_mut(S_TILE * n))
                    .enumerate()
                    .for_each(|(tile_idx, (c_chunk, o_chunk))| {
                        let s0 = tile_idx * S_TILE;
                        let rows = c_chunk.len() / n;
                        for k0 in (0..n).step_by(K_TILE) {
                            let k_end = (k0 + K_TILE).min(n);
                            for rs in 0..rows {
                                let s = s0 + rs;
                                let row = rs * n;
                                for k in k0..k_end {
                                    let bar = &data_ref[k][s];
                                    c_chunk[row + k] = bar.close();
                                    o_chunk[row + k] = bar.open();
                                }
                            }
                        }
                    });
            } else {
                for s0 in (0..t_len).step_by(S_TILE) {
                    let s_end = (s0 + S_TILE).min(t_len);
                    for k0 in (0..n).step_by(K_TILE) {
                        let k_end = (k0 + K_TILE).min(n);
                        for s in s0..s_end {
                            let row = s * n;
                            for k in k0..k_end {
                                let bar = &prepared.data[k][s];
                                slot_closes[row + k] = bar.close();
                                slot_opens[row + k] = bar.open();
                            }
                        }
                    }
                }
            }
            #[cfg(not(feature = "parallel"))]
            for s0 in (0..t_len).step_by(S_TILE) {
                let s_end = (s0 + S_TILE).min(t_len);
                for k0 in (0..n).step_by(K_TILE) {
                    let k_end = (k0 + K_TILE).min(n);
                    for s in s0..s_end {
                        let row = s * n;
                        for k in k0..k_end {
                            let bar = &prepared.data[k][s];
                            slot_closes[row + k] = bar.close();
                            slot_opens[row + k] = bar.open();
                        }
                    }
                }
            }
            prepared.slot_closes = slot_closes;
            prepared.slot_opens = slot_opens;
        }
        if !prepared.data.iter().all(|b| b.len() == t_len) {
            prepared.slot_bits = slot_bits(&prepared.data, &prepared.timeline);
        }
        prepared.action_order = prepared
            .actions
            .iter()
            .enumerate()
            .flat_map(|(k, a)| a.iter().map(move |a| (a.timestamp, k as u32)))
            .collect();
        // Stable: equal keys keep each ticker's own order.
        prepared.action_order.sort_by_key(|&(t, k)| (t, k));
        prepared.intrabar = (0..n).map(|k| self.sub_bars(k)).collect();
        Ok(prepared)
    }

    /// Finer bars of ticker `k` inside the traded range, each with the slot
    /// of its bar. Bad ones are dropped.
    fn sub_bars(&self, k: usize) -> SubBars {
        let c = &self.config;
        let (Some(fine), Some(raw)) = (c.intrabar, self.intrabar[k].as_deref()) else {
            return Vec::new();
        };
        let window = Window {
            load_start: self.window().start,
            warmup_bars: None,
            ..self.window()
        };
        let Ok((bars, _)) = data::prepare(raw, fine, 0, window, true) else {
            return Vec::new();
        };
        bars.into_iter()
            .map(|b| {
                let original = b.known_at() - fine.seconds();
                (c.interval.slot_at(original, c.session_offset[k]), b)
            })
            .collect()
    }

    /// Bars a run keeps.
    fn window(&self) -> Window {
        let c = &self.config;
        let start = c.date_range.start.unix_timestamp();
        let (load_start, warmup_bars) = match c.warmup {
            Warmup::None => (start, None),
            Warmup::Duration(d) => (start.saturating_sub(d.whole_seconds()), None),
            Warmup::Bars(n) => (i64::MIN, Some(n)),
        };
        Window {
            load_start,
            start,
            end: c.date_range.end.unix_timestamp(),
            warmup_bars,
            now: c
                .now
                .unwrap_or_else(|| OffsetDateTime::now_utc().unix_timestamp()),
        }
    }

    /// Validates the bars and corporate actions of ticker `k`.
    fn validate(&self, k: usize) -> Result<Checked, SetupError> {
        let c = &self.config;
        let ticker = c.ticker[k];
        let raw = self.data[k]
            .as_deref()
            .ok_or(SetupError::MissingData(ticker))?;
        let window = self.window();
        let lenient = c.data_policy == DataPolicy::Lenient;
        let (bars, dropped) = data::prepare(raw, c.interval, c.session_offset[k], window, lenient)
            .map_err(|(timestamp, issue)| SetupError::InvalidData {
                ticker,
                timestamp,
                issue,
            })?;
        if bars.last().is_none_or(|b| b.timestamp() < window.start) {
            return Err(SetupError::MissingData(ticker));
        }
        let mut actions = Vec::new();
        for action in &self.actions[k] {
            if !action.is_valid() {
                return Err(SetupError::InvalidCorporateAction {
                    ticker,
                    timestamp: action.timestamp,
                });
            }
            let slot = c.interval.slot(action.timestamp);
            if slot >= window.start && slot < window.end {
                actions.push(CorporateAction {
                    timestamp: slot,
                    ..*action
                });
            }
        }
        actions.sort_by_key(|a| a.timestamp);
        let warnings = dropped
            .into_iter()
            .map(|(timestamp, issue)| DataWarning {
                ticker,
                timestamp,
                issue,
            })
            .collect();
        Ok((bars, actions, warnings))
    }
}

/// The slot loop, under config `c`. `states` is indexed like the tickers.
fn simulate<Q: Payable>(
    c: &Config,
    rule: &Q,
    prepared: &Prepared,
    funding: &[Vec<(i64, f64)>],
    mut states: Vec<Q::State>,
) -> BacktestResult {
    let data = &prepared.data;
    let n = c.ticker.len();
    let start = c.date_range.start.unix_timestamp();

    let timeline = &prepared.timeline;

    let fx_source: Vec<Option<usize>> = c
        .currency
        .iter()
        .map(|&cur| {
            let (_, fx_ticker) =
                c.fx.iter()
                    .find(|(fx, _)| *fx == cur && cur != c.base_currency)?;
            c.ticker.iter().position(|t| t == fx_ticker)
        })
        .collect();
    let all_base_fx = fx_source.iter().all(Option::is_none);
    let aligned = data.iter().all(|bars| bars.len() == timeline.len());
    let has_derivatives = c.instrument.iter().any(|i| i.is_derivative());
    let has_carry =
        c.cash_rate != Rate::Fixed(0.0) || c.margin.is_some() || c.margin_rate.is_some();
    #[cfg(feature = "crypto")]
    let has_perpetuals = c.instrument.iter().any(|i| i.funding().is_some());
    let first_traded = timeline.partition_point(|&t| t < start);
    let equity_cap = timeline.len().saturating_sub(first_traded);
    let mut run = Run {
        config: c,
        data,
        slot_closes: &prepared.slot_closes,
        slot_opens: &prepared.slot_opens,
        slot_bits: &prepared.slot_bits,
        rate_index: std::cell::Cell::new(None),
        actions: &prepared.actions,
        action_order: &prepared.action_order,
        action_next: 0,
        action_due: Vec::new(),
        action_cursors: vec![0; n],
        delisted: vec![false; n],
        any_delisted: false,
        fx_source,
        all_base_fx,
        has_derivatives,
        cursors: vec![0; n],
        active: vec![aligned; n],
        aligned,
        slot_idx: 0,
        portfolio: Portfolio::new(c.initial_cash, n),
        held_bits: vec![0u64; n.div_ceil(64)],
        spot_short_count: 0,
        book: Vec::new(),
        book_simple_market: true,
        legs_pool: Vec::new(),
        pending_counts: vec![0u32; n],
        next_id: 0,
        open_trade: vec![None; n],
        result: BacktestResult {
            equity_curve: Vec::with_capacity(equity_cap),
            data_warnings: prepared.warnings.clone(),
            ..BacktestResult::default()
        },
        scratch: Scratch::default(),
        no_actions: prepared.actions.iter().all(Vec::is_empty),
        has_margin: margin::has_margin(c),
        has_carry,
        #[cfg(feature = "crypto")]
        has_perpetuals,
        insured: None,
        intrabar: &prepared.intrabar,
        funding,
    };

    let mut fx: Vec<Option<f64>> = vec![Some(1.0); n];
    let mut kept: Vec<Action> = Vec::new();
    let mut block_active: [Vec<u32>; 64] = std::array::from_fn(|_| Vec::new());
    let mut dynamic_tickers: Vec<u32> = Vec::new();
    let mut current_word: usize = usize::MAX;

    let mut last_slot: Option<i64> = None;
    for (slot_idx, &t) in timeline.iter().enumerate() {
        run.slot_idx = slot_idx;
        run.advance(t);
        if t < start {
            continue; // warm-up
        }
        let cash_return = if let Some(prev) = last_slot {
            let cr = run.carry(t - prev);
            #[cfg(feature = "crypto")]
            if run.has_perpetuals {
                run.funding(prev, t);
            }
            cr
        } else {
            0.0
        };
        last_slot = Some(t);
        if !run.no_actions {
            run.corporate_actions(t);
        }
        if !run.book.is_empty() {
            run.fill(t);
        }
        let intrabar = if run.has_margin {
            run.check_margin_intrabar(t)
        } else {
            false
        };
        if run.insured.is_some() {
            run.settle(t);
        }
        let (equity, gross_exposure) = run.mark_and_totals(t);
        let margin_call = intrabar || (run.has_margin && run.check_margin(t));
        run.result.equity_curve.push(EquityPoint {
            timestamp: t,
            equity,
            cash: run.portfolio.cash(),
            gross_exposure,
            cash_return,
        });
        if margin_call {
            continue;
        }

        if !run.all_base_fx {
            for k in 0..n {
                fx[k] = run.fx(k, false);
            }
        }
        kept.clear();

        let aligned_cursor = if run.aligned && !run.any_delisted {
            slot_idx + 1
        } else {
            0
        };
        let slot_view = SlotView {
            timestamp: t,
            config: c,
            fx: &fx,
            data,
            cursors: &run.cursors,
            aligned_cursor,
            portfolio: &run.portfolio,
            pending: &run.book,
            totals: Default::default(),
        };
        let mut ctx = Ctx::new(
            View::new(&slot_view, TickerId(0), &[], false),
            &mut kept,
            &mut run.next_id,
        );

        if run.aligned {
            let word_idx = slot_idx >> 6;
            if word_idx != current_word {
                current_word = word_idx;
                for v in &mut block_active {
                    v.clear();
                }
                dynamic_tickers.clear();
                let block_len = (timeline.len() - (word_idx << 6)).min(64);
                let valid_mask = if block_len == 64 {
                    u64::MAX
                } else {
                    (1u64 << block_len) - 1
                };
                for (k, state) in states.iter().enumerate() {
                    if c.reference[k] || run.delisted[k] {
                        continue;
                    }
                    match rule.__active_word(state, word_idx) {
                        Some(mut mask) => {
                            mask &= valid_mask;
                            while mask != 0 {
                                let bit = mask.trailing_zeros() as usize;
                                block_active[bit].push(k as u32);
                                mask &= mask - 1;
                            }
                        }
                        None => dynamic_tickers.push(k as u32),
                    }
                }
            }
            let active_list = &block_active[slot_idx & 63];
            if dynamic_tickers.is_empty() {
                for (idx, &k32) in active_list.iter().enumerate() {
                    let k = k32 as usize;
                    if run.any_delisted && run.delisted[k] {
                        continue;
                    }
                    #[cfg(target_arch = "x86_64")]
                    if let Some(&nk32) = active_list.get(idx + 2) {
                        let nk = nk32 as usize;
                        // Hide L3/DRAM latency on `data[nk][slot_idx]` and `positions[nk]`.
                        unsafe {
                            use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
                            if let Some(bar) = data[nk].get(slot_idx) {
                                _mm_prefetch((bar as *const Bar).cast::<i8>(), _MM_HINT_T0);
                            }
                            let pos = run.portfolio.position(TickerId(nk));
                            _mm_prefetch(
                                (pos as *const crate::portfolio::Position).cast::<i8>(),
                                _MM_HINT_T0,
                            );
                        }
                    }
                    let own = if aligned_cursor != 0 {
                        &data[k][..aligned_cursor]
                    } else {
                        &data[k][..run.cursors[k]]
                    };
                    let mark = ctx.reset_ticker(TickerId(k), own, run.pending_counts[k] > 0);
                    let state = &mut states[k];
                    if !matches!(
                        rule.__execute_active(&mut ctx, state),
                        ControlFlow::Continue(())
                    ) {
                        ctx.truncate_to(mark);
                    }
                }
            } else if active_list.is_empty() {
                for &k32 in &dynamic_tickers {
                    let k = k32 as usize;
                    if run.any_delisted && run.delisted[k] {
                        continue;
                    }
                    let state = &mut states[k];
                    if rule.idle(state, slot_idx) {
                        continue;
                    }
                    let own = if aligned_cursor != 0 {
                        &data[k][..aligned_cursor]
                    } else {
                        &data[k][..run.cursors[k]]
                    };
                    let mark = ctx.reset_ticker(TickerId(k), own, run.pending_counts[k] > 0);
                    if !matches!(rule.execute(&mut ctx, state), ControlFlow::Continue(())) {
                        ctx.truncate_to(mark);
                    }
                }
            } else {
                // Merge both sorted lists in ascending ticker order.
                let (mut ia, mut id) = (0usize, 0usize);
                while ia < active_list.len() || id < dynamic_tickers.len() {
                    let (k, from_active) = match (active_list.get(ia), dynamic_tickers.get(id)) {
                        (Some(&a), Some(&d)) if a < d => {
                            ia += 1;
                            (a as usize, true)
                        }
                        (Some(_), Some(&d)) => {
                            id += 1;
                            (d as usize, false)
                        }
                        (Some(&a), None) => {
                            ia += 1;
                            (a as usize, true)
                        }
                        (None, Some(&d)) => {
                            id += 1;
                            (d as usize, false)
                        }
                        (None, None) => break,
                    };
                    if run.any_delisted && run.delisted[k] {
                        continue;
                    }
                    let state = &mut states[k];
                    if !from_active && rule.idle(state, slot_idx) {
                        continue;
                    }
                    let own = if aligned_cursor != 0 {
                        &data[k][..aligned_cursor]
                    } else {
                        &data[k][..run.cursors[k]]
                    };
                    let mark = ctx.reset_ticker(TickerId(k), own, run.pending_counts[k] > 0);
                    let res = if from_active {
                        rule.__execute_active(&mut ctx, state)
                    } else {
                        rule.execute(&mut ctx, state)
                    };
                    if !matches!(res, ControlFlow::Continue(())) {
                        ctx.truncate_to(mark);
                    }
                }
            }
        } else {
            for (k, state) in states.iter_mut().enumerate() {
                if !run.active[k] || c.reference[k] {
                    continue;
                }
                if rule.idle(state, run.cursors[k] - 1) {
                    continue;
                }
                let own = &data[k][..run.cursors[k]];
                let mark = ctx.reset_ticker(TickerId(k), own, run.pending_counts[k] > 0);
                if !matches!(rule.execute(&mut ctx, state), ControlFlow::Continue(())) {
                    ctx.truncate_to(mark);
                }
            }
        }
        drop(ctx);
        if !kept.is_empty() {
            run.apply(t, &mut kept);
        }
    }
    run.finish()
}

/// A fresh state for ticker `k`, with [`Payable::prepare`] applied. The
/// market's memos make indicators shared between rules, tickers (through
/// `of`) and sweep runs compute once.
fn prepared_state<Q: Payable>(rule: &Q, market: Market<'_>, k: usize) -> Q::State {
    let mut state = Q::State::default();
    if let Some(series) = market.series(TickerId(k)) {
        rule.prepare(&series, &mut state);
    }
    state
}

/// Every slot any ticker has a bar on, sorted. Each ticker's bars are
/// sorted already, so they are merged in one at a time; tickers with the
/// same slots as the timeline so far (the usual case) cost one comparison
/// pass.
fn timeline(data: &[Vec<Bar>]) -> Vec<i64> {
    let Some((first, rest)) = data.split_first() else {
        return Vec::new();
    };
    let mut timeline: Vec<i64> = first.iter().map(BarData::timestamp).collect();
    for bars in rest {
        let same = bars.len() == timeline.len()
            && bars.iter().zip(&timeline).all(|(b, &t)| b.timestamp() == t);
        if same {
            continue;
        }
        let mut merged = Vec::with_capacity(timeline.len().max(bars.len()));
        let (mut i, mut j) = (0, 0);
        while i < timeline.len() || j < bars.len() {
            let a = timeline.get(i).copied().unwrap_or(i64::MAX);
            let b = bars.get(j).map_or(i64::MAX, BarData::timestamp);
            merged.push(a.min(b));
            i += usize::from(a <= b);
            j += usize::from(b <= a);
        }
        timeline = merged;
    }
    timeline
}

/// One empty [`Memo`] per ticker.
fn memos(n: usize) -> Vec<Memo> {
    (0..n).map(|_| Memo::default()).collect()
}

/// Source of bars for a fill pass: either directly from the run's current
/// bars (zero allocation) or from an explicit intrabar slice.
enum BarsSource<'a> {
    Current,
    Slice(&'a [Option<Bar>]),
}

/// Mutable state of one run.
struct Run<'a> {
    config: &'a Config,
    data: &'a [Vec<Bar>],
    slot_closes: &'a [f64],
    slot_opens: &'a [f64],
    /// [`Prepared::slot_bits`].
    slot_bits: &'a [u64],
    /// Last rate ticker resolved by `resolve_rate`, with its index.
    rate_index: std::cell::Cell<Option<(Ticker, Option<usize>)>>,
    actions: &'a [Vec<CorporateAction>],
    /// [`Prepared::action_order`] and the index of the first not applied.
    action_order: &'a [(i64, u32)],
    action_next: usize,
    /// Tickers of the actions due on a slot (scratch).
    action_due: Vec<u32>,
    /// Next corporate action of each ticker.
    action_cursors: Vec<usize>,
    /// Tickers whose later bars are ignored.
    delisted: Vec<bool>,
    /// Whether any ticker has been delisted so far.
    any_delisted: bool,
    /// Index of the ticker quoting each ticker's currency, `None` for base.
    fx_source: Vec<Option<usize>>,
    /// Every ticker trades in the base currency (no FX lookup needed).
    all_base_fx: bool,
    /// Any ticker is a derivative (future or perpetual).
    has_derivatives: bool,
    cursors: Vec<usize>,
    active: Vec<bool>,
    /// Every ticker has a bar on every slot of the timeline.
    aligned: bool,
    /// Current index into `timeline`.
    slot_idx: usize,
    portfolio: Portfolio,
    /// Bitset of tickers with a non-zero position (in ascending ticker order).
    held_bits: Vec<u64>,
    /// Number of currently open non-derivative short positions.
    spot_short_count: usize,
    book: Vec<Pending>,
    /// True while every order in `book` is a plain market order without legs,
    /// OCO, reduce-only, liquidation, or `Day`/`GTD` time-in-force.
    book_simple_market: bool,
    /// Out-of-line bracket exit legs indexed by `Pending::legs_idx`.
    legs_pool: Vec<Legs>,
    /// Number of open orders in `book` per ticker, for O(1) `pending_orders` checks.
    pending_counts: Vec<u32>,
    next_id: OrderId,
    /// `(trade_idx, entered_qty, exited_qty)` of each ticker's open round trip.
    open_trade: Vec<Option<(usize, f64, f64)>>,
    result: BacktestResult,
    scratch: Scratch,
    /// No ticker has corporate actions.
    no_actions: bool,
    /// A margin account, or derivatives: margin checks run.
    has_margin: bool,
    /// Any cash interest, margin interest, borrow fee, or short rebate may apply.
    has_carry: bool,
    /// Any ticker is a perpetual with funding.
    #[cfg(feature = "crypto")]
    has_perpetuals: bool,
    /// A cross-margined perpetual was liquidated on this slot.
    insured: Option<usize>,
    /// Finer bars per ticker.
    intrabar: &'a [SubBars],
    /// Funding rates per ticker.
    #[cfg_attr(not(feature = "crypto"), allow(dead_code))]
    funding: &'a [Vec<(i64, f64)>],
}

/// Buffers of [`Run::fill`], reused from slot to slot.
#[derive(Default)]
struct Scratch {
    /// `(book_idx, raw_price, slip, at_open, class)`.
    hits: Vec<(usize, f64, bool, bool, u8)>,
    hits_tmp: Vec<(usize, f64, bool, bool, u8)>,
    expired: Vec<usize>,
    done: Vec<bool>,
    bars: Vec<Option<Bar>>,
    /// Scratch index lists for 2-class causal ordering in `fill_market_fast`.
    class0: Vec<u32>,
    class1: Vec<u32>,
    /// `apply` / `cap_entries` buffers, reused across slots.
    entries: Vec<usize>,
    priority: Vec<(usize, f64)>,
    ranked: Vec<(Option<f64>, u64, usize)>,
    gone: Vec<Pending>,
    entry_orders: Vec<Pending>,
    /// Ticker sets for `apply` / `cap_entries`: O(1) membership instead
    /// of scans of the entry, priority and left-out lists.
    entry_set: Marks,
    in_book: Marks,
    seen: Marks,
    picked: Marks,
    has_priority: Marks,
    /// Last priority per ticker (valid where `has_priority`).
    priority_of: Vec<f64>,
    /// Rank of each kept entry (valid where `picked`).
    rank_of: Vec<usize>,
}

/// A set of ticker indices, emptied in O(1): a ticker is in it when its
/// stamp equals the current generation.
#[derive(Default)]
struct Marks {
    stamp: Vec<u32>,
    generation: u32,
}

impl Marks {
    /// Empties the set, for tickers `0..n`.
    fn reset(&mut self, n: usize) {
        if self.stamp.len() < n {
            self.stamp.resize(n, 0);
        }
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.stamp.fill(0);
            self.generation = 1;
        }
    }

    /// Adds `k`; whether it was not in the set.
    #[inline]
    fn insert(&mut self, k: usize) -> bool {
        let fresh = self.stamp[k] != self.generation;
        self.stamp[k] = self.generation;
        fresh
    }

    #[inline]
    fn contains(&self, k: usize) -> bool {
        self.generation != 0 && self.stamp.get(k) == Some(&self.generation)
    }
}

/// Bracket exits to place.
struct Spawn {
    entry: Pending,
    quantity: f64,
    reference: f64,
    /// When `Some(at_open)`, spawned from a fill on the current bar and
    /// eligible for the entry-bar bracket exit pass.
    entry_bar_at_open: Option<bool>,
}

/// Newly spawned bracket exit eligible for evaluation on its entry bar.
struct EntryBarExit {
    id: OrderId,
    fill_price: f64,
    is_stop_loss: bool,
    at_open: bool,
}

impl Run<'_> {
    /// Updates `held_bits` and `spot_short_count` after a fill on ticker `k`.
    #[inline]
    fn sync_position_flags(&mut self, k: usize, was_spot_short: bool) {
        let pos = self.portfolio.position(TickerId(k));
        let now_held = pos.quantity() != 0.0;
        let now_spot_short = pos.is_short() && !pos.is_derivative();
        if now_held {
            self.held_bits[k >> 6] |= 1u64 << (k & 63);
        } else {
            self.held_bits[k >> 6] &= !(1u64 << (k & 63));
        }
        if was_spot_short != now_spot_short {
            if now_spot_short {
                self.spot_short_count += 1;
            } else {
                self.spot_short_count -= 1;
            }
        }
    }

    /// Moves the cursors of the tickers with a bar at `t`.
    #[inline]
    fn advance(&mut self, t: i64) {
        if self.aligned {
            if !self.any_delisted {
                // Every ticker's cursor is implicitly `self.slot_idx + 1`.
                return;
            }
            for k in 0..self.data.len() {
                let active = !self.delisted[k];
                self.active[k] = active;
                self.cursors[k] += usize::from(active);
            }
            return;
        }
        let n = self.data.len();
        let words = n.div_ceil(64);
        if !self.slot_bits.is_empty() {
            // A ticker has a bar on this slot exactly when its next bar is at
            // `t` (bars strictly increasing, all on the timeline): same as
            // the scan below, from one row of bits.
            let row = &self.slot_bits[self.slot_idx * words..(self.slot_idx + 1) * words];
            // 64 tickers per word, branch-free and without bounds checks.
            let groups = self.active[..n]
                .chunks_mut(64)
                .zip(self.cursors[..n].chunks_mut(64))
                .zip(self.delisted[..n].chunks(64));
            for (((active, cursors), delisted), &bits) in groups.zip(row) {
                for (j, ((a, c), &d)) in active
                    .iter_mut()
                    .zip(cursors.iter_mut())
                    .zip(delisted)
                    .enumerate()
                {
                    let on = ((bits >> j) & 1 != 0) & !d;
                    *a = on;
                    *c += usize::from(on);
                }
            }
            return;
        }
        for (k, bars) in self.data.iter().enumerate() {
            self.active[k] = !self.delisted[k]
                && bars
                    .get(self.cursors[k])
                    .is_some_and(|b| b.timestamp() == t);
            if self.active[k] {
                self.cursors[k] += 1;
            }
        }
    }

    /// Bar of ticker `k` at the current slot.
    #[inline]
    fn current(&self, k: usize) -> Option<&Bar> {
        if self.aligned && !self.any_delisted {
            return self.data.get(k)?.get(self.slot_idx);
        }
        if *self.active.get(k)? {
            self.data[k].get(self.cursors[k].checked_sub(1)?)
        } else {
            None
        }
    }

    /// Last close of ticker `k` up to the current slot.
    #[inline]
    fn last_close(&self, k: usize) -> Option<f64> {
        if self.aligned && !self.any_delisted && k < self.data.len() {
            if !self.slot_closes.is_empty() {
                return Some(self.slot_closes[self.slot_idx * self.data.len() + k]);
            }
            return self.data[k].get(self.slot_idx).map(BarData::close);
        }
        self.data
            .get(k)?
            .get(self.cursors.get(k)?.checked_sub(1)?)
            .map(BarData::close)
    }

    /// Exchange rate of ticker `k`'s currency: the FX bar's open on this
    /// slot (for fills), or its close (for valuation).
    #[inline]
    fn fx(&self, k: usize, at_open: bool) -> Option<f64> {
        if self.all_base_fx {
            return (k < self.fx_source.len()).then_some(1.0);
        }
        match *self.fx_source.get(k)? {
            None => Some(1.0),
            Some(f) => match (at_open, self.current(f)) {
                (true, Some(bar)) => Some(bar.open()),
                _ => self.last_close(f),
            },
        }
    }

    /// Applies the corporate actions effective by slot `t`.
    fn corporate_actions(&mut self, t: i64) {
        if self.no_actions {
            return;
        }
        // The due actions, from the merged order: O(due) instead of a visit
        // to every ticker. Applied ticker by ticker, each ticker's in time
        // order, exactly like a scan of every ticker would.
        let due = self.action_order[self.action_next..].partition_point(|&(at, _)| at <= t);
        if due == 0 {
            return;
        }
        let mut tickers = std::mem::take(&mut self.action_due);
        tickers.clear();
        tickers.extend(
            self.action_order[self.action_next..self.action_next + due]
                .iter()
                .map(|&(_, k)| k),
        );
        self.action_next += due;
        tickers.sort_unstable();
        tickers.dedup();
        for &k in &tickers {
            let k = k as usize;
            while let Some(action) = self.actions[k].get(self.action_cursors[k]).copied() {
                if action.timestamp > t {
                    break;
                }
                self.action_cursors[k] += 1;
                if self.delisted[k] {
                    continue;
                }
                self.corporate_action(k, action.kind, t);
            }
        }
        self.action_due = tickers;
    }

    fn corporate_action(&mut self, k: usize, kind: CorporateActionKind, t: i64) {
        let ticker = TickerId(k);
        let q = self.portfolio.position(ticker).quantity();
        match kind {
            CorporateActionKind::Dividend { amount: per_share } => {
                if q == 0.0 {
                    return;
                }
                let fx = self
                    .fx(k, true)
                    .unwrap_or(self.portfolio.position(ticker).fx());
                let amount = q * per_share * fx;
                self.portfolio.charge(-amount);
                if let Some((i, _, _)) = self.open_trade[k] {
                    self.result.trades[i].pnl += amount;
                }
                self.result.events.push(Event::Dividend {
                    timestamp: t,
                    ticker,
                    per_share,
                    amount,
                });
            }
            CorporateActionKind::Split { ratio } => {
                self.portfolio.split(ticker, ratio);
                for p in self.book.iter_mut().filter(|p| p.order.ticker == ticker) {
                    p.split(ratio);
                }
                if let Some((i, entered, exited)) = &mut self.open_trade[k] {
                    let trade = &mut self.result.trades[*i];
                    trade.quantity *= ratio;
                    trade.entry_price /= ratio;
                    trade.exit_price = trade.exit_price.map(|p| p / ratio);
                    *entered *= ratio;
                    *exited *= ratio;
                }
                self.result.events.push(Event::Split {
                    timestamp: t,
                    ticker,
                    ratio,
                });
            }
            CorporateActionKind::Delisting { price } => {
                let price = price.or_else(|| self.last_close(k));
                let mut spawned = Vec::new();
                let (gone, kept) = std::mem::take(&mut self.book)
                    .into_iter()
                    .partition::<Vec<_>, _>(|p| p.order.ticker == ticker);
                self.book = kept;
                self.pending_counts[k] = 0;
                for p in gone {
                    self.leave(&p, t, Some(UnfilledReason::Delisted), &mut spawned);
                }
                if q != 0.0
                    && let Some(price) = price
                {
                    self.force_close(k, q.abs(), price, false, false, t);
                }
                if self.aligned && !self.any_delisted {
                    // Materialize implicit aligned cursors before switching to per-ticker tracking.
                    self.cursors.fill(self.slot_idx + 1);
                }
                self.delisted[k] = true;
                self.any_delisted = true;
                self.active[k] = false;
                self.result.events.push(Event::Delisted {
                    timestamp: t,
                    ticker,
                    price,
                });
            }
        }
    }

    /// Fill price, fee and penalty of closing `quantity` of ticker `k` at
    /// `raw` (before slippage), with exchange rate `fx`.
    #[allow(clippy::too_many_arguments)]
    fn close_terms(
        &self,
        k: usize,
        side: Side,
        quantity: f64,
        raw: f64,
        slip: bool,
        liquidation: bool,
        fx: f64,
    ) -> (f64, f64, f64) {
        let price = if slip {
            self.config.slipped(k, side, raw)
        } else {
            raw
        };
        let notional = price * quantity * self.config.instrument[k].multiplier() * fx;
        let penalty = if liquidation {
            notional * self.config.liquidation.penalty
        } else {
            0.0
        };
        (price, self.fee(k, notional, quantity) + penalty, penalty)
    }

    /// Closes `quantity` of ticker `k`'s position at `raw` now, outside the
    /// book (liquidation during the bar, delisting).
    fn force_close(
        &mut self,
        k: usize,
        quantity: f64,
        raw: f64,
        slip: bool,
        liquidation: bool,
        t: i64,
    ) {
        let ticker = TickerId(k);
        let pos_before = *self.portfolio.position(ticker);
        let held = pos_before.quantity();
        let was_spot_short = pos_before.is_short() && !pos_before.is_derivative();
        let quantity = quantity.min(held.abs());
        if quantity <= DUST {
            return;
        }
        let side = if held > 0.0 { Side::Sell } else { Side::Buy };
        let fx = self.fx(k, true).unwrap_or(pos_before.fx());
        let (price, fee, penalty) = self.close_terms(k, side, quantity, raw, slip, liquidation, fx);
        let delta = if held > 0.0 { -quantity } else { quantity };
        let id = self.next_id;
        self.next_id += 1;
        self.track(k, held, delta, price, fx, fee, t);
        let notional = price * quantity * self.config.instrument[k].multiplier() * fx;
        let terms = margin::terms(self.config, k, notional);
        let effect = self
            .portfolio
            .apply_fill(ticker, side, quantity, price, fx, fee, terms);
        self.sync_position_flags(k, was_spot_short);
        self.result.fills.push(Fill {
            order_id: id,
            ticker,
            side,
            quantity,
            price,
            fx,
            fee,
            timestamp: t,
        });
        if liquidation {
            self.liquidated(k, quantity, price, penalty, effect, fee, t);
        }
    }

    /// Records a liquidation fill of ticker `k`. An isolated perpetual may
    /// not lose more than its margin: the insurance fund pays the rest.
    #[allow(clippy::too_many_arguments)]
    fn liquidated(
        &mut self,
        k: usize,
        quantity: f64,
        price: f64,
        penalty: f64,
        effect: FillEffect,
        fee: f64,
        t: i64,
    ) {
        self.result.events.push(Event::Liquidation {
            timestamp: t,
            ticker: TickerId(k),
            quantity,
            price,
            penalty,
        });
        if !self.config.instrument[k].caps_loss() {
            return;
        }
        if margin::is_isolated(self.config, k) {
            let net = effect.realized + effect.released - fee;
            if net < 0.0 {
                self.cover(k, -net, t);
            }
        } else {
            // Settled once the slot's liquidations are done.
            self.insured = Some(k);
        }
    }

    /// After a slot's liquidations of cross-margined perpetuals: the cross
    /// pool cannot end below zero, the insurance fund pays the rest.
    fn settle(&mut self, t: i64) {
        if let Some(k) = self.insured.take() {
            let equity = margin::cross(self.config, &self.portfolio).equity;
            if equity < 0.0 {
                self.cover(k, -equity, t);
            }
        }
    }

    /// The insurance fund pays `amount` for ticker `k`'s liquidation.
    fn cover(&mut self, k: usize, amount: f64, t: i64) {
        self.portfolio.charge(-amount);
        if let Some(i) = self
            .result
            .trades
            .iter()
            .rposition(|tr| tr.ticker.index() == k)
        {
            self.result.trades[i].pnl += amount;
        }
        self.result.events.push(Event::InsuranceFund {
            timestamp: t,
            ticker: TickerId(k),
            amount,
        });
    }

    /// Price each position is valued at: its last price.
    fn marks(&self) -> Vec<f64> {
        self.portfolio
            .positions()
            .iter()
            .map(|p| p.last_price().or(p.avg_price()).unwrap_or(0.0))
            .collect()
    }

    /// Worst price of ticker `k`'s bar for its position: the low for a
    /// long, the high for a short.
    fn worst(&self, k: usize, bar: &Bar) -> f64 {
        if self.portfolio.position(TickerId(k)).quantity() > 0.0 {
            bar.low()
        } else {
            bar.high()
        }
    }

    /// Finer bars of this slot for every ticker in `movers`, grouped by
    /// time: `(ticker, open, worst, close)`. `None` unless every mover has
    /// finer bars that reach its bar's worst price.
    fn sub_path(&self, t: i64, movers: &[usize]) -> Option<Vec<Vec<Step>>> {
        self.config.intrabar?;
        let mut all: Vec<(i64, usize, f64, f64, f64)> = Vec::new();
        for &k in movers {
            let bar = self.current(k)?;
            let subs = self.intrabar.get(k)?;
            let lo = subs.partition_point(|(slot, _)| *slot < t);
            let hi = subs.partition_point(|(slot, _)| *slot <= t);
            let subs = subs.get(lo..hi)?;
            if subs.is_empty() {
                return None;
            }
            let long = self.portfolio.position(TickerId(k)).quantity() > 0.0;
            let main = self.worst(k, bar);
            let reached = if long {
                let low = subs
                    .iter()
                    .map(|(_, b)| b.low())
                    .fold(f64::INFINITY, f64::min);
                low <= main + INTRABAR_TOLERANCE * main.abs()
            } else {
                let high = subs
                    .iter()
                    .map(|(_, b)| b.high())
                    .fold(f64::NEG_INFINITY, f64::max);
                high >= main - INTRABAR_TOLERANCE * main.abs()
            };
            if !reached {
                return None;
            }
            for (_, b) in subs {
                let worst = if long { b.low() } else { b.high() };
                all.push((b.timestamp(), k, b.open(), worst, b.close()));
            }
        }
        all.sort_by_key(|&(ts, k, ..)| (ts, k));
        let mut groups: Vec<Vec<Step>> = Vec::new();
        let mut last = None;
        for (ts, k, open, worst, close) in all {
            if last != Some(ts) {
                groups.push(Vec::new());
                last = Some(ts);
            }
            if let Some(g) = groups.last_mut() {
                g.push((k, open, worst, close));
            }
        }
        Some(groups)
    }

    /// Where a pool breaks during this bar. `surplus` values it at given
    /// prices (indexed by ticker). Movers go from their open to their worst
    /// price, or along their finer bars when they resolve the bar; other
    /// tickers stay at their last price. Returns the prices at the breach
    /// and whether finer bars decided it.
    fn breach(
        &self,
        t: i64,
        movers: &[usize],
        surplus: &dyn Fn(&[f64]) -> f64,
    ) -> Option<(Vec<f64>, bool)> {
        let marks = self.marks();
        let ends: Vec<(usize, f64, f64)> = movers
            .iter()
            .filter_map(|&k| {
                let bar = self.current(k)?;
                Some((k, bar.open(), self.worst(k, bar)))
            })
            .collect();
        let along = |base: &[f64], legs: &[(usize, f64, f64)], s: f64| -> Vec<f64> {
            let mut p = base.to_vec();
            for &(k, from, to) in legs {
                p[k] = from + s * (to - from);
            }
            p
        };
        // Safe even at every worst price: no breach, whatever the path.
        if surplus(&along(&marks, &ends, 1.0)) >= 0.0 {
            return None;
        }
        if let Some(groups) = self.sub_path(t, movers) {
            let mut current = marks;
            for group in groups {
                let legs: Vec<(usize, f64, f64)> = group
                    .iter()
                    .map(|&(k, open, worst, _)| (k, open, worst))
                    .collect();
                if let Some(s) = margin::first_breach(|s| surplus(&along(&current, &legs, s))) {
                    return Some((along(&current, &legs, s), true));
                }
                for &(k, _, _, close) in &group {
                    current[k] = close;
                }
            }
            return None;
        }
        margin::first_breach(|s| surplus(&along(&marks, &ends, s)))
            .map(|s| (along(&marks, &ends, s), false))
    }

    /// Tickers in the cross pool.
    fn cross_members(&self) -> Vec<usize> {
        (0..self.data.len())
            .filter(|&k| {
                let pos = self.portfolio.position(TickerId(k));
                pos.quantity() != 0.0
                    && !margin::is_isolated(self.config, k)
                    && margin::cross_part(self.config, k, pos) != Totals::default()
            })
            .collect()
    }

    /// The cross pool of `portfolio` with `members` valued at `prices`.
    fn cross_at(&self, portfolio: &Portfolio, members: &[usize], prices: &[f64]) -> Totals {
        let mut t = Totals {
            equity: portfolio.cash(),
            ..Totals::default()
        };
        for &k in members {
            let pos = portfolio.position(TickerId(k)).at(prices[k]);
            t.add(margin::cross_part(self.config, k, &pos));
        }
        t
    }

    /// Closes `quantity` of ticker `k` at `raw` in a copy of the portfolio.
    fn simulate_close(&self, portfolio: &mut Portfolio, k: usize, quantity: f64, raw: f64) {
        let ticker = TickerId(k);
        let pos = *portfolio.position(ticker);
        let quantity = quantity.min(pos.quantity().abs());
        if quantity <= DUST {
            return;
        }
        let side = if pos.quantity() > 0.0 {
            Side::Sell
        } else {
            Side::Buy
        };
        let fx = pos.fx();
        let (price, fee, _) = self.close_terms(k, side, quantity, raw, true, true, fx);
        let notional = price * quantity * pos.multiplier() * fx;
        let terms = margin::terms(self.config, k, notional);
        portfolio.apply_fill(ticker, side, quantity, price, fx, fee, terms);
    }

    /// Partial liquidation: what to close of `candidates` (at `at`) so that
    /// the pool survives at `stress` prices, largest losers first. The
    /// flag is `false` when closing every candidate is not enough.
    fn plan_partial(
        &self,
        members: &[usize],
        candidates: &[usize],
        at: &[f64],
        stress: &[f64],
    ) -> (Vec<(usize, f64)>, bool) {
        let survives = |p: &Portfolio| self.cross_at(p, members, stress).surplus() >= 0.0;
        let mut order: Vec<usize> = candidates.to_vec();
        let loss = |k: usize| self.portfolio.position(TickerId(k)).at(at[k]).unrealized();
        order.sort_by(|&a, &b| loss(a).total_cmp(&loss(b)));
        let mut sim = self.portfolio.clone();
        let mut plan = Vec::new();
        for k in order {
            if survives(&sim) {
                return (plan, true);
            }
            let held = sim.position(TickerId(k)).quantity().abs();
            let mut full = sim.clone();
            self.simulate_close(&mut full, k, held, at[k]);
            if !survives(&full) {
                sim = full;
                plan.push((k, held));
                continue;
            }
            // Smallest part of this position that is enough.
            let (mut lo, mut hi) = (0.0, held);
            for _ in 0..60 {
                let mid = (lo + hi) / 2.0;
                let mut trial = sim.clone();
                self.simulate_close(&mut trial, k, mid, at[k]);
                if survives(&trial) {
                    hi = mid;
                } else {
                    lo = mid;
                }
            }
            let quantity = if self.config.fractional {
                hi
            } else {
                hi.ceil().min(held)
            };
            plan.push((k, quantity));
            return (plan, true);
        }
        let enough = survives(&sim);
        (plan, enough)
    }

    /// Cancels every open order (margin call).
    fn cancel_book(&mut self, t: i64) {
        self.book_simple_market = true;
        for p in std::mem::take(&mut self.book) {
            self.pending_counts[p.order.ticker.0] = 0;
            self.result
                .unfilled
                .push(unfilled(&p, t, UnfilledReason::MarginCall));
        }
    }

    /// Cancels the open orders of ticker `k` (its isolated liquidation).
    fn cancel_ticker(&mut self, k: usize, t: i64) {
        if self.pending_counts[k] == 0 {
            return;
        }
        let mut gone = std::mem::take(&mut self.scratch.gone);
        gone.clear();
        self.book.retain(|p| {
            let out = p.order.ticker.0 == k;
            if out {
                gone.push(*p);
            }
            !out
        });
        self.pending_counts[k] = 0;
        for p in &gone {
            self.result
                .unfilled
                .push(unfilled(p, t, UnfilledReason::MarginCall));
        }
        self.scratch.gone = gone;
    }

    /// Books a market order closing `quantity` of ticker `k` on its next
    /// bar, as a liquidation.
    fn book_liquidation(&mut self, t: i64, k: usize, quantity: f64) {
        let q = self.portfolio.position(TickerId(k)).quantity();
        let quantity = quantity.min(q.abs());
        if quantity <= DUST {
            return;
        }
        let side = if q > 0.0 { Side::Sell } else { Side::Buy };
        let id = self.next_id;
        self.next_id += 1;
        self.book(
            t,
            id,
            Order::market(TickerId(k), side, quantity),
            None,
            None,
        );
        if let Some(p) = self.book.last_mut()
            && p.id == id
        {
            p.liquidation = true;
            self.book_simple_market = false;
        }
    }

    /// Liquidations during the bar: each isolated position alone, then the
    /// cross pool. Returns `true` on a cross margin call.
    fn check_margin_intrabar(&mut self, t: i64) -> bool {
        if !self.has_margin {
            return false;
        }
        let config = self.config;
        // Isolated positions.
        for k in 0..self.data.len() {
            let pos = *self.portfolio.position(TickerId(k));
            if pos.quantity() == 0.0 || !margin::is_isolated(config, k) || self.current(k).is_none()
            {
                continue;
            }
            let surplus =
                |prices: &[f64]| margin::isolated_pool(config, k, &pos.at(prices[k])).surplus();
            if let Some((prices, _)) = self.breach(t, &[k], &surplus) {
                self.cancel_ticker(k, t);
                self.force_close(k, pos.quantity().abs(), prices[k], true, true, t);
            }
        }
        // Cross pool.
        let members = self.cross_members();
        if members.is_empty() {
            return false;
        }
        let movers: Vec<usize> = members
            .iter()
            .copied()
            .filter(|&k| self.current(k).is_some())
            .collect();
        let portfolio = &self.portfolio;
        let surplus = |prices: &[f64]| self.cross_at(portfolio, &members, prices).surplus();
        let Some((prices, resolved)) = self.breach(t, &movers, &surplus) else {
            return false;
        };
        let at_breach = self.cross_at(&self.portfolio, &members, &prices);
        self.result.events.push(Event::MarginCall {
            timestamp: t,
            intrabar: true,
            resolved,
            equity: at_breach.equity,
            requirement: at_breach.maintenance,
        });
        self.cancel_book(t);
        // Stress: every mover at its worst price of the bar.
        let mut stress = self.marks();
        for &k in &movers {
            if let Some(bar) = self.current(k) {
                stress[k] = self.worst(k, bar);
            }
        }
        let (plan, enough) = if config.liquidation.partial {
            self.plan_partial(&members, &movers, &prices, &stress)
        } else {
            (Vec::new(), false)
        };
        let closes: Vec<(usize, f64)> = if config.liquidation.partial {
            plan
        } else {
            movers
                .iter()
                .map(|&k| (k, self.portfolio.position(TickerId(k)).quantity().abs()))
                .collect()
        };
        for (k, quantity) in closes {
            self.force_close(k, quantity, prices[k], true, true, t);
        }
        if !enough {
            // Positions without a bar now close at their next open.
            for &k in &members {
                if !movers.contains(&k) {
                    let q = self.portfolio.position(TickerId(k)).quantity().abs();
                    self.book_liquidation(t, k, q);
                }
            }
            if config.liquidation.partial {
                // Not enough: close what is left of the movers too.
                for &k in &movers {
                    let q = self.portfolio.position(TickerId(k)).quantity().abs();
                    self.force_close(k, q, prices[k], true, true, t);
                }
            }
        }
        true
    }

    /// Evaluates an annual [`Rate`] using the latest close known before the
    /// current slot (for [`Rate::Series`]) to avoid lookahead on rate accrual.
    fn resolve_rate(&self, rate: Rate) -> f64 {
        match rate {
            Rate::Fixed(r) => r,
            Rate::Series {
                ticker,
                spread,
                floor,
            } => {
                // The rate's ticker index, found once per run instead of by a
                // name search over every ticker on every slot.
                let k = match self.rate_index.get() {
                    Some((t, k)) if t == ticker => k,
                    _ => {
                        let k = self.config.ticker.iter().position(|&t| t == ticker);
                        self.rate_index.set(Some((ticker, k)));
                        k
                    }
                };
                let close = k
                    .and_then(|k| {
                        let cur = if self.aligned && !self.any_delisted {
                            self.slot_idx + 1
                        } else {
                            self.cursors[k]
                        };
                        let idx = if self.active[k] && cur >= 2 {
                            Some(cur - 2)
                        } else {
                            cur.checked_sub(1)
                        };
                        self.data[k].get(idx?)
                    })
                    .map(BarData::close);
                match close {
                    Some(c) => (c / 100.0 + spread).max(floor),
                    None => floor,
                }
            }
        }
    }

    /// Interest on negative free cash (excluding spot short-sale proceeds),
    /// positive free-cash yield, short rebates and borrow fees for `dt`
    /// seconds. Returns the step's realized risk-free cash accrual fraction.
    #[inline]
    fn carry(&mut self, dt: i64) -> f64 {
        if !self.has_carry {
            return 0.0;
        }
        let years = dt as f64 / YEAR;
        let cash_r = self.resolve_rate(self.config.cash_rate);
        let cash_return = cash_r * years;

        let mut spot_short_mv = 0.0;
        if self.spot_short_count > 0 {
            for (w, &bits) in self.held_bits.iter().enumerate() {
                let mut m = bits;
                while m != 0 {
                    let k = (w << 6) + m.trailing_zeros() as usize;
                    m &= m - 1;
                    let pos = self.portfolio.position(TickerId(k));
                    if pos.is_short() && !pos.is_derivative() {
                        spot_short_mv += pos.exposure();
                    }
                }
            }
        }

        let interest_base = self.portfolio.cash() - spot_short_mv;
        if interest_base < 0.0 {
            let margin_r = match self.config.margin_rate {
                Some(rate) => self.resolve_rate(rate),
                None => self.config.margin.map_or(0.0, |m| m.interest_rate),
            };
            if margin_r > 0.0 {
                self.portfolio.charge(-interest_base * margin_r * years);
            }
        } else if interest_base > 0.0 && cash_r > 0.0 {
            self.portfolio.charge(-interest_base * cash_r * years);
        }

        if let Some(m) = self.config.margin {
            if m.short_rebate > 0.0 && spot_short_mv > 0.0 {
                self.portfolio
                    .charge(-spot_short_mv * m.short_rebate * years);
            }
            if m.borrow_rate > 0.0 && self.spot_short_count > 0 {
                for (w, &bits) in self.held_bits.iter().enumerate() {
                    let mut mask = bits;
                    while mask != 0 {
                        let k = (w << 6) + mask.trailing_zeros() as usize;
                        mask &= mask - 1;
                        let pos = *self.portfolio.position(TickerId(k));
                        if pos.is_short() && !pos.is_derivative() {
                            let fee = pos.exposure() * m.borrow_rate * years;
                            self.portfolio.charge(fee);
                            if let Some((i, _, _)) = self.open_trade[k] {
                                self.result.trades[i].pnl -= fee;
                            }
                        }
                    }
                }
            }
        }
        cash_return
    }

    /// Funding of perpetuals for the payments in `(from, to]`, at each
    /// position's last price. Isolated positions pay from their margin.
    #[cfg(feature = "crypto")]
    fn funding(&mut self, from: i64, to: i64) {
        for k in 0..self.data.len() {
            let Some((rate, interval)) = self.config.instrument[k].funding() else {
                continue;
            };
            let pos = *self.portfolio.position(TickerId(k));
            if pos.quantity() == 0.0 {
                continue;
            }
            let series = &self.funding[k];
            let total = if series.is_empty() {
                (to.div_euclid(interval) - from.div_euclid(interval)) as f64 * rate
            } else {
                let lo = series.partition_point(|(ts, _)| *ts <= from);
                let hi = series.partition_point(|(ts, _)| *ts <= to);
                series[lo..hi].iter().map(|(_, r)| r).sum()
            };
            if total == 0.0 {
                continue;
            }
            let pay = crate::backtest::instrument::funding_payment(&pos, total);
            if margin::is_isolated(self.config, k) {
                self.portfolio.charge_isolated(TickerId(k), pay);
            } else {
                self.portfolio.charge(pay);
            }
            if let Some((i, _, _)) = self.open_trade[k] {
                self.result.trades[i].pnl -= pay;
            }
        }
    }

    /// Marks held positions at the slot's closes and latest exchange rates,
    /// returning `(equity, gross_exposure)` in one pass over `held_bits`.
    #[inline]
    fn mark_and_totals(&mut self, t: i64) -> (f64, f64) {
        let mut value = 0.0;
        let mut gross = 0.0;
        // Fast path: aligned timeline, no delistings, all base-currency spot shares.
        // Reads contiguous `slot_closes` row (L1 hit) and updates 64-byte `Position`.
        if self.aligned && !self.any_delisted && self.all_base_fx && !self.has_derivatives {
            let n = self.data.len();
            let positions = self.portfolio.positions_mut();
            if !self.slot_closes.is_empty() {
                let row = &self.slot_closes[self.slot_idx * n..(self.slot_idx + 1) * n];
                for (w, &bits) in self.held_bits.iter().enumerate() {
                    let mut m = bits;
                    while m != 0 {
                        let k = (w << 6) + m.trailing_zeros() as usize;
                        m &= m - 1;
                        let close = row[k];
                        let pos = &mut positions[k];
                        pos.set_mark(close, t);
                        let v = pos.quantity() * close;
                        value += v;
                        gross += v.abs();
                    }
                }
            } else {
                let s = self.slot_idx;
                for (w, &bits) in self.held_bits.iter().enumerate() {
                    let mut m = bits;
                    while m != 0 {
                        let k = (w << 6) + m.trailing_zeros() as usize;
                        m &= m - 1;
                        let close = self.data[k][s].close();
                        let pos = &mut positions[k];
                        pos.set_mark(close, t);
                        let v = pos.quantity() * close;
                        value += v;
                        gross += v.abs();
                    }
                }
            }
            return (self.portfolio.cash() + value, gross);
        }
        let all_base_fx = self.all_base_fx;
        for (w, &bits) in self.held_bits.iter().enumerate() {
            let mut m = bits;
            while m != 0 {
                let k = (w << 6) + m.trailing_zeros() as usize;
                m &= m - 1;
                let close = if self.aligned && !self.any_delisted {
                    self.data[k].get(self.slot_idx).map(BarData::close)
                } else if self.active[k] {
                    self.data[k].get(self.cursors[k] - 1).map(BarData::close)
                } else {
                    None
                };
                let fx = if !all_base_fx && self.fx_source[k].is_some() {
                    self.fx(k, false)
                } else {
                    None
                };
                let v = self.portfolio.mark_and_value(TickerId(k), close, fx, t);
                value += v;
                gross += v.abs();
            }
        }
        (self.portfolio.cash() + value, gross)
    }

    /// Margin check at the close. Isolated positions below maintenance get
    /// a liquidation order for their next bar. When the cross pool is below
    /// maintenance (a margin call): every open order is cancelled, and its
    /// positions (or, with partial liquidation, the largest losers, as much
    /// as needed) get liquidation orders. Returns `true` on a margin call.
    fn check_margin(&mut self, t: i64) -> bool {
        if !self.has_margin {
            return false;
        }
        // The cross pool first: its margin call cancels every open order.
        let called = self.check_cross_at_close(t);
        let config = self.config;
        for k in 0..self.data.len() {
            let pos = *self.portfolio.position(TickerId(k));
            if pos.quantity() != 0.0
                && margin::is_isolated(config, k)
                && margin::isolated_pool(config, k, &pos).surplus() < 0.0
                && !self
                    .book
                    .iter()
                    .any(|p| p.liquidation && p.order.ticker.0 == k)
            {
                self.cancel_ticker(k, t);
                self.book_liquidation(t, k, pos.quantity().abs());
            }
        }
        called
    }

    /// The cross pool part of [`check_margin`](Self::check_margin).
    fn check_cross_at_close(&mut self, t: i64) -> bool {
        let config = self.config;
        let members = self.cross_members();
        if members.is_empty() {
            return false;
        }
        let marks = self.marks();
        let pool = self.cross_at(&self.portfolio, &members, &marks);
        if pool.surplus() >= 0.0 {
            return false;
        }
        self.result.events.push(Event::MarginCall {
            timestamp: t,
            intrabar: false,
            resolved: false,
            equity: pool.equity,
            requirement: pool.maintenance,
        });
        self.cancel_book(t);
        let plan = if config.liquidation.partial {
            match self.plan_partial(&members, &members, &marks, &marks) {
                (plan, true) => plan,
                _ => Vec::new(),
            }
        } else {
            Vec::new()
        };
        let plan = if plan.is_empty() {
            members
                .iter()
                .map(|&k| (k, self.portfolio.position(TickerId(k)).quantity().abs()))
                .collect()
        } else {
            plan
        };
        for (k, quantity) in plan {
            self.book_liquidation(t, k, quantity);
        }
        true
    }

    /// Adds an order to the book, or records it as invalid.
    #[inline(always)]
    fn book(
        &mut self,
        t: i64,
        id: OrderId,
        order: Order,
        legs: Option<Legs>,
        oco: Option<OrderId>,
    ) {
        let k = order.ticker.0;
        let legs_valid = match legs {
            None => true,
            Some(l) => [l.take_profit, l.stop_loss]
                .into_iter()
                .flatten()
                .all(|kind| Order { kind, ..order }.is_valid()),
        };
        let tradable = !self.config.reference.get(k).copied().unwrap_or(true);
        // Market orders on aligned non-delisted tickers always have a current
        // bar and never read `Pending::best` (unless modified later, which
        // refreshes `best` via `last_close`), so skip the price load.
        let reference = if matches!(order.kind, crate::backtest::order::OrderKind::Market)
            && self.aligned
            && !self.any_delisted
            && k < self.data.len()
        {
            Some(0.0)
        } else {
            self.last_close(k)
        };
        match reference {
            Some(reference) if tradable && order.is_valid() && legs_valid => {
                let legs_idx = match legs {
                    None => NO_LEGS,
                    Some(l) => {
                        let idx = self.legs_pool.len() as u32;
                        self.legs_pool.push(l);
                        idx
                    }
                };
                if !matches!(order.kind, crate::backtest::order::OrderKind::Market)
                    || order.reduce_only
                    || matches!(order.time_in_force, TimeInForce::Day | TimeInForce::GTD(_))
                    || legs_idx != NO_LEGS
                    || oco.is_some()
                {
                    self.book_simple_market = false;
                }
                self.book
                    .push(Pending::new(id, order, reference, legs_idx, oco));
                self.pending_counts[k] += 1;
            }
            _ => self.result.unfilled.push(Unfilled {
                order_id: id,
                order,
                filled: 0.0,
                timestamp: t,
                reason: UnfilledReason::Invalid,
            }),
        }
    }

    /// Whether ticker `k` holds a position.
    #[inline]
    fn held(&self, k: usize) -> bool {
        self.portfolio.position(TickerId(k)).quantity().abs() > DUST
    }

    /// Whether an order on ticker `k` would be an entry for
    /// [`Config::with_max_positions`]: `k` is flat with nothing waiting.
    #[inline]
    fn is_entry(&self, k: usize) -> bool {
        !self.held(k) && self.pending_counts.get(k).copied().unwrap_or(0) == 0
    }

    /// Orders this slot's new entries by priority (higher first, none last),
    /// then by [`Config::with_entry_tiebreak`], and enforces
    /// [`Config::with_max_positions`] when set. Open positions and flat tickers
    /// waiting from earlier slots keep their places ahead of new entries.
    /// Kept new entries are placed in the book in their ranked order so cash-
    /// constrained fills also respect priority rather than alphabetical ticker
    /// order. Left-out entries leave the book as [`UnfilledReason::MaxPositions`].
    fn cap_entries(&mut self, t: i64, entries: &mut Vec<usize>, priority: &[(usize, f64)]) {
        let n = self.data.len();
        // An entry whose orders were all cancelled or invalid takes no place.
        self.scratch.in_book.reset(n);
        for p in &self.book {
            self.scratch.in_book.insert(p.order.ticker.0);
        }
        entries.retain(|&k| self.scratch.in_book.contains(k));
        if entries.is_empty() {
            return;
        }
        let free = match self.config.max_positions {
            None => None,
            Some(max) => {
                // Distinct tickers waiting in the book from earlier slots.
                self.scratch.entry_set.reset(n);
                for &k in entries.iter() {
                    self.scratch.entry_set.insert(k);
                }
                self.scratch.seen.reset(n);
                let mut waiting = 0usize;
                for p in &self.book {
                    let j = p.order.ticker.0;
                    if self.scratch.seen.insert(j)
                        && !self.held(j)
                        && !self.scratch.entry_set.contains(j)
                    {
                        waiting += 1;
                    }
                }
                Some(max.saturating_sub(self.portfolio.open_positions() + waiting))
            }
        };
        if entries.len() == 1 && free.is_none_or(|f| f >= 1) {
            return;
        }
        // Last call wins; NaN counts as no priority.
        self.scratch.has_priority.reset(n);
        if self.scratch.priority_of.len() < n {
            self.scratch.priority_of.resize(n, f64::NAN);
        }
        for &(k, p) in priority {
            self.scratch.has_priority.insert(k);
            self.scratch.priority_of[k] = p;
        }
        let mut ranked = std::mem::take(&mut self.scratch.ranked);
        ranked.clear();
        {
            let scratch = &self.scratch;
            let score = |k: usize| {
                scratch
                    .has_priority
                    .contains(k)
                    .then(|| scratch.priority_of[k])
                    .filter(|p| !p.is_nan())
            };
            let tiebreak = |k: usize| match self.config.entry_tiebreak {
                EntryTiebreak::Seeded(seed) => tiebreak_hash(seed, t, self.config.ticker[k]),
                EntryTiebreak::TickerOrder => k as u64,
            };
            ranked.extend(entries.iter().map(|&k| (score(k), tiebreak(k), k)));
        }
        ranked.sort_by(|a, b| {
            let by_score = match (a.0, b.0) {
                (Some(x), Some(y)) => y.total_cmp(&x),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            };
            by_score.then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2))
        });
        let keep_count = free.map_or(ranked.len(), |f| f.min(ranked.len()));
        if keep_count < ranked.len() {
            // A left-out ticker was flat with nothing waiting: every order it
            // has in the book is from this slot.
            self.scratch.picked.reset(n);
            for &(_, _, k) in &ranked[keep_count..] {
                self.scratch.picked.insert(k);
                self.pending_counts[k] = 0;
            }
            let mut gone = std::mem::take(&mut self.scratch.gone);
            gone.clear();
            let out = &self.scratch.picked;
            self.book.retain(|p| {
                let left = out.contains(p.order.ticker.0);
                if left {
                    gone.push(*p);
                }
                !left
            });
            for p in &gone {
                self.result
                    .unfilled
                    .push(unfilled(p, t, UnfilledReason::MaxPositions));
            }
            self.scratch.gone = gone;
        }
        if keep_count > 1 {
            // Kept entries' orders move to the end of the book, in rank order
            // (stable within a ticker); the rest keep their order.
            self.scratch.picked.reset(n);
            if self.scratch.rank_of.len() < n {
                self.scratch.rank_of.resize(n, usize::MAX);
            }
            for (r, &(_, _, k)) in ranked[..keep_count].iter().enumerate() {
                self.scratch.picked.insert(k);
                self.scratch.rank_of[k] = r;
            }
            let mut moved = std::mem::take(&mut self.scratch.entry_orders);
            moved.clear();
            let kept = &self.scratch.picked;
            self.book.retain(|p| {
                let is_kept = kept.contains(p.order.ticker.0);
                if is_kept {
                    moved.push(*p);
                }
                !is_kept
            });
            let rank_of = &self.scratch.rank_of;
            moved.sort_by_key(|p| rank_of[p.order.ticker.0]);
            self.book.extend_from_slice(&moved);
            self.scratch.entry_orders = moved;
        }
        self.scratch.ranked = ranked;
    }

    /// Applies the rules' actions, in order, then entry ordering and the position cap.
    fn apply(&mut self, t: i64, actions: &mut Vec<Action>) {
        let mut spawned: Vec<Spawn> = Vec::new();
        // Tickers whose first order on this slot was an entry.
        let mut entries = std::mem::take(&mut self.scratch.entries);
        let mut priority = std::mem::take(&mut self.scratch.priority);
        entries.clear();
        priority.clear();
        self.scratch.entry_set.reset(self.data.len());
        for action in actions.drain(..) {
            match action {
                Action::Submit { id, order } => {
                    let k = order.ticker.0;
                    if !self.scratch.entry_set.contains(k) && self.is_entry(k) {
                        self.scratch.entry_set.insert(k);
                        entries.push(k);
                    }
                    self.book(t, id, order, None, None);
                }
                Action::SubmitBracket { id, order, legs } => {
                    let k = order.ticker.0;
                    if !self.scratch.entry_set.contains(k) && self.is_entry(k) {
                        self.scratch.entry_set.insert(k);
                        entries.push(k);
                    }
                    self.book(t, id, order, Some(*legs), None);
                }
                Action::Priority(ticker, score) => {
                    priority.push((ticker.0, score));
                }
                Action::Cancel(id) => {
                    if let Some(i) = self.book.iter().position(|p| p.id == id) {
                        let p = self.book.remove(i);
                        self.pending_counts[p.order.ticker.0] -= 1;
                        self.leave(&p, t, Some(UnfilledReason::Cancelled), &mut spawned);
                    }
                }
                Action::CancelAll(ticker) => {
                    if self.pending_counts[ticker.0] == 0 {
                        continue;
                    }
                    // In place, both sides in book order (as a partition).
                    let mut gone = std::mem::take(&mut self.scratch.gone);
                    gone.clear();
                    self.book.retain(|p| {
                        let out = p.order.ticker == ticker;
                        if out {
                            gone.push(*p);
                        }
                        !out
                    });
                    self.pending_counts[ticker.0] = 0;
                    for p in &gone {
                        self.leave(p, t, Some(UnfilledReason::Cancelled), &mut spawned);
                    }
                    self.scratch.gone = gone;
                }
                Action::Modify(id, change) => {
                    let Some(i) = self.book.iter().position(|p| p.id == id) else {
                        continue;
                    };
                    let reference = self.last_close(self.book[i].order.ticker.0).unwrap_or(0.0);
                    if !self.book[i].modify(change, reference) {
                        self.result.events.push(Event::ModifyRejected {
                            timestamp: t,
                            order_id: id,
                        });
                    } else {
                        self.book_simple_market = false;
                    }
                }
            }
        }
        if !entries.is_empty() {
            self.cap_entries(t, &mut entries, &priority);
        }
        self.scratch.entries = entries;
        self.scratch.priority = priority;
        if !spawned.is_empty() {
            self.spawn(t, spawned);
        }
    }

    /// Records an order leaving the book. A bracket entry that filled
    /// something gets its exits for the filled quantity.
    fn leave(
        &mut self,
        p: &Pending,
        t: i64,
        reason: Option<UnfilledReason>,
        spawned: &mut Vec<Spawn>,
    ) {
        let reference = self.last_close(p.order.ticker.0).unwrap_or(0.0);
        self.leave_with(p, t, reason, reference, None, spawned);
    }

    fn leave_with(
        &mut self,
        p: &Pending,
        t: i64,
        reason: Option<UnfilledReason>,
        reference: f64,
        entry_bar_at_open: Option<bool>,
        spawned: &mut Vec<Spawn>,
    ) {
        if let Some(reason) = reason {
            self.result.unfilled.push(unfilled(p, t, reason));
        }
        if p.has_legs() && p.filled > DUST {
            spawned.push(Spawn {
                entry: *p,
                quantity: p.filled,
                reference,
                entry_bar_at_open,
            });
        }
    }

    /// Books bracket exits (marked `reduce_only`) and returns those eligible
    /// for evaluation on the entry bar.
    fn spawn(&mut self, t: i64, spawned: Vec<Spawn>) -> Vec<EntryBarExit> {
        let mut entry_exits = Vec::new();
        for item in spawned {
            if !item.entry.has_legs() {
                continue;
            }
            let legs = self.legs_pool[item.entry.legs_idx as usize];
            let side = match item.entry.order.side {
                Side::Buy => Side::Sell,
                Side::Sell => Side::Buy,
            };
            // Stop loss first: it wins if both exits hit one bar.
            for (is_stop_loss, kind) in [(true, legs.stop_loss), (false, legs.take_profit)] {
                let Some(kind) = kind else { continue };
                let id = self.next_id;
                self.next_id += 1;
                let exit = Order::new(item.entry.order.ticker, side, kind, item.quantity)
                    .with_reduce_only(true);
                self.book(t, id, exit, None, Some(item.entry.id));
                // Trailing exits start from the entry's fill price.
                if let Some(p) = self.book.last_mut()
                    && p.id == id
                {
                    *p = Pending::new(id, exit, item.reference, NO_LEGS, Some(item.entry.id));
                    if let Some(at_open) = item.entry_bar_at_open {
                        entry_exits.push(EntryBarExit {
                            id,
                            fill_price: item.reference,
                            is_stop_loss,
                            at_open,
                        });
                    }
                }
            }
        }
        entry_exits
    }

    /// Finer bars covering slot `t` for ticker `k`, if complete (non-empty
    /// and reaching both high and low of the coarse bar within tolerance).
    fn intrabar_bars(&self, k: usize, t: i64) -> Option<&[(i64, Bar)]> {
        self.config.intrabar?;
        let bar = self.current(k)?;
        let subs = self.intrabar.get(k)?;
        let lo = subs.partition_point(|(slot, _)| *slot < t);
        let hi = subs.partition_point(|(slot, _)| *slot <= t);
        let slice = subs.get(lo..hi)?;
        if slice.is_empty() {
            return None;
        }
        let sub_low = slice
            .iter()
            .map(|(_, b)| b.low())
            .fold(f64::INFINITY, f64::min);
        let sub_high = slice
            .iter()
            .map(|(_, b)| b.high())
            .fold(f64::NEG_INFINITY, f64::max);
        let low_ok = sub_low <= bar.low() + INTRABAR_TOLERANCE * bar.low().abs();
        let high_ok = sub_high >= bar.high() - INTRABAR_TOLERANCE * bar.high().abs();
        (low_ok && high_ok).then_some(slice)
    }

    /// Local trading date of ticker `k` at slot `t`, for `Day` orders.
    fn day_of(&self, k: usize, t: i64) -> i64 {
        match self.config.interval {
            Interval::D1 | Interval::W1 => t.div_euclid(DAY),
            _ => (t + self.config.session_offset[k]).div_euclid(DAY),
        }
    }

    /// Tries every open order of the tickers that have a bar at `t`.
    /// When [`Config::with_intrabar`] is active and finer bars resolve a
    /// ticker's bar, walks those finer bars in chronological order.
    fn fill(&mut self, t: i64) {
        if self.book.is_empty() {
            return;
        }
        if self.book_simple_market
            && self.aligned
            && !self.any_delisted
            && self.all_base_fx
            && !self.has_margin
            && !self.has_derivatives
            && self.config.intrabar.is_none()
            && self.config.volume_limit.is_none()
            && !self.config.fit_to_cash
        {
            self.fill_market_fast(t);
            return;
        }
        if self.config.intrabar.is_some() {
            let n = self.data.len();
            let mut resolved = vec![false; n];
            let mut last_ts = vec![i64::MIN; n];
            let mut sub_events: Vec<(i64, usize, Bar)> = Vec::new();
            let mut any_resolved = false;
            let mut any_unresolved = false;
            for k in 0..n {
                if self.pending_counts[k] == 0 || self.current(k).is_none() {
                    continue;
                }
                if let Some(subs) = self.intrabar_bars(k, t) {
                    resolved[k] = true;
                    any_resolved = true;
                    for &(_, b) in subs {
                        let ts = b.timestamp();
                        last_ts[k] = last_ts[k].max(ts);
                        sub_events.push((ts, k, b));
                    }
                } else {
                    any_unresolved = true;
                }
            }
            if any_resolved {
                sub_events.sort_by_key(|&(ts, k, _)| (ts, k));
                let mut bars = std::mem::take(&mut self.scratch.bars);
                bars.resize(n, None);
                let mut i = 0;
                while i < sub_events.len() && !self.book.is_empty() {
                    let ts = sub_events[i].0;
                    bars.fill(None);
                    while i < sub_events.len() && sub_events[i].0 == ts {
                        let (_, k, b) = sub_events[i];
                        bars[k] = Some(b);
                        i += 1;
                    }
                    self.fill_pass(t, BarsSource::Slice(&bars), |k| ts == last_ts[k]);
                }
                if any_unresolved && !self.book.is_empty() {
                    for (k, slot) in bars.iter_mut().enumerate() {
                        *slot = if !resolved[k] {
                            self.current(k).copied()
                        } else {
                            None
                        };
                    }
                    self.fill_pass(t, BarsSource::Slice(&bars), |_| true);
                }
                self.scratch.bars = bars;
                return;
            }
        }
        self.fill_pass(t, BarsSource::Current, |_| true);
    }

    /// Dedicated fast path for plain cash-account market orders on aligned
    /// base-currency data (no margin, derivatives, volume limit, fit-to-cash,
    /// brackets, OCO, or intrabar). Preserves exact 2-class causal ordering
    /// (reducing sells first, then buys/non-reducing sells, submission order
    /// within each class) with zero `hits`/`done`/`expired`/`spawned` overhead.
    fn fill_market_fast(&mut self, t: i64) {
        let mut book = std::mem::take(&mut self.book);
        self.book_simple_market = true;
        let len = book.len();
        if len == 0 {
            self.book = book;
            return;
        }
        let mut class0 = std::mem::take(&mut self.scratch.class0);
        let mut class1 = std::mem::take(&mut self.scratch.class1);
        class0.clear();
        class1.clear();
        let mut all_class0 = true;
        let mut all_class1 = true;
        for (i, p) in book.iter().enumerate() {
            let reduces = p.order.side == Side::Sell
                && self.portfolio.position(p.order.ticker).quantity() > DUST;
            if reduces {
                all_class1 = false;
                class0.push(i as u32);
            } else {
                all_class0 = false;
                class1.push(i as u32);
            }
        }
        let n = self.data.len();
        let s = self.slot_idx;
        let use_slot_opens = !self.slot_opens.is_empty();
        let open_base = s * n;

        #[inline(always)]
        fn track_spot_cash(
            run: &mut Run<'_>,
            k: usize,
            held: f64,
            is_buy: bool,
            qty: f64,
            price: f64,
            fee: f64,
            t: i64,
        ) {
            if is_buy {
                // Cash account cannot be short: a buy is always opening/adding.
                if qty <= DUST {
                    return;
                }
                if let Some((i, entered, _)) = &mut run.open_trade[k] {
                    let trade = &mut run.result.trades[*i];
                    trade.entry_price = if *entered == 0.0 {
                        price
                    } else {
                        (trade.entry_price * *entered + price * qty) / (*entered + qty)
                    };
                    *entered += qty;
                    trade.pnl -= qty * price + fee;
                    trade.fees += fee;
                    trade.cost += qty * price;
                    trade.quantity = trade.quantity.max(held + qty);
                } else {
                    let i = run.result.trades.len();
                    let notional = qty * price;
                    run.result.trades.push(Trade {
                        ticker: TickerId(k),
                        direction: Direction::Long,
                        entry_time: t,
                        exit_time: None,
                        quantity: held + qty,
                        entry_price: price,
                        exit_price: None,
                        pnl: -notional - fee,
                        fees: fee,
                        cost: notional,
                    });
                    run.open_trade[k] = Some((i, qty, 0.0));
                }
            } else if let Some((i, _, exited)) = &mut run.open_trade[k] {
                // Cash account sell (validated `qty <= held + DUST`): always closing.
                let closing = qty.min(held);
                if closing > 0.0 {
                    let i = *i;
                    let trade = &mut run.result.trades[i];
                    let opening = qty - closing;
                    let part_fee = if opening == 0.0 {
                        fee
                    } else {
                        fee * closing / qty
                    };
                    trade.exit_price = Some(if *exited == 0.0 {
                        price
                    } else {
                        (trade.exit_price.unwrap_or(0.0) * *exited + price * closing)
                            / (*exited + closing)
                    });
                    *exited += closing;
                    trade.pnl += closing * price - part_fee;
                    trade.fees += part_fee;
                    if held - closing < DUST {
                        trade.exit_time = Some(t);
                        run.open_trade[k] = None;
                    }
                }
            }
        }

        #[inline(always)]
        fn exec_one(
            run: &mut Run<'_>,
            p: &Pending,
            t: i64,
            s: usize,
            use_slot_opens: bool,
            open_base: usize,
        ) {
            let order = p.order;
            let k = order.ticker.0;
            run.pending_counts[k] -= 1;
            let raw = if use_slot_opens {
                run.slot_opens[open_base + k]
            } else {
                run.data[k][s].open()
            };
            let c = run.config;
            let is_buy = order.side == Side::Buy;
            let price = c.slipped(k, order.side, raw);
            let qty = order.quantity;
            let notional = price * qty;
            let fee = c.fee.on(notional, qty);
            let held = run.portfolio.position(order.ticker).quantity();
            if !is_buy {
                if qty > held.max(0.0) + DUST {
                    run.result
                        .unfilled
                        .push(unfilled(p, t, UnfilledReason::InsufficientPosition));
                    return;
                }
            } else if notional + fee > run.portfolio.cash() + DUST {
                run.result
                    .unfilled
                    .push(unfilled(p, t, UnfilledReason::InsufficientFunds));
                return;
            }
            let delta = if is_buy { qty } else { -qty };
            track_spot_cash(run, k, held, is_buy, qty, price, fee, t);
            let now_held = run
                .portfolio
                .apply_spot_cash_fill(k, delta, qty, price, fee);
            if now_held {
                run.held_bits[k >> 6] |= 1u64 << (k & 63);
            } else {
                run.held_bits[k >> 6] &= !(1u64 << (k & 63));
            }
            run.result.fills.push(Fill {
                order_id: p.id,
                ticker: order.ticker,
                side: order.side,
                quantity: qty,
                price,
                fx: 1.0,
                fee,
                timestamp: t,
            });
        }

        #[cfg(target_arch = "x86_64")]
        #[inline(always)]
        fn prefetch_order(run: &Run<'_>, p: &Pending) {
            let nk = p.order.ticker.0;
            unsafe {
                use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
                let pos = run.portfolio.position(TickerId(nk));
                _mm_prefetch(
                    (pos as *const crate::portfolio::Position).cast::<i8>(),
                    _MM_HINT_T0,
                );
                if let Some((ti, _, _)) = run.open_trade[nk] {
                    let tr = &run.result.trades[ti];
                    _mm_prefetch((tr as *const Trade).cast::<i8>(), _MM_HINT_T0);
                }
            }
        }

        if all_class0 || all_class1 {
            for (i, p) in book.iter().enumerate() {
                #[cfg(target_arch = "x86_64")]
                if let Some(next_p) = book.get(i + 2) {
                    prefetch_order(self, next_p);
                }
                exec_one(self, p, t, s, use_slot_opens, open_base);
            }
        } else {
            for (j, &idx) in class0.iter().enumerate() {
                #[cfg(target_arch = "x86_64")]
                if let Some(&nidx) = class0.get(j + 2) {
                    prefetch_order(self, &book[nidx as usize]);
                }
                exec_one(self, &book[idx as usize], t, s, use_slot_opens, open_base);
            }
            for (j, &idx) in class1.iter().enumerate() {
                #[cfg(target_arch = "x86_64")]
                if let Some(&nidx) = class1.get(j + 2) {
                    prefetch_order(self, &book[nidx as usize]);
                }
                exec_one(self, &book[idx as usize], t, s, use_slot_opens, open_base);
            }
        }
        book.clear();
        self.book = book;
        self.scratch.class0 = class0;
        self.scratch.class1 = class1;
    }

    /// Reads ticker `k`'s bar from `bars` without allocating a full-market vector.
    #[inline]
    fn bar_from(&self, bars: &BarsSource<'_>, k: usize) -> Option<Bar> {
        match bars {
            BarsSource::Current => self.current(k).copied(),
            BarsSource::Slice(slice) => slice.get(k).copied().flatten(),
        }
    }

    /// Runs one fill pass against `bars`, followed by an entry-bar pass for
    /// any newly spawned bracket exits.
    fn fill_pass(
        &mut self,
        t: i64,
        bars: BarsSource<'_>,
        expire_immediate: impl Fn(usize) -> bool,
    ) {
        let config = self.config;
        // Buffers kept between slots: no allocation per slot.
        let mut hits = std::mem::take(&mut self.scratch.hits);
        let mut hits_tmp = std::mem::take(&mut self.scratch.hits_tmp);
        let mut expired = std::mem::take(&mut self.scratch.expired);
        let mut done = std::mem::take(&mut self.scratch.done);
        hits.clear();
        expired.clear();
        done.clear();
        let mut sorted = true;
        let mut last_class = 0u8;
        let fast_aligned =
            matches!(bars, BarsSource::Current) && self.aligned && !self.any_delisted;
        let n = self.data.len();
        let open_row: &[f64] = if fast_aligned && !self.slot_opens.is_empty() {
            &self.slot_opens[self.slot_idx * n..(self.slot_idx + 1) * n]
        } else {
            &[]
        };
        for (i, p) in self.book.iter_mut().enumerate() {
            let k = p.order.ticker.0;
            let side = p.order.side;
            let attempt = if fast_aligned
                && matches!(p.order.kind, crate::backtest::order::OrderKind::Market)
                && matches!(
                    p.order.time_in_force,
                    TimeInForce::GTC | TimeInForce::IOC | TimeInForce::FOK | TimeInForce::AON
                ) {
                let open = if !open_row.is_empty() {
                    open_row[k]
                } else {
                    self.data[k][self.slot_idx].open()
                };
                Attempt::Fill {
                    price: open,
                    slip: true,
                    at_open: true,
                }
            } else {
                let bar = match &bars {
                    BarsSource::Current => {
                        if fast_aligned {
                            self.data.get(k).and_then(|d| d.get(self.slot_idx)).copied()
                        } else if *self.active.get(k).unwrap_or(&false) {
                            self.data[k].get(self.cursors[k].wrapping_sub(1)).copied()
                        } else {
                            None
                        }
                    }
                    BarsSource::Slice(slice) => slice.get(k).copied().flatten(),
                };
                let Some(bar) = bar else {
                    continue;
                };
                let day = || match config.interval {
                    Interval::D1 | Interval::W1 => t.div_euclid(DAY),
                    _ => (t + config.session_offset[k]).div_euclid(DAY),
                };
                p.attempt(
                    &bar,
                    t,
                    day,
                    config.limit_penetration,
                    expire_immediate(k),
                    |raw| config.slipped(k, side, raw),
                )
            };
            match attempt {
                Attempt::Fill {
                    price,
                    slip,
                    at_open,
                } => {
                    let held = self.portfolio.position(p.order.ticker).quantity();
                    let reduces = match side {
                        Side::Buy => held < -DUST,
                        Side::Sell => held > DUST,
                    };
                    // 4-class deterministic causal fill ordering:
                    // 0: at_open && reduces_position
                    // 1: at_open && !reduces_position
                    // 2: !at_open && !reduces_position
                    // 3: !at_open && reduces_position
                    let class: u8 = match (at_open, reduces) {
                        (true, true) => 0,
                        (true, false) => 1,
                        (false, false) => 2,
                        (false, true) => 3,
                    };
                    if class < last_class {
                        sorted = false;
                    }
                    last_class = class;
                    hits.push((i, price, slip, at_open, class));
                }
                Attempt::Wait => {}
                Attempt::Expire => expired.push(i),
            }
        }
        // Stable O(k) 4-bucket counting reorder when classes are out of order.
        if !sorted {
            let mut counts = [0usize; 4];
            for &(_, _, _, _, c) in &hits {
                counts[c as usize] += 1;
            }
            let mut offsets = [0usize; 4];
            offsets[1] = counts[0];
            offsets[2] = offsets[1] + counts[1];
            offsets[3] = offsets[2] + counts[2];
            hits_tmp.resize(hits.len(), (0, 0.0, false, false, 0));
            for &item in &hits {
                let c = item.4 as usize;
                hits_tmp[offsets[c]] = item;
                offsets[c] += 1;
            }
            std::mem::swap(&mut hits, &mut hits_tmp);
        }

        // Orders leaving the book, by book index. Few brackets per slot: a Vec.
        let book_len = self.book.len();
        done.resize(book_len, false);
        let mut done_count = 0usize;
        let mut spawned: Vec<Spawn> = Vec::new();
        let mut filled_groups: Vec<OrderId> = Vec::new();
        for &i in &expired {
            let p = self.book[i];
            done[i] = true;
            done_count += 1;
            self.leave(&p, t, Some(UnfilledReason::Expired), &mut spawned);
        }
        for &(i, raw, slip, at_open, _) in &hits {
            let id = self.book[i].id;
            let order = self.book[i].order;
            let oco = self.book[i].oco();
            let liquidation = self.book[i].liquidation;
            let has_legs = self.book[i].has_legs();
            if !filled_groups.is_empty() && oco.is_some_and(|g| filled_groups.contains(&g)) {
                continue; // its bracket sibling filled first: cancelled below
            }
            let k = order.ticker.0;
            let remaining = self.book[i].remaining();
            let (target_qty, clamped_reduce_only) = if order.reduce_only {
                let held = self.portfolio.position(order.ticker).quantity();
                let reduces = match order.side {
                    Side::Buy => held < -DUST,
                    Side::Sell => held > DUST,
                };
                if !reduces {
                    let p = self.book[i];
                    done[i] = true;
                    done_count += 1;
                    self.leave(&p, t, Some(UnfilledReason::ReduceOnly), &mut spawned);
                    continue;
                }
                let max_reduce = held.abs();
                let clamped = remaining > max_reduce + DUST;
                (remaining.min(max_reduce), clamped)
            } else {
                (remaining, false)
            };
            let quantity = match self.config.volume_limit {
                None => target_qty,
                Some(f) => {
                    let Some(bar) = self.bar_from(&bars, k) else {
                        continue;
                    };
                    target_qty.min(f * bar.volume() as f64)
                }
            };
            let complete_target = quantity >= target_qty - DUST;
            let complete_order = quantity >= remaining - DUST;
            let tif = order.time_in_force;
            let immediate = matches!(tif, TimeInForce::IOC | TimeInForce::FOK);
            if quantity <= DUST || (!complete_target && tif == TimeInForce::FOK) {
                if immediate && expire_immediate(k) {
                    let p = self.book[i];
                    done[i] = true;
                    done_count += 1;
                    self.leave(&p, t, Some(UnfilledReason::Expired), &mut spawned);
                }
                continue;
            }
            if !complete_target && tif == TimeInForce::AON {
                continue;
            }
            match self.execute(id, order, liquidation, quantity, raw, slip, t) {
                Ok((fill, short)) => {
                    self.book[i].record_fill(fill.quantity);
                    if let Some(group) = oco {
                        filled_groups.push(group);
                    }
                    if let Some(reason) = short {
                        // Fitted to the cash: the rest cannot fill.
                        let p_after = self.book[i];
                        done[i] = true;
                        done_count += 1;
                        self.leave_with(
                            &p_after,
                            t,
                            Some(reason),
                            fill.price,
                            Some(at_open),
                            &mut spawned,
                        );
                    } else if complete_order {
                        done[i] = true;
                        done_count += 1;
                        if has_legs {
                            let p_after = self.book[i];
                            spawned.push(Spawn {
                                entry: p_after,
                                quantity: p_after.filled,
                                reference: fill.price,
                                entry_bar_at_open: Some(at_open),
                            });
                        }
                    } else if clamped_reduce_only && complete_target {
                        // Reduce-only order flattened the live position; drop remainder.
                        let p_after = self.book[i];
                        done[i] = true;
                        done_count += 1;
                        self.leave(&p_after, t, Some(UnfilledReason::ReduceOnly), &mut spawned);
                    } else if tif == TimeInForce::IOC && expire_immediate(k) {
                        let p_after = self.book[i];
                        done[i] = true;
                        done_count += 1;
                        self.leave_with(
                            &p_after,
                            t,
                            Some(UnfilledReason::Expired),
                            fill.price,
                            Some(at_open),
                            &mut spawned,
                        );
                    }
                    self.result.fills.push(fill);
                }
                Err(reason) => {
                    let p = self.book[i];
                    done[i] = true;
                    done_count += 1;
                    self.leave(&p, t, Some(reason), &mut spawned);
                }
            }
        }

        // Cancel the other exits of every bracket that just exited.
        if !filled_groups.is_empty() {
            for (i, p) in self.book.iter().enumerate() {
                if !done[i] && p.oco().is_some_and(|g| filled_groups.contains(&g)) {
                    done[i] = true;
                    done_count += 1;
                    self.result
                        .unfilled
                        .push(unfilled(p, t, UnfilledReason::BracketSibling));
                }
            }
        }
        if done_count == book_len {
            for p in self.book.drain(..) {
                self.pending_counts[p.order.ticker.0] -= 1;
            }
            self.book_simple_market = true;
        } else if done_count > 0 {
            let mut index = 0;
            let pending_counts = &mut self.pending_counts;
            self.book.retain(|p| {
                let keep = !done[index];
                index += 1;
                if !keep {
                    pending_counts[p.order.ticker.0] -= 1;
                }
                keep
            });
        }
        self.scratch.hits = hits;
        self.scratch.hits_tmp = hits_tmp;
        self.scratch.expired = expired;
        self.scratch.done = done;
        if !spawned.is_empty() {
            let entry_exits = self.spawn(t, spawned);
            if !entry_exits.is_empty() {
                self.fill_entry_bar_exits(t, &bars, entry_exits);
            }
        }
    }

    /// Second pass on bar `t` for bracket exits newly spawned during `fill_pass`.
    /// Stop-loss runs for every entry type; take-profit runs only when the entry
    /// filled at the open. Treated as class 3 (intrabar reducing) and `reduce_only`.
    fn fill_entry_bar_exits(
        &mut self,
        t: i64,
        bars: &BarsSource<'_>,
        entry_exits: Vec<EntryBarExit>,
    ) {
        let mut filled_groups: Vec<OrderId> = Vec::new();
        let mut done_ids: Vec<OrderId> = Vec::new();
        for ex in entry_exits {
            if !ex.is_stop_loss && !ex.at_open {
                continue;
            }
            let Some(i) = self.book.iter().position(|p| p.id == ex.id) else {
                continue;
            };
            if self.book[i]
                .oco()
                .is_some_and(|g| filled_groups.contains(&g))
            {
                continue;
            }
            let k = self.book[i].order.ticker.0;
            let Some(bar) = self.bar_from(bars, k) else {
                continue;
            };
            let side = self.book[i].order.side;
            let synth = if ex.at_open {
                bar.with_ohl(
                    ex.fill_price,
                    bar.high().max(ex.fill_price),
                    bar.low().min(ex.fill_price),
                )
            } else if side == Side::Buy {
                bar.with_ohl(
                    ex.fill_price,
                    bar.high().max(ex.fill_price),
                    ex.fill_price.min(bar.close()),
                )
            } else {
                bar.with_ohl(
                    ex.fill_price,
                    ex.fill_price.max(bar.close()),
                    bar.low().min(ex.fill_price),
                )
            };
            let day = self.day_of(k, t);
            let config = self.config;
            let attempt = self.book[i].attempt(
                &synth,
                t,
                || day,
                config.limit_penetration,
                false,
                |raw| config.slipped(k, side, raw),
            );
            let Attempt::Fill {
                price: raw, slip, ..
            } = attempt
            else {
                continue;
            };
            let p = self.book[i];
            let remaining = p.remaining();
            let held = self.portfolio.position(p.order.ticker).quantity();
            let reduces = match p.order.side {
                Side::Buy => held < -DUST,
                Side::Sell => held > DUST,
            };
            if !reduces {
                done_ids.push(ex.id);
                self.result
                    .unfilled
                    .push(unfilled(&p, t, UnfilledReason::ReduceOnly));
                continue;
            }
            let max_reduce = held.abs();
            let clamped = remaining > max_reduce + DUST;
            let target_qty = remaining.min(max_reduce);
            let capacity = config
                .volume_limit
                .map_or(f64::INFINITY, |f| f * bar.volume() as f64);
            let quantity = target_qty.min(capacity);
            if quantity <= DUST {
                continue;
            }
            let complete_target = quantity >= target_qty - DUST;
            let complete_order = quantity >= remaining - DUST;
            match self.execute(p.id, p.order, p.liquidation, quantity, raw, slip, t) {
                Ok((fill, short)) => {
                    self.book[i].record_fill(fill.quantity);
                    if let Some(group) = p.oco() {
                        filled_groups.push(group);
                    }
                    let p_after = self.book[i];
                    if let Some(reason) = short {
                        done_ids.push(ex.id);
                        self.result.unfilled.push(unfilled(&p_after, t, reason));
                    } else if complete_order {
                        done_ids.push(ex.id);
                    } else if clamped && complete_target {
                        done_ids.push(ex.id);
                        self.result.unfilled.push(unfilled(
                            &p_after,
                            t,
                            UnfilledReason::ReduceOnly,
                        ));
                    }
                    self.result.fills.push(fill);
                }
                Err(reason) => {
                    done_ids.push(ex.id);
                    self.result.unfilled.push(unfilled(&p, t, reason));
                }
            }
        }
        if !filled_groups.is_empty() {
            for p in &self.book {
                if !done_ids.contains(&p.id) && p.oco().is_some_and(|g| filled_groups.contains(&g))
                {
                    done_ids.push(p.id);
                    self.result
                        .unfilled
                        .push(unfilled(p, t, UnfilledReason::BracketSibling));
                }
            }
        }
        if !done_ids.is_empty() {
            let pending_counts = &mut self.pending_counts;
            self.book.retain(|p| {
                let keep = !done_ids.contains(&p.id);
                if !keep {
                    pending_counts[p.order.ticker.0] -= 1;
                }
                keep
            });
        }
    }

    /// Fills `quantity` of an order at `raw` (before slippage), if cash,
    /// margin and position allow. With fit-to-cash, fills the largest
    /// quantity they allow instead; the second value is then the reason
    /// the rest cannot fill.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn execute(
        &mut self,
        id: OrderId,
        order: Order,
        liquidation: bool,
        quantity: f64,
        raw: f64,
        slip: bool,
        t: i64,
    ) -> Result<(Fill, Option<UnfilledReason>), UnfilledReason> {
        let k = order.ticker.0;
        let c = self.config;
        let fx = self.fx(k, true).ok_or(UnfilledReason::NoFxRate)?;
        let price = if slip {
            c.slipped(k, order.side, raw)
        } else {
            raw
        };
        let (quantity, short, notional, base_fee) =
            match self.allowed_with_cost(order, quantity, price, fx) {
                Ok((notional, fee)) => (quantity, None, notional, fee),
                Err(reason) if c.fit_to_cash => {
                    let fitted = self.fit(order, quantity, price, fx);
                    if fitted <= DUST {
                        return Err(reason);
                    }
                    let notional = price * fitted * c.instrument[k].multiplier() * fx;
                    let fee = self.fee(k, notional, fitted);
                    (fitted, Some(reason), notional, fee)
                }
                Err(reason) => return Err(reason),
            };
        let penalty = if liquidation {
            notional * c.liquidation.penalty
        } else {
            0.0
        };
        let fee = base_fee + penalty;
        let delta = match order.side {
            Side::Buy => quantity,
            Side::Sell => -quantity,
        };
        let pos_before = *self.portfolio.position(order.ticker);
        let held = pos_before.quantity();
        let was_spot_short = pos_before.is_short() && !pos_before.is_derivative();
        self.track(k, held, delta, price, fx, fee, t);
        let terms = margin::terms(c, k, notional);
        let effect =
            self.portfolio
                .apply_fill(order.ticker, order.side, quantity, price, fx, fee, terms);
        self.sync_position_flags(k, was_spot_short);
        if liquidation {
            self.liquidated(k, quantity, price, penalty, effect, fee, t);
        }
        let fill = Fill {
            order_id: id,
            ticker: order.ticker,
            side: order.side,
            quantity,
            price,
            fx,
            fee,
            timestamp: t,
        };
        Ok((fill, short))
    }

    /// Fee on a trade of `quantity` units and `notional` (base currency) in
    /// ticker `k`, FX fee included.
    fn fee(&self, k: usize, notional: f64, quantity: f64) -> f64 {
        let fx_fee = if self.fx_source[k].is_some() {
            notional * self.config.fx_fee
        } else {
            0.0
        };
        self.config.fee.on(notional, quantity) + fx_fee
    }

    /// Whether cash, margin and position allow trading `quantity` at
    /// `price` (instrument currency) and `fx`.
    ///
    /// Shares in a cash account are paid from the cash not needed as
    /// margin, and cannot be sold short. Any other trade that adds to the
    /// initial requirement (or posts isolated margin) needs the cross
    /// pool's equity after it to cover its initial requirement. Trades
    /// that cut exposure are always allowed.
    /// Like [`allowed`](Self::allowed), returning `(notional, fee)` so the
    /// caller does not recompute them.
    #[inline]
    fn allowed_with_cost(
        &self,
        order: Order,
        quantity: f64,
        price: f64,
        fx: f64,
    ) -> Result<(f64, f64), UnfilledReason> {
        let c = self.config;
        let k = order.ticker.0;
        let inst = &c.instrument[k];
        let notional = price * quantity * inst.multiplier() * fx;
        let fee = self.fee(k, notional, quantity);
        let held = self.portfolio.position(order.ticker).quantity();
        let cash_shares = c.margin.is_none() && !inst.is_derivative();
        if cash_shares && order.side == Side::Sell && quantity > held.max(0.0) + DUST {
            return Err(UnfilledReason::InsufficientPosition);
        }
        if !self.has_margin {
            // Cash only: the fast path.
            return if order.side == Side::Buy && notional + fee > self.portfolio.cash() + DUST {
                Err(UnfilledReason::InsufficientFunds)
            } else {
                Ok((notional, fee))
            };
        }
        let delta = match order.side {
            Side::Buy => quantity,
            Side::Sell => -quantity,
        };
        let terms = margin::terms(c, k, notional);
        let (pos, cash) = self
            .portfolio
            .after_fill(order.ticker, delta, price, fx, fee, terms);
        let before = margin::cross(c, &self.portfolio);
        let after = margin::cross_with(c, &self.portfolio, before, k, &pos, cash);
        if cash_shares {
            return if order.side == Side::Buy
                && (cash < -DUST || after.equity < after.initial - DUST)
            {
                Err(UnfilledReason::InsufficientFunds)
            } else {
                Ok((notional, fee))
            };
        }
        let posts = terms.isolated_rate.is_some() && (held + delta).abs() > held.abs() + DUST;
        if (after.initial > before.initial + DUST || posts) && after.equity < after.initial {
            Err(UnfilledReason::InsufficientMargin)
        } else {
            Ok((notional, fee))
        }
    }

    #[inline]
    fn allowed(
        &self,
        order: Order,
        quantity: f64,
        price: f64,
        fx: f64,
    ) -> Result<(), UnfilledReason> {
        self.allowed_with_cost(order, quantity, price, fx)
            .map(|_| ())
    }

    /// Largest quantity up to `quantity` that [`allowed`](Self::allowed)
    /// accepts, rounded down to whole shares unless fractional.
    fn fit(&self, order: Order, quantity: f64, price: f64, fx: f64) -> f64 {
        let round = |q: f64| if self.config.fractional { q } else { q.floor() };
        let (mut lo, mut hi) = (0.0, quantity);
        for _ in 0..60 {
            let mid = (lo + hi) / 2.0;
            if self.allowed(order, mid, price, fx).is_ok() {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let fitted = round(lo);
        if self.allowed(order, fitted, price, fx).is_ok() {
            fitted
        } else {
            0.0
        }
    }

    /// Updates the round trips with a fill of `delta` shares (signed) on a
    /// position of `held` shares.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn track(&mut self, k: usize, held: f64, delta: f64, price: f64, fx: f64, fee: f64, t: i64) {
        let quantity = delta.abs();
        let closing = if held != 0.0 && held.signum() != delta.signum() {
            quantity.min(held.abs())
        } else {
            0.0
        };
        let opening = quantity - closing;
        let multiplier = self.config.instrument[k].multiplier();
        let unit_value = price * multiplier * fx;
        let sign = -delta.signum();

        if closing > 0.0
            && let Some((i, _, exited)) = &mut self.open_trade[k]
        {
            let i = *i;
            let trade = &mut self.result.trades[i];
            let part_fee = if opening == 0.0 {
                fee
            } else {
                fee * closing / quantity
            };
            trade.exit_price = Some(if *exited == 0.0 {
                price
            } else {
                (trade.exit_price.unwrap_or(0.0) * *exited + price * closing) / (*exited + closing)
            });
            *exited += closing;
            trade.pnl += sign * closing * unit_value - part_fee;
            trade.fees += part_fee;
            if held.abs() - closing < DUST {
                trade.exit_time = Some(t);
                self.open_trade[k] = None;
            }
        }
        if opening > DUST {
            if self.open_trade[k].is_none() {
                self.result.trades.push(Trade {
                    ticker: TickerId(k),
                    direction: if delta > 0.0 {
                        Direction::Long
                    } else {
                        Direction::Short
                    },
                    entry_time: t,
                    exit_time: None,
                    quantity: 0.0,
                    entry_price: 0.0,
                    exit_price: None,
                    pnl: 0.0,
                    fees: 0.0,
                    cost: 0.0,
                });
                let i = self.result.trades.len() - 1;
                self.open_trade[k] = Some((i, 0.0, 0.0));
            }
            let (i, entered, _) = self.open_trade[k].as_mut().unwrap();
            let trade = &mut self.result.trades[*i];
            let part_fee = if closing == 0.0 {
                fee
            } else {
                fee * opening / quantity
            };
            trade.entry_price = if *entered == 0.0 {
                price
            } else {
                (trade.entry_price * *entered + price * opening) / (*entered + opening)
            };
            *entered += opening;
            trade.pnl += sign * opening * unit_value - part_fee;
            trade.fees += part_fee;
            trade.cost += opening * unit_value;
            trade.quantity = trade.quantity.max((held + delta).abs());
        }
    }

    /// Final result: open trades valued at their last price.
    fn finish(mut self) -> BacktestResult {
        for (k, open) in self.open_trade.iter().enumerate() {
            if let Some((i, _, _)) = *open {
                self.result.trades[i].pnl += self.portfolio.position(TickerId(k)).notional();
            }
        }
        self.result.open_orders = self.book.iter().map(|p| (p.id, p.order)).collect();
        self.result.portfolio = self.portfolio;
        self.result
    }
}

/// Record of an order leaving the book.
/// Pseudo-random rank of `ticker` among tied entries on slot `t`
/// (splitmix64 over the seed, the slot and the symbol's FNV-1a hash), so
/// no ticker is favoured by its name or its place in the config.
fn tiebreak_hash(seed: u64, t: i64, ticker: &str) -> u64 {
    fn mix(mut z: u64) -> u64 {
        z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    let name = ticker.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    mix(mix(mix(seed) ^ t as u64) ^ name)
}

fn unfilled(p: &Pending, t: i64, reason: UnfilledReason) -> Unfilled {
    Unfilled {
        order_id: p.id,
        order: p.order,
        filled: p.filled,
        timestamp: t,
        reason,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use time::OffsetDateTime;

    use super::*;
    use crate::backtest::config::{DateRange, Fee, FeeKind, Ticker};
    use crate::backtest::order::{Bracket, Modify, OrderKind, TimeInForce};
    use crate::data::{DataIssue, Interval, test_bar};
    use crate::rule::{Payable, Rule, State, Stop};

    const DAY: i64 = 86_400;

    /// Payable from a closure, no state.
    struct FnPay<F>(F);

    impl<F: Fn(&mut Ctx) -> ControlFlow<Stop>> Payable for FnPay<F> {
        type State = ();
        fn execute(&self, ctx: &mut Ctx, _: &mut ()) -> ControlFlow<Stop> {
            (self.0)(ctx)
        }
    }

    fn config(tickers: Vec<Ticker>) -> Config {
        let range = DateRange::new(
            OffsetDateTime::from_unix_timestamp(0).unwrap(),
            OffsetDateTime::from_unix_timestamp(1_000 * DAY).unwrap(),
        )
        .unwrap();
        Config::new(tickers, Fee(FeeKind::Constant(0.0)), range, Interval::D1)
    }

    /// Flat bar at `price` on day `day`.
    fn flat(day: i64, price: f64) -> Bar {
        test_bar(day * DAY, price, price, price, price)
    }

    fn engine<R: Payable>(cfg: Config, rule: R, data: Vec<(&str, Vec<Bar>)>) -> Engine<R> {
        let mut e = Engine::new(cfg, rule);
        for (t, bars) in data {
            e.add_data(t, bars).unwrap();
        }
        e
    }

    fn pass() -> ControlFlow<Stop> {
        ControlFlow::Continue(())
    }

    #[test]
    fn small_timestamp_mismatch_shares_one_slot() {
        let seen = RefCell::new(Vec::new());
        let rule = FnPay(|ctx: &mut Ctx| {
            seen.borrow_mut().push((ctx.ticker_name(), ctx.timestamp()));
            pass()
        });
        let e = engine(
            config(vec!["NVDA", "AAPL"]),
            rule,
            vec![
                ("NVDA", vec![test_bar(1_233_124, 1.0, 1.0, 1.0, 1.0)]),
                ("AAPL", vec![test_bar(1_233_123, 1.0, 1.0, 1.0, 1.0)]),
            ],
        );
        let result = e.run().unwrap();
        let slot = Interval::D1.slot(1_233_124);
        assert_eq!(*seen.borrow(), vec![("NVDA", slot), ("AAPL", slot)]);
        assert_eq!(result.equity_curve.len(), 1);
    }

    #[test]
    fn setup_errors() {
        let rule = || FnPay(|_: &mut Ctx| pass());
        let mut e = Engine::new(config(vec!["A"]), rule());
        assert_eq!(
            e.add_data("B", vec![flat(0, 1.0)]),
            Err(SetupError::UnknownTicker("B".into()))
        );
        assert_eq!(e.run(), Err(SetupError::MissingData("A")));
        e.add_data("A", vec![flat(0, 1.0), test_bar(DAY, 1.0, 1.0, 2.0, 1.0)])
            .unwrap();
        assert_eq!(
            e.run(),
            Err(SetupError::InvalidData {
                ticker: "A",
                timestamp: DAY,
                issue: DataIssue::HighBelowLow
            })
        );
        let e = Engine::new(config(vec!["A", "A"]), rule());
        assert_eq!(e.run(), Err(SetupError::DuplicateTicker("A")));
        let e = Engine::new(config(vec![]), rule());
        assert_eq!(e.run(), Err(SetupError::NoData));
    }

    #[test]
    fn tickers_run_only_on_their_own_bars() {
        // B lists late (day 2) and skips day 3.
        let seen = RefCell::new(Vec::new());
        let rule = FnPay(|ctx: &mut Ctx| {
            seen.borrow_mut()
                .push((ctx.ticker_name(), ctx.timestamp() / DAY, ctx.series().len()));
            pass()
        });
        let a = (0..5).map(|d| flat(d, 1.0)).collect();
        let b = vec![flat(2, 1.0), flat(4, 1.0)];
        engine(config(vec!["A", "B"]), rule, vec![("A", a), ("B", b)])
            .run()
            .unwrap();
        assert_eq!(
            *seen.borrow(),
            vec![
                ("A", 0, 1),
                ("A", 1, 2),
                ("A", 2, 3),
                ("B", 2, 1),
                ("A", 3, 4),
                ("A", 4, 5),
                ("B", 4, 2),
            ]
        );
    }

    #[test]
    fn state_is_per_ticker() {
        #[derive(Default)]
        struct Count(usize);
        impl State for Count {}
        struct Counter;
        impl Payable for Counter {
            type State = Count;
            fn execute(&self, ctx: &mut Ctx, state: &mut Count) -> ControlFlow<Stop> {
                state.0 += 1;
                assert_eq!(state.0, ctx.series().len(), "{}", ctx.ticker_name());
                pass()
            }
        }
        let a = (0..5).map(|d| flat(d, 1.0)).collect();
        let b = vec![flat(1, 1.0), flat(3, 1.0)];
        engine(config(vec!["A", "B"]), Counter, vec![("A", a), ("B", b)])
            .run()
            .unwrap();
    }

    #[test]
    fn market_order_fills_at_next_open() {
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.series().len() == 1 {
                ctx.buy(10.0);
            }
            pass()
        });
        let bars = vec![
            test_bar(0, 10.0, 10.0, 10.0, 10.0),
            test_bar(DAY, 11.0, 13.0, 11.0, 12.0),
        ];
        let r = engine(
            config(vec!["A"]).with_cash(1_000.0),
            rule,
            vec![("A", bars)],
        )
        .run()
        .unwrap();
        assert_eq!(r.fills.len(), 1);
        assert_eq!((r.fills[0].price, r.fills[0].timestamp), (11.0, DAY));
        // Day 1: 1000 - 110 cash + 10 shares at the 12 close.
        let equity: Vec<(i64, f64)> = r
            .equity_curve
            .iter()
            .map(|p| (p.timestamp, p.equity))
            .collect();
        assert_eq!(equity, vec![(0, 1_000.0), (DAY, 1_010.0)]);
    }

    #[test]
    fn fees_and_slippage() {
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.series().len() == 1 {
                ctx.buy(10.0);
            }
            pass()
        });
        let mut cfg = config(vec!["A"]).with_cash(1_000.0).with_slippage(0.01);
        cfg.fee = Fee(FeeKind::Percentage(0.001));
        let r = engine(cfg, rule, vec![("A", vec![flat(0, 10.0), flat(1, 10.0)])])
            .run()
            .unwrap();
        let f = r.fills[0];
        assert!((f.price - 10.1).abs() < 1e-9);
        assert!((f.fee - 0.101).abs() < 1e-9);
        assert!((r.portfolio.cash() - (1_000.0 - 101.0 - 0.101)).abs() < 1e-9);
    }

    #[test]
    fn slippage_in_pips() {
        let rule = FnPay(|ctx: &mut Ctx| {
            match ctx.series().len() {
                1 => {
                    ctx.buy(10.0);
                }
                2 => {
                    ctx.sell(10.0);
                }
                _ => {}
            }
            pass()
        });
        let cfg = config(vec!["A"])
            .with_slippage(0.01)
            .with_slippage_pips(3.0)
            .with_pip_size("A", 0.05);
        let bars = vec![flat(0, 10.0), flat(1, 10.0), flat(2, 10.0)];
        let r = engine(cfg, rule, vec![("A", bars)]).run().unwrap();
        // Buy: 10 * 1.01 + 3 * 0.05. Sell: 10 * 0.99 - 0.15.
        assert!((r.fills[0].price - 10.25).abs() < 1e-9);
        assert!((r.fills[1].price - 9.75).abs() < 1e-9);
    }

    #[test]
    fn pip_slippage_never_sells_below_one_pip() {
        let cfg = config(vec!["A"])
            .with_slippage_pips(100.0)
            .with_pip_size("A", 0.01);
        assert!((cfg.slipped(0, Side::Sell, 0.5) - 0.01).abs() < 1e-12);
        assert!((cfg.slipped(0, Side::Buy, 0.5) - 1.5).abs() < 1e-12);
    }

    #[test]
    fn insufficient_funds_and_position() {
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.series().len() == 1 {
                ctx.buy(2_000.0); // 20_000 > the default 10_000 cash
                ctx.sell(1.0);
            }
            pass()
        });
        let r = engine(
            config(vec!["A"]),
            rule,
            vec![("A", vec![flat(0, 10.0), flat(1, 10.0)])],
        )
        .run()
        .unwrap();
        let reasons: Vec<_> = r.unfilled.iter().map(|u| u.reason).collect();
        assert_eq!(
            reasons,
            vec![
                UnfilledReason::InsufficientFunds,
                UnfilledReason::InsufficientPosition
            ]
        );
        assert!(r.fills.is_empty());
    }

    #[test]
    fn sells_free_cash_for_buys_on_the_same_slot() {
        // Day 0: buy A with all cash. Day 1: sell A, buy B. Both fill day 2.
        let rule = FnPay(|ctx: &mut Ctx| {
            let day = ctx.timestamp() / DAY;
            match (ctx.ticker_name(), day) {
                ("A", 0) => _ = ctx.buy(100.0),
                ("B", 1) => _ = ctx.buy(100.0),
                ("A", 1) => _ = ctx.sell(100.0),
                _ => {}
            }
            pass()
        });
        let bars = || (0..3).map(|d| flat(d, 10.0)).collect();
        // B is listed first: without sells-first, its buy would fail.
        let r = engine(
            config(vec!["B", "A"]).with_cash(1_000.0),
            rule,
            vec![("A", bars()), ("B", bars())],
        )
        .run()
        .unwrap();
        assert!(r.unfilled.is_empty(), "{:?}", r.unfilled);
        assert_eq!(r.fills.len(), 3);
        assert!(r.portfolio.holds(TickerId(0)));
        assert!(!r.portfolio.holds(TickerId(1)));
    }

    #[test]
    fn bracket_stop_cancels_take_profit() {
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.series().len() == 1 {
                ctx.submit_bracket(Bracket {
                    entry: Order::market(ctx.ticker(), Side::Buy, 1.0),
                    take_profit: Some(OrderKind::Limit { price: 12.0 }),
                    stop_loss: Some(OrderKind::Stop { trigger: 9.0 }),
                });
            }
            pass()
        });
        let bars = vec![
            flat(0, 10.0),
            flat(1, 10.0),                             // entry fills at 10
            test_bar(2 * DAY, 10.0, 11.0, 8.0, 8.5),   // stop hits at 9
            test_bar(3 * DAY, 13.0, 13.0, 13.0, 13.0), // take profit would hit
        ];
        let r = engine(config(vec!["A"]), rule, vec![("A", bars)])
            .run()
            .unwrap();
        let prices: Vec<f64> = r.fills.iter().map(|f| f.price).collect();
        assert_eq!(prices, vec![10.0, 9.0]);
        assert_eq!(r.unfilled.len(), 1);
        assert_eq!(r.unfilled[0].reason, UnfilledReason::BracketSibling);
        assert!(r.open_orders.is_empty());
    }

    #[test]
    fn bracket_stop_wins_when_both_exits_hit_one_bar() {
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.series().len() == 1 {
                ctx.submit_bracket(Bracket {
                    entry: Order::market(ctx.ticker(), Side::Buy, 1.0),
                    take_profit: Some(OrderKind::Limit { price: 12.0 }),
                    stop_loss: Some(OrderKind::Stop { trigger: 9.0 }),
                });
            }
            pass()
        });
        let bars = vec![
            flat(0, 10.0),
            flat(1, 10.0),
            test_bar(2 * DAY, 10.0, 13.0, 8.0, 10.0),
        ];
        let r = engine(config(vec!["A"]), rule, vec![("A", bars)])
            .run()
            .unwrap();
        assert_eq!(r.fills.last().map(|f| f.price), Some(9.0));
    }

    #[test]
    fn day_order_expires() {
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.series().len() == 1 {
                let o = Order::new(
                    ctx.ticker(),
                    Side::Buy,
                    OrderKind::Limit { price: 5.0 },
                    1.0,
                )
                .with_time_in_force(TimeInForce::Day);
                ctx.submit(o);
            }
            pass()
        });
        let bars = (0..3).map(|d| flat(d, 10.0)).collect();
        let r = engine(config(vec!["A"]), rule, vec![("A", bars)])
            .run()
            .unwrap();
        assert_eq!(r.unfilled.len(), 1);
        assert_eq!(
            (r.unfilled[0].reason, r.unfilled[0].timestamp),
            (UnfilledReason::Expired, 2 * DAY)
        );
    }

    #[test]
    fn fail_and_veto_withdraw_orders() {
        let buy_then = |stop: Stop| {
            FnPay(move |ctx: &mut Ctx| {
                ctx.buy(1.0);
                ControlFlow::Break(match stop {
                    Stop::Fail => Stop::Fail,
                    Stop::Veto => Stop::Veto,
                })
            })
        };
        let bars = || vec![flat(0, 10.0), flat(1, 10.0)];
        // A Fail at the top withdraws the payable's orders.
        let r = engine(config(vec!["A"]), buy_then(Stop::Fail), vec![("A", bars())])
            .run()
            .unwrap();
        assert!(r.fills.is_empty());
        // `then` and `also` contain a Fail: only the failing part is
        // withdrawn, the rest goes through.
        let keep = || {
            FnPay(|ctx: &mut Ctx| {
                ctx.buy(1.0);
                pass()
            })
        };
        let r = engine(
            config(vec!["A"]),
            buy_then(Stop::Fail).also(keep()),
            vec![("A", bars())],
        )
        .run()
        .unwrap();
        assert_eq!(r.fills.len(), 1);
        // A Veto withdraws everything of the ticker on this step.
        let r = engine(
            config(vec!["A"]),
            keep().also(buy_then(Stop::Veto)),
            vec![("A", bars())],
        )
        .run()
        .unwrap();
        assert!(r.fills.is_empty());
    }

    #[test]
    fn rules_see_other_tickers_on_the_same_slot() {
        let rule = FnPay(|ctx: &mut Ctx| {
            let other = if ctx.ticker_name() == "A" { "B" } else { "A" };
            let id = ctx.ticker_id(other).unwrap();
            let last = ctx.series_of(id).last().map(|b| b.timestamp());
            assert_eq!(last, Some(ctx.timestamp()));
            pass()
        });
        let bars = || (0..3).map(|d| flat(d, 1.0)).collect();
        engine(
            config(vec!["A", "B"]),
            rule,
            vec![("A", bars()), ("B", bars())],
        )
        .run()
        .unwrap();
    }

    #[test]
    fn delisted_position_keeps_last_close() {
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.ticker_name() == "B" && ctx.series().len() == 1 {
                ctx.buy(10.0);
            }
            pass()
        });
        let a = (0..4).map(|d| flat(d, 1.0)).collect();
        let b = vec![flat(0, 10.0), flat(1, 20.0)]; // no bar after day 1
        let cfg = config(vec!["A", "B"]).with_cash(1_000.0);
        let r = engine(cfg, rule, vec![("A", a), ("B", b)]).run().unwrap();
        // Bought 10 at 20 on day 1. Valued at 20 on days 2 and 3.
        let equity: Vec<f64> = r.equity_curve.iter().map(|p| p.equity).collect();
        assert_eq!(equity, vec![1_000.0; 4]);
        let pos = r.portfolio.position(TickerId(1));
        assert_eq!(
            (pos.last_price(), pos.last_update()),
            (Some(20.0), Some(DAY))
        );
    }

    #[test]
    fn runs_are_repeatable() {
        let rule = FnPay(|ctx: &mut Ctx| {
            ctx.buy(1.0);
            pass()
        });
        let bars = || (0..5).map(|d| flat(d, 10.0 + d as f64)).collect();
        let e = engine(
            config(vec!["A", "B"]),
            rule,
            vec![("A", bars()), ("B", bars())],
        );
        assert_eq!(e.run(), e.run());
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn parallel_matches_sequential() {
        use crate::indicator::{Indicator, Source, average::Ema, average::Sma, momentum::Rsi};
        let entry = Ema::new(5)
            .crosses_above(Sma::new(10))
            .and(Rsi::new(7).below(70.0))
            .then(FnPay(|ctx: &mut Ctx| {
                if !ctx.portfolio().holds(ctx.ticker()) {
                    ctx.buy(1.0);
                }
                pass()
            }));
        let exit = Source::Close
            .below(Sma::new(10))
            .then(FnPay(|ctx: &mut Ctx| {
                let q = ctx.portfolio().position(ctx.ticker()).quantity();
                if q > 0.0 {
                    ctx.sell(q);
                }
                pass()
            }));
        let names: Vec<Ticker> = vec!["A", "B", "C", "D", "E", "F"];
        let data = names
            .iter()
            .enumerate()
            .map(|(k, &n)| {
                let bars = (0..300)
                    .map(|d| flat(d, 100.0 + ((d + 7 * k as i64) as f64 * 0.15).sin() * 10.0))
                    .collect();
                (n, bars)
            })
            .collect();
        let e = engine(config(names), entry.also(exit), data);
        let sequential = e.run().unwrap();
        assert!(!sequential.fills.is_empty());
        assert_eq!(e.run_parallel().unwrap(), sequential);
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn parallel_reports_first_error_in_config_order() {
        let rule = FnPay(|_: &mut Ctx| pass());
        let bad = |day| vec![test_bar(day * DAY, 1.0, 1.0, 2.0, 1.0)];
        let e = engine(
            config(vec!["A", "B", "C"]),
            rule,
            vec![("A", vec![flat(0, 1.0)]), ("B", bad(1)), ("C", bad(2))],
        );
        assert_eq!(e.run_parallel(), e.run());
        assert!(matches!(
            e.run(),
            Err(SetupError::InvalidData { ticker: "B", .. })
        ));
    }

    // --- Cross-ticker indicators and references ---------------------------

    #[test]
    fn of_reads_another_ticker_and_references_are_not_traded() {
        use crate::indicator::{Indicator, Source};
        let seen = RefCell::new(Vec::new());
        // A acts while SPY's close is above 10: from day 2 on.
        let rule = Source::Close
            .of("SPY")
            .above(10.0)
            .then(FnPay(|ctx: &mut Ctx| {
                seen.borrow_mut()
                    .push((ctx.ticker_name(), ctx.timestamp() / DAY));
                ctx.buy(1.0);
                pass()
            }));
        let spy = vec![flat(0, 9.0), flat(1, 9.0), flat(2, 11.0), flat(3, 12.0)];
        let a = (0..4).map(|d| flat(d, 5.0)).collect();
        let cfg = config(vec!["A"]).with_references(vec!["SPY"]);
        let r = engine(cfg, rule, vec![("A", a), ("SPY", spy)])
            .run()
            .unwrap();
        // Never called on SPY; on A only once SPY is above 10.
        assert_eq!(*seen.borrow(), vec![("A", 2), ("A", 3)]);
        assert_eq!(r.fills.len(), 1);
    }

    #[test]
    fn orders_on_references_are_invalid() {
        let rule = FnPay(|ctx: &mut Ctx| {
            let spy = ctx.ticker_id("SPY").unwrap();
            ctx.submit(Order::market(spy, Side::Buy, 1.0));
            pass()
        });
        let cfg = config(vec!["A"]).with_references(vec!["SPY"]);
        let data = vec![("A", vec![flat(0, 1.0)]), ("SPY", vec![flat(0, 1.0)])];
        let r = engine(cfg, rule, data).run().unwrap();
        assert_eq!(r.unfilled[0].reason, UnfilledReason::Invalid);
    }

    // --- Warm-up, unfinished bars, data policy ------------------------------

    #[test]
    fn warmup_feeds_indicators_but_does_not_trade() {
        use crate::backtest::config::Warmup;
        use crate::indicator::{Indicator, Source, average::Sma};
        let calls = RefCell::new(Vec::new());
        let rule = Source::Close
            .above(Sma::new(3))
            .then(FnPay(|ctx: &mut Ctx| {
                calls
                    .borrow_mut()
                    .push((ctx.timestamp() / DAY, ctx.series().len()));
                pass()
            }));
        // Rising prices: close > SMA(3) as soon as 3 bars exist.
        let bars = (0..10).map(|d| flat(d, 1.0 + d as f64)).collect();
        let mut cfg = config(vec!["A"]).with_warmup(Warmup::Bars(4));
        cfg.date_range = DateRange::new(
            OffsetDateTime::from_unix_timestamp(6 * DAY).unwrap(),
            OffsetDateTime::from_unix_timestamp(10 * DAY).unwrap(),
        )
        .unwrap();
        let r = engine(cfg, rule, vec![("A", bars)]).run().unwrap();
        // First call on day 6, which already sees 4 warm-up bars + itself.
        assert_eq!(calls.borrow().first(), Some(&(6, 5)));
        assert_eq!(r.equity_curve.first().map(|p| p.timestamp), Some(6 * DAY));
        assert_eq!(r.equity_curve.len(), 4);
    }

    #[test]
    fn over_keeps_earlier_bars_as_warmup_and_never_loads_later_ones() {
        use crate::indicator::{Indicator, Source, average::Sma};
        let at = |d: i64| OffsetDateTime::from_unix_timestamp(d * DAY).unwrap();
        let calls = RefCell::new(Vec::new());
        let rule = Source::Close
            .above(Sma::new(3))
            .then(FnPay(|ctx: &mut Ctx| {
                calls
                    .borrow_mut()
                    .push((ctx.timestamp() / DAY, ctx.series().len()));
                pass()
            }));
        let bars = (0..10).map(|d| flat(d, 1.0 + d as f64)).collect();
        let cfg = config(vec!["A"])
            .over(DateRange::new(at(0), at(10)).unwrap())
            .over(DateRange::new(at(6), at(8)).unwrap());
        assert_eq!(cfg.date_range(), DateRange::new(at(6), at(8)).unwrap());
        let r = engine(cfg, rule, vec![("A", bars)]).run().unwrap();
        // Day 6 sees the 6 earlier bars plus itself; days 8-9 are never loaded.
        assert_eq!(*calls.borrow(), vec![(6, 7), (7, 8)]);
        assert_eq!(r.equity_curve.len(), 2);
    }

    // --- Prepared data -------------------------------------------------------

    #[cfg(feature = "parallel")]
    #[test]
    fn prepared_data_matches_engine_and_reuses_indicators() {
        use crate::indicator::{Indicator, Source, average::Sma};
        let strategy = |&p: &usize| {
            Source::Close
                .above(Sma::new(p))
                .then(FnPay(|ctx: &mut Ctx| {
                    ctx.target_percent(0.5);
                    pass()
                }))
        };
        let bars: Vec<Bar> = (0..60)
            .map(|d| flat(d, 10.0 + (d as f64 / 5.0).sin()))
            .collect();
        let e = engine(config(vec!["A"]), strategy(&5), vec![("A", bars)]);
        let periods = [3, 5, 8];
        let mut data = e.prepare().unwrap();
        assert_eq!(data.cached(), 0);
        let first = data.sweep(&periods, strategy);
        assert_eq!(first, e.sweep(&periods, strategy));
        assert_eq!(data.run(&strategy(&5)), e.run());
        let cached = data.cached();
        assert!(cached >= periods.len(), "{cached} cached");
        // A second sweep over the same indicators adds nothing to the cache.
        assert_eq!(data.sweep(&periods, strategy), first);
        assert_eq!(data.cached(), cached);
        data.clear_cache();
        assert_eq!(data.cached(), 0);
        assert_eq!(data.sweep(&periods, strategy), first);
    }

    /// Every ticker tries to enter on every bar while flat, with
    /// `priority(name)` if given.
    fn crowded_entries(
        names: Vec<Ticker>,
        cfg: Config,
        priority: fn(&str) -> Option<f64>,
    ) -> BacktestResult {
        let data: Vec<(&str, Vec<Bar>)> = names
            .iter()
            .map(|&n| (n, (0..5).map(|d| flat(d, 10.0)).collect()))
            .collect();
        let rule = FnPay(move |ctx: &mut Ctx| {
            if ctx.portfolio().position(ctx.ticker()).quantity() == 0.0
                && ctx.pending_orders().next().is_none()
            {
                ctx.buy(1.0);
                if let Some(p) = priority(ctx.ticker_name()) {
                    ctx.set_priority(p);
                }
            }
            pass()
        });
        engine(cfg, rule, data).run().unwrap()
    }

    /// Symbols of the tickers traded, sorted.
    fn traded(r: &BacktestResult, names: &[Ticker]) -> Vec<Ticker> {
        let mut t: Vec<Ticker> = r.trades.iter().map(|t| names[t.ticker.index()]).collect();
        t.sort_unstable();
        t.dedup();
        t
    }

    #[test]
    fn max_positions_limits_same_bar_entries() {
        use crate::backtest::config::EntryTiebreak;
        use crate::backtest::order::UnfilledReason;
        let names: Vec<Ticker> = vec!["A", "B", "C"];
        let cfg = config(names.clone())
            .with_max_positions(2)
            .with_entry_tiebreak(EntryTiebreak::TickerOrder);
        let r = crowded_entries(names, cfg, |_| None);
        assert_eq!(r.portfolio.open_positions(), 2);
        assert!(r.trades.iter().all(|t| t.ticker.index() < 2));
        assert!(
            r.unfilled
                .iter()
                .all(|u| u.reason == UnfilledReason::MaxPositions && u.order.ticker.index() == 2)
        );
        assert!(!r.unfilled.is_empty());
    }

    #[test]
    fn max_positions_admits_highest_priority_first() {
        let names: Vec<Ticker> = vec!["A", "B", "C", "D"];
        let cfg = config(names.clone()).with_max_positions(2);
        // D has none, C has NaN: both go after any real priority.
        let r = crowded_entries(names.clone(), cfg, |n| match n {
            "A" => Some(1.0),
            "B" => Some(3.0),
            "C" => Some(f64::NAN),
            _ => None,
        });
        assert_eq!(traded(&r, &names), vec!["A", "B"]);
    }

    #[test]
    fn priority_governs_cash_constrained_entry_fills() {
        let names: Vec<Ticker> = vec!["A", "B", "Z"];
        // Cash only covers 1 position (1000 / (100 * 10) = 1), even though
        // max_positions allows 3. Z has the highest priority and must fill
        // ahead of A and B rather than losing to alphabetical ticker order.
        let data: Vec<(&str, Vec<Bar>)> = names
            .iter()
            .map(|&n| (n, (0..4).map(|d| flat(d, 10.0)).collect()))
            .collect();
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.timestamp() == 0 && ctx.portfolio().position(ctx.ticker()).quantity() == 0.0 {
                ctx.buy(100.0);
                ctx.set_priority(match ctx.ticker_name() {
                    "A" => 1.0,
                    "B" => 2.0,
                    "Z" => 5.0,
                    _ => 0.0,
                });
            }
            pass()
        });
        let cfg = config(names.clone())
            .with_cash(1_000.0)
            .with_max_positions(3);
        let r = engine(cfg, rule, data).run().unwrap();
        assert_eq!(traded(&r, &names), vec!["Z"]);
    }

    #[test]
    fn seeded_tiebreak_ignores_ticker_order() {
        use crate::backtest::config::EntryTiebreak;
        let forward: Vec<Ticker> = vec!["A", "B", "C", "D", "E", "F"];
        let backward: Vec<Ticker> = forward.iter().rev().copied().collect();
        let mut picks = Vec::new();
        for seed in 0..8 {
            let run = |names: &Vec<Ticker>| {
                let cfg = config(names.clone())
                    .with_max_positions(2)
                    .with_entry_tiebreak(EntryTiebreak::Seeded(seed));
                traded(&crowded_entries(names.clone(), cfg, |_| None), names)
            };
            let pick = run(&forward);
            assert_eq!(pick.len(), 2);
            assert_eq!(pick, run(&backward));
            picks.push(pick);
        }
        // Seeds draw different winners, not always the first listed.
        picks.dedup();
        assert!(picks.len() > 1);
    }

    #[test]
    fn waiting_entries_keep_their_place() {
        use crate::backtest::order::UnfilledReason;
        let names: Vec<Ticker> = vec!["A", "B", "C"];
        // A's limit order waits from day 0 without filling; B and C, with
        // higher priority, enter on day 1 and only one fits.
        let data: Vec<(&str, Vec<Bar>)> = names
            .iter()
            .map(|&n| (n, (0..5).map(|d| flat(d, 10.0)).collect()))
            .collect();
        let rule = FnPay(|ctx: &mut Ctx| {
            let day = ctx.timestamp() / DAY;
            let flat = ctx.portfolio().position(ctx.ticker()).quantity() == 0.0
                && ctx.pending_orders().next().is_none();
            match ctx.ticker_name() {
                "A" if day == 0 && flat => {
                    ctx.submit(Order::new(
                        ctx.ticker(),
                        Side::Buy,
                        OrderKind::Limit { price: 1.0 },
                        1.0,
                    ));
                }
                "B" | "C" if day == 1 && flat => {
                    ctx.buy(1.0);
                    ctx.set_priority(if ctx.ticker_name() == "B" { 2.0 } else { 1.0 });
                }
                _ => {}
            }
            pass()
        });
        let cfg = config(names.clone()).with_max_positions(2);
        let r = engine(cfg, rule, data).run().unwrap();
        assert_eq!(traded(&r, &names), vec!["B"]);
        assert!(
            r.unfilled
                .iter()
                .any(|u| u.reason == UnfilledReason::MaxPositions && u.order.ticker.index() == 2)
        );
    }

    #[test]
    fn unfinished_bar_is_not_simulated() {
        let mut cfg = config(vec!["A"]);
        cfg.now = Some(2 * DAY + 3_600); // day 2 is still trading
        let bars = (0..3).map(|d| flat(d, 1.0)).collect();
        let r = engine(cfg, FnPay(|_: &mut Ctx| pass()), vec![("A", bars)])
            .run()
            .unwrap();
        assert_eq!(r.equity_curve.len(), 2);
    }

    #[test]
    fn lenient_policy_reports_dropped_bars() {
        use crate::backtest::config::DataPolicy;
        let bars = vec![
            flat(0, 1.0),
            test_bar(DAY, 0.0, 0.0, 0.0, 0.0),
            flat(2, 1.0),
        ];
        let cfg = config(vec!["A"]).with_data_policy(DataPolicy::Lenient);
        let r = engine(cfg, FnPay(|_: &mut Ctx| pass()), vec![("A", bars)])
            .run()
            .unwrap();
        assert_eq!(r.equity_curve.len(), 2);
        assert_eq!(r.data_warnings.len(), 1);
        assert_eq!(r.data_warnings[0].issue, DataIssue::NonPositive);
    }

    // --- Cancel, modify, close -------------------------------------------

    #[test]
    fn cancel_and_modify() {
        let rule = FnPay(|ctx: &mut Ctx| {
            let day = ctx.timestamp() / DAY;
            let limit = |p| OrderKind::Limit { price: p };
            match day {
                0 => {
                    ctx.submit(Order::new(ctx.ticker(), Side::Buy, limit(5.0), 1.0));
                    ctx.submit(Order::new(ctx.ticker(), Side::Buy, limit(6.0), 1.0));
                }
                1 => {
                    let ids: Vec<OrderId> = ctx.pending_orders().map(|o| o.id).collect();
                    ctx.cancel(ids[0]);
                    // Raise the second limit to the market: fills on day 2.
                    let change = Modify {
                        kind: Some(limit(10.0)),
                        ..Modify::default()
                    };
                    ctx.modify(ids[1], change);
                }
                _ => {}
            }
            pass()
        });
        let bars = (0..3).map(|d| flat(d, 10.0)).collect();
        let r = engine(config(vec!["A"]), rule, vec![("A", bars)])
            .run()
            .unwrap();
        assert_eq!(r.unfilled.len(), 1);
        assert_eq!(
            (r.unfilled[0].order_id, r.unfilled[0].reason),
            (0, UnfilledReason::Cancelled)
        );
        assert_eq!(r.fills.len(), 1);
        assert_eq!((r.fills[0].order_id, r.fills[0].timestamp), (1, 2 * DAY));
    }

    #[test]
    fn invalid_modify_is_reported() {
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.series().len() == 1 {
                let limit = OrderKind::Limit { price: 1.0 };
                ctx.submit(Order::new(ctx.ticker(), Side::Buy, limit, 1.0));
            } else if let Some(o) = ctx.pending_orders().next() {
                let change = Modify {
                    quantity: Some(-1.0),
                    ..Modify::default()
                };
                ctx.modify(o.id, change);
            }
            pass()
        });
        let bars = (0..2).map(|d| flat(d, 10.0)).collect();
        let r = engine(config(vec!["A"]), rule, vec![("A", bars)])
            .run()
            .unwrap();
        assert!(matches!(
            r.events[..],
            [Event::ModifyRejected { order_id: 0, .. }]
        ));
    }

    #[test]
    fn close_position_cancels_bracket_exits() {
        let rule = FnPay(|ctx: &mut Ctx| {
            match ctx.series().len() {
                1 => {
                    ctx.submit_bracket(Bracket {
                        entry: Order::market(ctx.ticker(), Side::Buy, 1.0),
                        take_profit: Some(OrderKind::Limit { price: 100.0 }),
                        stop_loss: Some(OrderKind::Stop { trigger: 1.0 }),
                    });
                }
                3 => _ = ctx.close_position(),
                _ => {}
            }
            pass()
        });
        let bars = (0..5).map(|d| flat(d, 10.0)).collect();
        let r = engine(config(vec!["A"]), rule, vec![("A", bars)])
            .run()
            .unwrap();
        assert!(!r.portfolio.holds(TickerId(0)));
        assert!(r.open_orders.is_empty());
        let cancelled = r
            .unfilled
            .iter()
            .filter(|u| u.reason == UnfilledReason::Cancelled)
            .count();
        assert_eq!(cancelled, 2);
    }

    // --- Shorts and margin --------------------------------------------------

    #[test]
    fn cash_account_cannot_short() {
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.series().len() == 1 {
                ctx.sell(1.0);
            }
            pass()
        });
        let bars = vec![flat(0, 10.0), flat(1, 10.0)];
        let r = engine(config(vec!["A"]), rule, vec![("A", bars)])
            .run()
            .unwrap();
        assert_eq!(r.unfilled[0].reason, UnfilledReason::InsufficientPosition);
    }

    #[test]
    fn short_round_trip_on_margin() {
        use crate::backtest::config::Margin;
        use crate::result::Direction;
        let rule = FnPay(|ctx: &mut Ctx| {
            match ctx.series().len() {
                1 => _ = ctx.sell(10.0),
                3 => _ = ctx.close_position(),
                _ => {}
            }
            pass()
        });
        // Short at 20, cover at 15.
        let bars = vec![flat(0, 20.0), flat(1, 20.0), flat(2, 15.0), flat(3, 15.0)];
        let cfg = config(vec!["A"])
            .with_cash(1_000.0)
            .with_margin(Margin::reg_t());
        let r = engine(cfg, rule, vec![("A", bars)]).run().unwrap();
        assert_eq!(r.fills.len(), 2);
        let t = r.trades[0];
        assert_eq!(t.direction, Direction::Short);
        assert_eq!((t.entry_price, t.exit_price), (20.0, Some(15.0)));
        assert!((t.pnl - 50.0).abs() < 1e-9);
        assert!((r.portfolio.cash() - 1_050.0).abs() < 1e-9);
    }

    #[test]
    fn initial_margin_limits_leverage() {
        use crate::backtest::config::Margin;
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.series().len() == 1 {
                ctx.buy(150.0); // 1500 of exposure on 1000 equity: 1.5x, allowed
                ctx.buy(100.0); // would reach 2.5x: refused at 50% initial
            }
            pass()
        });
        let cfg = config(vec!["A"])
            .with_cash(1_000.0)
            .with_margin(Margin::reg_t());
        let bars = vec![flat(0, 10.0), flat(1, 10.0)];
        let r = engine(cfg, rule, vec![("A", bars)]).run().unwrap();
        assert_eq!(r.fills.len(), 1);
        assert_eq!(r.unfilled[0].reason, UnfilledReason::InsufficientMargin);
        assert!(r.portfolio.cash() < 0.0, "borrowed cash");
    }

    #[test]
    fn margin_call_liquidates() {
        use crate::backtest::config::Margin;
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.series().len() == 1 {
                ctx.buy(200.0); // 2x leverage
            }
            pass()
        });
        // The price falls to 6: equity 2000 - 800 = ... below 25% of exposure.
        let bars = vec![
            flat(0, 10.0),
            flat(1, 10.0),
            flat(2, 6.0),
            flat(3, 6.0),
            flat(4, 6.0),
        ];
        let cfg = config(vec!["A"])
            .with_cash(1_000.0)
            .with_margin(Margin::reg_t());
        let r = engine(cfg, rule, vec![("A", bars)]).run().unwrap();
        // Day 2 opens at 6, past the liquidation price (6.67): closed at the open.
        assert!(matches!(
            r.events[..],
            [
                Event::MarginCall { timestamp, intrabar: true, resolved: false, .. },
                Event::Liquidation { quantity, price, .. },
            ] if timestamp == 2 * DAY && quantity == 200.0 && price == 6.0
        ));
        assert!(!r.portfolio.holds(TickerId(0)));
        let last = r.fills.last().unwrap();
        assert_eq!((last.timestamp, last.price), (2 * DAY, 6.0));
    }

    /// Buys 200 of every ticker on the first bar (2x on 1000 cash for one
    /// ticker), on a Reg T margin account.
    fn levered(tickers: Vec<Ticker>, quantity: f64) -> (Config, impl Payable<State = ()>) {
        use crate::backtest::config::Margin;
        let rule = FnPay(move |ctx: &mut Ctx| {
            if ctx.series().len() == 1 {
                ctx.buy(quantity);
            }
            pass()
        });
        let cfg = config(tickers)
            .with_cash(1_000.0)
            .with_margin(Margin::reg_t());
        (cfg, rule)
    }

    #[test]
    fn liquidates_at_the_liquidation_price() {
        let (cfg, rule) = levered(vec!["A"], 200.0);
        // Opens at 10, falls to 5: the pool hits maintenance at 1000 / 150.
        let bars = vec![
            flat(0, 10.0),
            flat(1, 10.0),
            test_bar(2 * DAY, 10.0, 10.0, 5.0, 9.0),
            flat(3, 9.0),
        ];
        let cfg = cfg.with_liquidation_penalty(0.01);
        let r = engine(cfg, rule, vec![("A", bars)]).run().unwrap();
        let liq = 1_000.0 / 150.0;
        let f = r.fills.last().unwrap();
        assert!((f.price - liq).abs() < 1e-6, "{}", f.price);
        let penalty = 0.01 * 200.0 * liq;
        assert!((f.fee - penalty).abs() < 1e-6);
        assert!(matches!(
            r.events[1],
            Event::Liquidation { penalty: p, .. } if (p - penalty).abs() < 1e-6
        ));
        // Cash: -1000 + 200 * liq - penalty.
        assert!((r.portfolio.cash() - (-1_000.0 + 200.0 * liq - penalty)).abs() < 1e-6);
    }

    #[test]
    fn liquidation_price_is_visible_to_rules() {
        let seen = RefCell::new(None);
        let (cfg, _) = levered(vec!["A"], 200.0);
        let rule = FnPay(|ctx: &mut Ctx| {
            match ctx.series().len() {
                1 => _ = ctx.buy(200.0),
                3 => *seen.borrow_mut() = ctx.liquidation_price(ctx.ticker()),
                _ => {}
            }
            pass()
        });
        let bars = (0..4).map(|d| flat(d, 10.0)).collect();
        engine(cfg, rule, vec![("A", bars)]).run().unwrap();
        let liq = seen.borrow().unwrap();
        assert!((liq - 1_000.0 / 150.0).abs() < 1e-9);
    }

    #[test]
    fn partial_liquidation_closes_the_largest_loser_only_as_needed() {
        let (cfg, rule) = levered(vec!["A", "B"], 100.0);
        let cfg = cfg.with_partial_liquidation(true);
        // A falls to 2 (breach at 10/3), B does not move.
        let a = vec![
            flat(0, 10.0),
            flat(1, 10.0),
            test_bar(2 * DAY, 10.0, 10.0, 2.0, 3.0),
            flat(3, 3.0),
        ];
        let b = (0..4).map(|d| flat(d, 10.0)).collect();
        let r = engine(cfg, rule, vec![("A", a), ("B", b)]).run().unwrap();
        // Closing x of A at 10/3 survives A at 2 when 1.8333 x >= 100: 55.
        let f = r.fills.last().unwrap();
        assert_eq!((f.ticker, f.quantity), (TickerId(0), 55.0));
        assert!((f.price - 10.0 / 3.0).abs() < 1e-6);
        assert_eq!(r.portfolio.position(TickerId(0)).quantity(), 45.0);
        assert_eq!(r.portfolio.position(TickerId(1)).quantity(), 100.0);
    }

    /// Two longs of 100 at 10 on 1000 cash; day 2 dips each to 6 at the
    /// given hours (finer bars), closing at 9. Both at 6 at once breaks the
    /// pool, one at a time does not.
    fn two_dips(a_hour: i64, b_hour: i64, b_low: f64) -> BacktestResult {
        let (cfg, rule) = levered(vec!["A", "B"], 100.0);
        let cfg = cfg.with_intrabar(Interval::H1);
        let daily = || {
            vec![
                flat(0, 10.0),
                flat(1, 10.0),
                test_bar(2 * DAY, 10.0, 10.0, 6.0, 9.0),
                flat(3, 9.0),
            ]
        };
        let hours = |dip: i64, low: f64| -> Vec<Bar> {
            (0..3)
                .map(|h| {
                    let t = 2 * DAY + h * 3_600;
                    match h.cmp(&dip) {
                        std::cmp::Ordering::Less => test_bar(t, 10.0, 10.0, 10.0, 10.0),
                        std::cmp::Ordering::Equal => test_bar(t, 10.0, 10.0, low, 9.0),
                        std::cmp::Ordering::Greater => test_bar(t, 9.0, 9.0, 9.0, 9.0),
                    }
                })
                .collect()
        };
        let mut e = engine(cfg, rule, vec![("A", daily()), ("B", daily())]);
        e.add_intrabar_data("A", hours(a_hour, 6.0)).unwrap();
        e.add_intrabar_data("B", hours(b_hour, b_low)).unwrap();
        e.run().unwrap()
    }

    #[test]
    fn finer_bars_clear_a_worst_case_breach() {
        // A dips at hour 0, B at hour 1: never both at 6.
        let r = two_dips(0, 1, 6.0);
        assert!(r.events.is_empty(), "{:?}", r.events);
        assert_eq!(r.portfolio.position(TickerId(0)).quantity(), 100.0);
    }

    #[test]
    fn finer_bars_place_a_real_breach() {
        // Both dip in hour 1: breach when 150 p = 1000.
        let r = two_dips(1, 1, 6.0);
        assert!(matches!(
            r.events[0],
            Event::MarginCall {
                resolved: true,
                intrabar: true,
                ..
            }
        ));
        for f in &r.fills[2..] {
            assert!((f.price - 1_000.0 / 150.0).abs() < 1e-6, "{}", f.price);
        }
    }

    #[test]
    fn finer_bars_that_miss_the_low_fall_back_to_the_worst_case() {
        // B's finer bars only reach 7: they do not explain its low of 6.
        let r = two_dips(0, 1, 7.0);
        assert!(matches!(
            r.events[0],
            Event::MarginCall {
                resolved: false,
                ..
            }
        ));
    }

    #[test]
    fn interest_and_borrow_fees_accrue() {
        use crate::backtest::config::Margin;
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.series().len() == 1 {
                ctx.sell(10.0);
            }
            pass()
        });
        let bars = (0..3).map(|d| flat(d, 100.0)).collect();
        let margin = Margin::reg_t().with_borrow_rate(0.365_25);
        let cfg = config(vec!["A"]).with_cash(1_000.0).with_margin(margin);
        let r = engine(cfg, rule, vec![("A", bars)]).run().unwrap();
        // Short 1000 of value for one day at 36.525%/year = 1.0.
        assert!((r.portfolio.cash() - (2_000.0 - 1.0)).abs() < 1e-9);
        assert!((r.trades[0].pnl + 1.0).abs() < 1e-9);
    }

    // --- Futures --------------------------------------------------------------

    #[cfg(feature = "futures")]
    #[test]
    fn futures_margin_pnl_and_liquidation() {
        use crate::backtest::instrument::{Future, Instrument, MarginRate};
        let es = Instrument::Future(Future::new(
            50.0,
            MarginRate::PerContract(12_000.0),
            MarginRate::PerContract(11_000.0),
        ));
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.series().len() == 1 {
                ctx.buy(1.0);
                ctx.buy(1.0); // a second contract needs 24k: rejected
            }
            pass()
        });
        // Opens 5000, falls to 4700: 20000 - 2.5 + 50 (p - 5000) = 11000
        // at 4820.05 (the entry fee counts).
        let bars = vec![
            flat(0, 5_000.0),
            flat(1, 5_000.0),
            test_bar(2 * DAY, 5_000.0, 5_000.0, 4_700.0, 4_750.0),
            flat(3, 4_750.0),
        ];
        let mut cfg = config(vec!["ES"])
            .with_cash(20_000.0)
            .with_instrument("ES", es);
        cfg.fee = Fee(FeeKind::PerUnit(2.5));
        let r = engine(cfg, rule, vec![("ES", bars)]).run().unwrap();
        assert_eq!(r.unfilled[0].reason, UnfilledReason::InsufficientMargin);
        let (buy, sell) = (r.fills[0], r.fills[1]);
        assert_eq!((buy.quantity, buy.fee), (1.0, 2.5));
        assert!((sell.price - 4_820.05).abs() < 1e-6, "{}", sell.price);
        // Only P&L and fees move cash: 20000 - 2.5 - 8997.5 - 2.5.
        assert!((r.portfolio.cash() - 10_997.5).abs() < 1e-6);
        assert!((r.trades[0].pnl + 9_002.5).abs() < 1e-6);
    }

    // --- Perpetuals -----------------------------------------------------------

    #[cfg(feature = "crypto")]
    fn perp_run(
        perp: crate::backtest::instrument::Perpetual,
        quantity: f64,
        bars: Vec<Bar>,
        funding: Option<Vec<(i64, f64)>>,
    ) -> BacktestResult {
        use crate::backtest::instrument::Instrument;
        let rule = FnPay(move |ctx: &mut Ctx| {
            if ctx.series().len() == 1 {
                ctx.buy(quantity);
            }
            pass()
        });
        let cfg = config(vec!["BTC"])
            .with_cash(1_000.0)
            .with_fractional_shares(true)
            .with_instrument("BTC", Instrument::Perpetual(perp));
        let mut e = engine(cfg, rule, vec![("BTC", bars)]);
        if let Some(rates) = funding {
            e.add_funding("BTC", rates).unwrap();
        }
        e.run().unwrap()
    }

    #[cfg(feature = "crypto")]
    #[test]
    fn perpetual_leverage_limits_size() {
        use crate::backtest::instrument::Perpetual;
        let bars = || (0..3).map(|d| flat(d, 5_000.0)).collect::<Vec<_>>();
        // 10x on 1000: 1 BTC (500 margin) fits, 3 (1500) do not.
        let ok = perp_run(Perpetual::new(10.0), 1.0, bars(), None);
        assert_eq!(ok.fills.len(), 1);
        assert!(
            (ok.portfolio.cash() - 1_000.0).abs() < 1e-9,
            "no notional paid"
        );
        let too_big = perp_run(Perpetual::new(10.0), 3.0, bars(), None);
        assert_eq!(
            too_big.unfilled[0].reason,
            UnfilledReason::InsufficientMargin
        );
    }

    #[cfg(feature = "crypto")]
    #[test]
    fn isolated_perpetual_liquidates_at_its_price() {
        use crate::backtest::instrument::Perpetual;
        // 500 posted; 500 + (p - 5000) = 0.005 p at p = 4500 / 0.995.
        let bars = vec![
            flat(0, 5_000.0),
            flat(1, 5_000.0),
            test_bar(2 * DAY, 5_000.0, 5_000.0, 4_000.0, 4_100.0),
            flat(3, 4_100.0),
        ];
        let r = perp_run(Perpetual::new(10.0).isolated(), 1.0, bars, None);
        let liq = 4_500.0 / 0.995;
        let f = r.fills.last().unwrap();
        assert!((f.price - liq).abs() < 1e-6, "{}", f.price);
        assert!((r.portfolio.cash() - (1_000.0 + liq - 5_000.0)).abs() < 1e-6);
        assert!(
            !r.events
                .iter()
                .any(|e| matches!(e, Event::MarginCall { .. }))
        );
    }

    #[cfg(feature = "crypto")]
    #[test]
    fn gap_past_bankruptcy_is_covered_by_the_insurance_fund() {
        use crate::backtest::instrument::Perpetual;
        // Opens at 4000: a 1000 loss on a 500 margin. The fund pays 500.
        let bars = vec![
            flat(0, 5_000.0),
            flat(1, 5_000.0),
            flat(2, 4_000.0),
            flat(3, 4_000.0),
        ];
        let r = perp_run(Perpetual::new(10.0).isolated(), 1.0, bars, None);
        assert!(r.events.iter().any(
            |e| matches!(e, Event::InsuranceFund { amount, .. } if (amount - 500.0).abs() < 1e-6)
        ));
        assert!((r.portfolio.cash() - 500.0).abs() < 1e-6);
        assert!((r.trades[0].pnl + 500.0).abs() < 1e-6);
    }

    #[cfg(feature = "crypto")]
    #[test]
    fn cross_perpetual_account_cannot_go_negative() {
        use crate::backtest::instrument::Perpetual;
        // Cross 10x on 1000: opens at 3000, a 2000 loss. Equity floors at 0.
        let bars = vec![
            flat(0, 5_000.0),
            flat(1, 5_000.0),
            flat(2, 3_000.0),
            flat(3, 3_000.0),
        ];
        let r = perp_run(Perpetual::new(10.0), 1.0, bars, None);
        assert!(r.events.iter().any(
            |e| matches!(e, Event::InsuranceFund { amount, .. } if (amount - 1_000.0).abs() < 1e-6)
        ));
        assert!(r.portfolio.cash().abs() < 1e-6);
        assert!(r.equity_curve.iter().all(|p| p.equity >= -1e-6));
    }

    #[cfg(feature = "crypto")]
    #[test]
    fn funding_is_charged_to_longs() {
        use crate::backtest::instrument::Perpetual;
        let bars = || (0..4).map(|d| flat(d, 100.0)).collect::<Vec<_>>();
        // Daily 0.1% on 100 of notional, at the slots of days 2 and 3.
        let constant = perp_run(
            Perpetual::new(2.0).with_funding(0.001, DAY),
            1.0,
            bars(),
            None,
        );
        assert!((constant.portfolio.cash() - 999.8).abs() < 1e-9);
        assert!((constant.trades[0].pnl + 0.2).abs() < 1e-9);
        // A series replaces the constant rate: one payment of 1%.
        let series = perp_run(
            Perpetual::new(2.0).with_funding(0.001, DAY),
            1.0,
            bars(),
            Some(vec![(2 * DAY + 3_600, 0.01)]),
        );
        assert!((series.portfolio.cash() - 999.0).abs() < 1e-9);
    }

    // --- Partial fills --------------------------------------------------------

    #[test]
    fn volume_limit_splits_fills() {
        // Volume 1000 per bar, 10% limit: 100 shares per bar.
        let tif_rule = |tif: TimeInForce| {
            FnPay(move |ctx: &mut Ctx| {
                if ctx.series().len() == 1 {
                    let order =
                        Order::market(ctx.ticker(), Side::Buy, 250.0).with_time_in_force(tif);
                    ctx.submit(order);
                }
                pass()
            })
        };
        let bars = || (0..5).map(|d| flat(d, 1.0)).collect::<Vec<_>>();
        let run = |tif| {
            let cfg = config(vec!["A"]).with_volume_limit(0.1);
            engine(cfg, tif_rule(tif), vec![("A", bars())])
                .run()
                .unwrap()
        };
        let qty = |r: &BacktestResult| r.fills.iter().map(|f| f.quantity).collect::<Vec<_>>();
        assert_eq!(qty(&run(TimeInForce::GTC)), vec![100.0, 100.0, 50.0]);
        let ioc = run(TimeInForce::IOC);
        assert_eq!(qty(&ioc), vec![100.0]);
        assert_eq!(
            (ioc.unfilled[0].reason, ioc.unfilled[0].filled),
            (UnfilledReason::Expired, 100.0)
        );
        assert!(run(TimeInForce::FOK).fills.is_empty());
        let aon = run(TimeInForce::AON);
        assert!(aon.fills.is_empty() && aon.open_orders.len() == 1);
    }

    // --- Currencies -------------------------------------------------------

    #[test]
    fn foreign_ticker_converts_at_fx() {
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.ticker_name() == "SAP" && ctx.series().len() == 1 {
                ctx.buy(10.0);
            }
            pass()
        });
        let sap = (0..3).map(|d| flat(d, 100.0)).collect();
        // EURUSD 1.1, then 1.2.
        let fx = vec![flat(0, 1.1), flat(1, 1.1), flat(2, 1.2)];
        let cfg = config(vec!["SAP"])
            .with_cash(10_000.0)
            .with_currency("SAP", "EUR")
            .with_fx("EUR", "EURUSD")
            .with_fx_fee(0.001);
        let r = engine(cfg, rule, vec![("SAP", sap), ("EURUSD", fx)])
            .run()
            .unwrap();
        let f = r.fills[0];
        assert_eq!((f.price, f.fx), (100.0, 1.1));
        assert!((f.fee - 1.1).abs() < 1e-9, "0.1% of 1100");
        // 10 * 100 EUR at 1.2 on the last close.
        let last = r.equity_curve.last().unwrap();
        assert!((last.equity - (10_000.0 - 1_100.0 - 1.1 + 1_200.0)).abs() < 1e-9);
        assert!((r.trades[0].pnl - (100.0 - 1.1)).abs() < 1e-9);
    }

    #[test]
    fn missing_fx_is_a_setup_error() {
        let cfg = config(vec!["SAP"]).with_currency("SAP", "EUR");
        let e = engine(
            cfg,
            FnPay(|_: &mut Ctx| pass()),
            vec![("SAP", vec![flat(0, 1.0)])],
        );
        assert_eq!(e.run(), Err(SetupError::MissingFx("EUR")));
    }

    // --- Round trips --------------------------------------------------------

    #[test]
    fn flip_closes_one_trade_and_opens_another() {
        use crate::backtest::config::Margin;
        use crate::result::Direction;
        let rule = FnPay(|ctx: &mut Ctx| {
            match ctx.series().len() {
                1 => _ = ctx.buy(10.0),
                2 => _ = ctx.sell(15.0), // flat, then 5 short
                _ => {}
            }
            pass()
        });
        let bars = vec![flat(0, 10.0), flat(1, 10.0), flat(2, 12.0), flat(3, 11.0)];
        let cfg = config(vec!["A"]).with_margin(Margin::reg_t());
        let r = engine(cfg, rule, vec![("A", bars)]).run().unwrap();
        assert_eq!(r.trades.len(), 2);
        let (long, short) = (r.trades[0], r.trades[1]);
        assert_eq!(
            (long.direction, long.exit_time),
            (Direction::Long, Some(2 * DAY))
        );
        assert!((long.pnl - 20.0).abs() < 1e-9);
        assert_eq!(
            (short.direction, short.exit_time, short.quantity),
            (Direction::Short, None, 5.0)
        );
        // Open short from 12, marked at 11.
        assert!((short.pnl - 5.0).abs() < 1e-9);
    }

    // --- Unknown tickers, shared computation ------------------------------

    #[test]
    fn unknown_ticker_in_of_is_a_setup_error() {
        use crate::indicator::{Indicator, Source};
        let rule = Source::Close
            .of("TYPO")
            .above(1.0)
            .then(FnPay(|_: &mut Ctx| pass()));
        let e = engine(config(vec!["A"]), rule, vec![("A", vec![flat(0, 1.0)])]);
        assert_eq!(e.run(), Err(SetupError::UnknownTicker("TYPO".into())));
    }

    #[test]
    fn shared_indicators_are_computed_once() {
        use crate::indicator::{Memo, Series, cached_history, momentum::Macd};
        let bars: Vec<Bar> = (0..60)
            .map(|d| flat(d, 10.0 + (d as f64 * 0.3).sin()))
            .collect();
        let memo = Memo::default();
        let series = Series::new(&bars).with_memo(&memo);
        let a = cached_history(&Macd::default(), &series);
        let b = cached_history(&Macd::default(), &series);
        assert_eq!(a, b);
        // The MACD and its close input; the second call added nothing.
        assert_eq!(format!("{memo:?}"), "Memo { entries: 2 }");
        // Different parameters are a different entry; the input is shared.
        cached_history(&Macd::new(5, 10, 3), &series);
        assert_eq!(format!("{memo:?}"), "Memo { entries: 3 }");
    }

    // --- Sizing and fit to cash -------------------------------------------

    #[test]
    fn sizing_helpers() {
        let rule = FnPay(|ctx: &mut Ctx| {
            match ctx.series().len() {
                1 => _ = ctx.buy_percent(0.25),   // 2500 at 30 -> 83 shares
                2 => _ = ctx.target_percent(0.1), // down to 1000 -> 33 shares
                3 => assert_eq!(ctx.risk_size(100.0, 2.0), 50.0),
                _ => {}
            }
            pass()
        });
        let bars = (0..4).map(|d| flat(d, 30.0)).collect();
        let r = engine(config(vec!["A"]), rule, vec![("A", bars)])
            .run()
            .unwrap();
        let qty: Vec<f64> = r.fills.iter().map(|f| f.quantity).collect();
        assert_eq!(qty, vec![83.0, 50.0]);
        assert_eq!(r.portfolio.position(TickerId(0)).quantity(), 33.0);
    }

    #[test]
    fn fit_to_cash_fills_what_cash_allows() {
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.series().len() == 1 {
                ctx.buy(1_000.0); // 30_000 wanted, 10_000 available
            }
            pass()
        });
        let bars = (0..2).map(|d| flat(d, 30.0)).collect();
        let mut cfg = config(vec!["A"]).with_fit_to_cash(true);
        cfg.fee = Fee(FeeKind::Constant(10.0));
        let r = engine(cfg, rule, vec![("A", bars)]).run().unwrap();
        // (10_000 - 10 fee) / 30 = 333 whole shares.
        assert_eq!(r.fills[0].quantity, 333.0);
        assert_eq!(r.unfilled[0].reason, UnfilledReason::InsufficientFunds);
        assert_eq!(r.unfilled[0].filled, 333.0);
        assert!(r.portfolio.cash() >= 0.0);
    }

    // --- Corporate actions ------------------------------------------------

    #[test]
    fn dividends_are_paid_and_charged() {
        use crate::backtest::config::Margin;
        use crate::data::{CorporateAction, CorporateActionKind};
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.series().len() == 1 {
                match ctx.ticker_name() {
                    "L" => _ = ctx.buy(10.0),
                    _ => _ = ctx.sell(10.0),
                }
            }
            pass()
        });
        let bars = || (0..4).map(|d| flat(d, 10.0)).collect::<Vec<_>>();
        let cfg = config(vec!["L", "S"]).with_margin(Margin::reg_t());
        let mut e = engine(cfg, rule, vec![("L", bars()), ("S", bars())]);
        let dividend = vec![CorporateAction {
            timestamp: 2 * DAY + 3_600, // ex-date during day 2
            kind: CorporateActionKind::Dividend { amount: 0.5 },
        }];
        e.add_corporate_actions("L", dividend.clone()).unwrap();
        e.add_corporate_actions("S", dividend).unwrap();
        let r = e.run().unwrap();
        let paid: Vec<f64> = r
            .events
            .iter()
            .filter_map(|ev| match ev {
                Event::Dividend { amount, .. } => Some(*amount),
                _ => None,
            })
            .collect();
        assert_eq!(paid, vec![5.0, -5.0]);
        let pnl = |k| {
            r.trades
                .iter()
                .find(|t| t.ticker == TickerId(k))
                .unwrap()
                .pnl
        };
        assert!((pnl(0) - 5.0).abs() < 1e-9, "long receives");
        assert!((pnl(1) + 5.0).abs() < 1e-9, "short pays");
    }

    #[test]
    fn split_adjusts_position_and_orders() {
        use crate::data::{CorporateAction, CorporateActionKind};
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.series().len() == 1 {
                ctx.buy(10.0);
                let stop = OrderKind::Stop { trigger: 80.0 };
                ctx.submit(Order::new(ctx.ticker(), Side::Sell, stop, 10.0));
            }
            pass()
        });
        // 4-for-1 on day 2: 100 -> 25.
        let bars = vec![flat(0, 100.0), flat(1, 100.0), flat(2, 25.0), flat(3, 25.0)];
        let mut e = engine(config(vec!["A"]), rule, vec![("A", bars)]);
        e.add_corporate_actions(
            "A",
            vec![CorporateAction {
                timestamp: 2 * DAY,
                kind: CorporateActionKind::Split { ratio: 4.0 },
            }],
        )
        .unwrap();
        let r = e.run().unwrap();
        let pos = r.portfolio.position(TickerId(0));
        assert_eq!((pos.quantity(), pos.avg_price()), (40.0, Some(25.0)));
        // The stop became a sell of 40 at 20: not hit by 25.
        let (_, open) = r.open_orders[0];
        assert_eq!(open.quantity, 40.0);
        assert_eq!(open.kind, OrderKind::Stop { trigger: 20.0 });
        // No value lost.
        let equity: Vec<f64> = r.equity_curve.iter().map(|p| p.equity).collect();
        assert_eq!(equity, vec![10_000.0; 4]);
    }

    #[test]
    fn delisting_closes_position_and_stops_the_ticker() {
        use crate::data::{CorporateAction, CorporateActionKind};
        let calls = RefCell::new(0);
        let rule = FnPay(|ctx: &mut Ctx| {
            *calls.borrow_mut() += 1;
            if ctx.series().len() == 1 {
                ctx.buy(10.0);
                let limit = OrderKind::Limit { price: 1.0 };
                ctx.submit(Order::new(ctx.ticker(), Side::Buy, limit, 1.0));
            }
            pass()
        });
        let bars = (0..5).map(|d| flat(d, 10.0)).collect();
        let mut e = engine(config(vec!["A"]), rule, vec![("A", bars)]);
        e.add_corporate_actions(
            "A",
            vec![CorporateAction {
                timestamp: 3 * DAY,
                kind: CorporateActionKind::Delisting { price: Some(4.0) },
            }],
        )
        .unwrap();
        let r = e.run().unwrap();
        assert!(!r.portfolio.holds(TickerId(0)));
        let last = r.fills.last().unwrap();
        assert_eq!((last.price, last.timestamp), (4.0, 3 * DAY));
        assert_eq!(r.unfilled[0].reason, UnfilledReason::Delisted);
        assert_eq!(*calls.borrow(), 3, "no rule call from the delisting on");
        assert_eq!(r.trades[0].exit_time, Some(3 * DAY));
    }

    #[test]
    fn invalid_corporate_action_is_a_setup_error() {
        use crate::data::{CorporateAction, CorporateActionKind};
        let rule = FnPay(|_: &mut Ctx| pass());
        let mut e = engine(config(vec!["A"]), rule, vec![("A", vec![flat(0, 1.0)])]);
        e.add_corporate_actions(
            "A",
            vec![CorporateAction {
                timestamp: 0,
                kind: CorporateActionKind::Split { ratio: 0.0 },
            }],
        )
        .unwrap();
        assert_eq!(
            e.run(),
            Err(SetupError::InvalidCorporateAction {
                ticker: "A",
                timestamp: 0
            })
        );
    }

    // --- Sweep --------------------------------------------------------------

    #[cfg(feature = "parallel")]
    #[test]
    fn sweep_matches_individual_runs() {
        use crate::indicator::{Indicator, Source, average::Sma};
        let build = |&p: &usize| {
            Source::Close
                .above(Sma::new(p))
                .then(FnPay(|ctx: &mut Ctx| {
                    if !ctx.portfolio().holds(ctx.ticker()) {
                        ctx.buy(1.0);
                    }
                    pass()
                }))
        };
        let bars = || -> Vec<Bar> {
            (0..200)
                .map(|d| flat(d, 100.0 + (d as f64 * 0.1).sin() * 10.0))
                .collect()
        };
        let e = engine(config(vec!["A"]), build(&5), vec![("A", bars())]);
        let periods = [5, 10, 30];
        let results = e.sweep(&periods, build);
        assert_eq!(results.len(), 3);
        for (p, result) in periods.iter().zip(&results) {
            let alone = engine(config(vec!["A"]), build(p), vec![("A", bars())]);
            assert_eq!(result.as_ref().unwrap(), &alone.run().unwrap());
        }
        // A rule reading an unknown ticker fails on its own.
        let bad = e.sweep(&[0], |_| {
            Source::Close
                .of("TYPO")
                .above(1.0)
                .then(FnPay(|_: &mut Ctx| pass()))
        });
        assert_eq!(bad[0], Err(SetupError::UnknownTicker("TYPO".into())));
    }

    // --- Cross-exchange visibility, sessions --------------------------------

    #[test]
    fn rules_only_see_bars_complete_by_their_own_close() {
        // Same daily slot: EU opens 08:00 UTC, US 14:30 UTC (so it closes later).
        let seen = RefCell::new(Vec::new());
        let rule = FnPay(|ctx: &mut Ctx| {
            let other = ctx
                .ticker_id(if ctx.ticker_name() == "EU" {
                    "US"
                } else {
                    "EU"
                })
                .unwrap();
            seen.borrow_mut()
                .push((ctx.ticker_name(), ctx.series_of(other).len()));
            pass()
        });
        let eu = vec![test_bar(8 * 3_600, 1.0, 1.0, 1.0, 1.0)];
        let us = vec![test_bar(14 * 3_600 + 1_800, 1.0, 1.0, 1.0, 1.0)];
        engine(config(vec!["EU", "US"]), rule, vec![("EU", eu), ("US", us)])
            .run()
            .unwrap();
        // EU does not see the US bar of its day; US sees the EU one.
        assert_eq!(*seen.borrow(), vec![("EU", 0), ("US", 1)]);
    }

    #[test]
    fn of_respects_completion_time() {
        use crate::indicator::{Indicator, Source};
        let rule = Source::Close
            .of("US")
            .above(0.0)
            .then(FnPay(|ctx: &mut Ctx| {
                ctx.buy(1.0);
                pass()
            }));
        // One day each: EU's rule on day 0 cannot use the US close of day 0.
        let eu = vec![
            test_bar(8 * 3_600, 1.0, 1.0, 1.0, 1.0),
            test_bar(DAY + 8 * 3_600, 1.0, 1.0, 1.0, 1.0),
        ];
        let us = vec![
            test_bar(52_200, 1.0, 1.0, 1.0, 1.0),
            test_bar(DAY + 52_200, 1.0, 1.0, 1.0, 1.0),
        ];
        let cfg = config(vec!["EU"]).with_references(vec!["US"]);
        let r = engine(cfg, rule, vec![("EU", eu), ("US", us)])
            .run()
            .unwrap();
        // Only day 1 sees a US value (day 0's), and its order never fills.
        assert_eq!(r.open_orders.len(), 1);
        assert!(r.unfilled.is_empty());
    }

    #[test]
    fn session_offset_aligns_sydney_with_new_york() {
        use time::UtcOffset;
        let seen = RefCell::new(Vec::new());
        let rule = FnPay(|ctx: &mut Ctx| {
            seen.borrow_mut().push((ctx.ticker_name(), ctx.timestamp()));
            pass()
        });
        let day = 10 * DAY;
        let sydney = vec![test_bar(day - 3_600, 1.0, 1.0, 1.0, 1.0)]; // 23:00 UTC the day before
        let new_york = vec![test_bar(day + 52_200, 1.0, 1.0, 1.0, 1.0)];
        let cfg = config(vec!["AX", "US"])
            .with_session_offset("AX", UtcOffset::from_hms(10, 0, 0).unwrap())
            .with_session_offset("US", UtcOffset::from_hms(-5, 0, 0).unwrap());
        engine(cfg, rule, vec![("AX", sydney), ("US", new_york)])
            .run()
            .unwrap();
        assert_eq!(*seen.borrow(), vec![("AX", day), ("US", day)]);
    }

    // --- Names, dates, markets ------------------------------------------------

    #[test]
    fn names_are_interned_and_dynamic_names_work() {
        use crate::backtest::config::intern;
        let name = String::from("DYN");
        assert!(std::ptr::eq(intern(&name), intern("DYN")));
        let names: Vec<String> = vec!["X".into(), "Y".into()];
        let cfg = config(vec![]);
        let cfg = Config::new(names, cfg.fee, cfg.date_range, cfg.interval);
        assert_eq!(cfg.tickers(), &["X", "Y"]);
    }

    #[test]
    fn empty_date_range_is_an_error() {
        let t = OffsetDateTime::from_unix_timestamp(DAY).unwrap();
        let err = DateRange::new(t, t).unwrap_err();
        assert_eq!((err.start, err.end), (t, t));
        assert!(err.to_string().contains("empty date range"));
    }

    #[test]
    fn of_is_computed_once_for_all_tickers() {
        use crate::indicator::{Indicator, Market, Memo, Series, average::Sma, cached_history};
        let bars = |p: f64| -> Vec<Bar> { (0..30).map(|d| flat(d, p + d as f64)).collect() };
        let names = ["A", "B", "SPY"];
        let data = vec![bars(1.0), bars(2.0), bars(400.0)];
        let memos: Vec<Memo> = (0..3).map(|_| Memo::default()).collect();
        let market = Market::new(&names, &data).with_memos(&memos);
        let spy_sma = Sma::new(5).of("SPY");
        for k in 0..2 {
            let series: Series = market.series(TickerId(k)).unwrap();
            let h = cached_history(&spy_sma, &series);
            assert_eq!(h.last().copied().flatten(), Some(400.0 + 27.0));
        }
        // SPY's SMA and close live in SPY's memo once, shared by A and B.
        assert_eq!(format!("{:?}", memos[2]), "Memo { entries: 2 }");
        assert_eq!(
            spy_sma.value_in(&market.series(TickerId(0)).unwrap()),
            Some(427.0)
        );
    }

    // --- Sweep with configs -------------------------------------------------

    #[cfg(feature = "parallel")]
    #[test]
    fn sweep_with_varies_costs_but_not_data() {
        let rule = || {
            FnPay(|ctx: &mut Ctx| {
                if ctx.series().len() == 1 {
                    ctx.buy(10.0);
                }
                pass()
            })
        };
        let bars: Vec<Bar> = (0..3).map(|d| flat(d, 10.0)).collect();
        let e = engine(config(vec!["A"]), rule(), vec![("A", bars)]);
        let fees = [0.0, 1.0, 5.0];
        let results = e.sweep_with(&fees, |&fee, config| {
            (config.with_fee(Fee(FeeKind::Constant(fee))), rule())
        });
        let cash: Vec<f64> = results
            .iter()
            .map(|r| r.as_ref().unwrap().portfolio.cash())
            .collect();
        assert_eq!(cash, vec![9_900.0, 9_899.0, 9_895.0]);
        let bad = e.sweep_with(&[()], |_, config| {
            (config.with_references(vec!["SPY"]), rule())
        });
        assert_eq!(bad[0], Err(SetupError::SweepChangesData));
    }

    // --- Quiet bars -------------------------------------------------------------

    /// Forwards everything except `idle`, so the engine calls it on every bar.
    struct Opaque<R>(R);

    impl<R: Payable> Payable for Opaque<R> {
        type State = R::State;
        fn execute(&self, ctx: &mut Ctx, state: &mut R::State) -> ControlFlow<Stop> {
            self.0.execute(ctx, state)
        }
        fn prepare(&self, series: &crate::indicator::Series<'_>, state: &mut R::State) {
            self.0.prepare(series, state);
        }
    }

    #[test]
    fn skipping_quiet_bars_changes_nothing() {
        use crate::indicator::{Indicator, Source, average::Ema, average::Sma, momentum::Rsi};
        let strategy = || {
            let entry = Source::Close
                .above(Sma::new(20))
                .and(
                    Ema::new(5)
                        .crosses_above(Ema::new(10))
                        .or(Rsi::new(7).below(40.0)),
                )
                .then(FnPay(|ctx: &mut Ctx| {
                    if !ctx.portfolio().holds(ctx.ticker()) {
                        ctx.buy(1.0);
                    }
                    pass()
                }));
            let exit = Source::Close
                .below(Sma::new(20))
                .then(FnPay(|ctx: &mut Ctx| {
                    ctx.close_position();
                    pass()
                }));
            entry.also(exit)
        };
        let data = || {
            ["A", "B", "C"]
                .iter()
                .enumerate()
                .map(|(k, &n)| {
                    let bars = (0..400)
                        .map(|d| flat(d, 100.0 + ((d + 13 * k as i64) as f64 * 0.09).sin() * 15.0))
                        .collect();
                    (n, bars)
                })
                .collect::<Vec<_>>()
        };
        let skipped = engine(config(vec!["A", "B", "C"]), strategy(), data())
            .run()
            .unwrap();
        let full = engine(config(vec!["A", "B", "C"]), Opaque(strategy()), data())
            .run()
            .unwrap();
        assert!(skipped.fills.len() > 4, "test data must trade");
        assert_eq!(skipped, full);
    }

    // --- v0.5.0 execution, fill realism, carry, excess metrics & intrabar ---

    #[test]
    fn reduce_only_cancels_second_same_bar_exit_on_margin() {
        use crate::backtest::config::Margin;
        let rule = FnPay(|ctx: &mut Ctx| {
            let day = ctx.timestamp() / DAY;
            if day == 0 {
                let entry = Order::market(ctx.ticker(), Side::Buy, 10.0);
                ctx.submit_bracket(Bracket {
                    entry,
                    take_profit: Some(OrderKind::Limit { price: 105.0 }),
                    stop_loss: Some(OrderKind::Stop { trigger: 95.0 }),
                });
            } else if day == 1 {
                // Separate non-bracket reduce_only limit exit at 105 on the same bar as TP.
                let exit = Order::new(
                    ctx.ticker(),
                    Side::Sell,
                    OrderKind::Limit { price: 105.0 },
                    10.0,
                )
                .with_reduce_only(true);
                ctx.submit(exit);
            }
            pass()
        });
        let bars = vec![
            flat(0, 100.0),
            flat(1, 100.0),
            test_bar(2 * DAY, 100.0, 106.0, 99.0, 104.0),
            flat(3, 104.0),
        ];
        let cfg = config(vec!["A"]).with_margin(Margin::reg_t());
        let r = engine(cfg, rule, vec![("A", bars)]).run().unwrap();
        // Entry filled on day 1, first exit filled on day 2, second exit rejected ReduceOnly.
        assert_eq!(r.fills.len(), 2);
        assert_eq!(r.portfolio.position(TickerId(0)).quantity(), 0.0);
        assert!(
            r.unfilled
                .iter()
                .any(|u| u.reason == UnfilledReason::ReduceOnly),
            "second same-bar exit must leave as ReduceOnly, not flip short: {:?}",
            r.unfilled
        );
    }

    #[test]
    fn reduce_only_clamps_across_volume_limit_partial_fills() {
        use crate::backtest::config::Margin;
        // test_bar volume = 1000; volume_limit 0.04 => 40 shares per bar.
        let rule = FnPay(|ctx: &mut Ctx| {
            let day = ctx.timestamp() / DAY;
            if day == 0 {
                ctx.buy(100.0);
            } else if day == 3 {
                // Position is 100 shares (filled 40 on day 1, 40 on day 2, 20 on day 3).
                // Submit two reduce_only sells: one for 100 and one for 30.
                ctx.submit(Order::market(ctx.ticker(), Side::Sell, 100.0).with_reduce_only(true));
                ctx.submit(Order::market(ctx.ticker(), Side::Sell, 30.0).with_reduce_only(true));
            }
            pass()
        });
        let bars: Vec<Bar> = (0..8).map(|d| flat(d, 10.0)).collect();
        let cfg = config(vec!["A"])
            .with_margin(Margin::reg_t())
            .with_volume_limit(0.04);
        let r = engine(cfg, rule, vec![("A", bars)]).run().unwrap();
        // Position must end flat (0), never flipping short.
        assert_eq!(r.portfolio.position(TickerId(0)).quantity(), 0.0);
        let total_sold: f64 = r
            .fills
            .iter()
            .filter(|f| f.side == Side::Sell)
            .map(|f| f.quantity)
            .sum();
        assert!((total_sold - 100.0).abs() < 1e-9);
        assert!(
            r.unfilled
                .iter()
                .any(|u| u.reason == UnfilledReason::ReduceOnly),
            "excess reduce_only quantity must leave as ReduceOnly: {:?}",
            r.unfilled
        );
    }

    #[test]
    fn gap_open_tp_beats_intrabar_stop() {
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.timestamp() / DAY == 0 {
                ctx.submit_bracket(Bracket {
                    entry: Order::market(ctx.ticker(), Side::Buy, 10.0),
                    take_profit: Some(OrderKind::Limit { price: 110.0 }),
                    stop_loss: Some(OrderKind::Stop { trigger: 95.0 }),
                });
            }
            pass()
        });
        let bars = vec![
            flat(0, 100.0),
            flat(1, 100.0),
            // Opens at 112 (above TP 110), then crashes to 90 (below stop 95).
            test_bar(2 * DAY, 112.0, 113.0, 90.0, 92.0),
            flat(3, 92.0),
        ];
        let r = engine(config(vec!["A"]), rule, vec![("A", bars)])
            .run()
            .unwrap();
        assert_eq!(r.fills.len(), 2);
        // TP filled at the gap open (112), stop was cancelled as BracketSibling.
        assert!((r.fills[1].price - 112.0).abs() < 1e-9);
        assert!(
            r.unfilled
                .iter()
                .any(|u| u.reason == UnfilledReason::BracketSibling)
        );
    }

    #[test]
    fn intrabar_tp_cannot_fund_open_buy() {
        // Start with 1000 cash. Buy 10 shares of A at 100 (0 cash left).
        // On day 2, A has an intrabar TP limit sell at 105 (open 100, high 106),
        // and B has a market buy at open for 1000.
        // Market buy at open (class 1) runs BEFORE intrabar TP sell (class 3),
        // so B cannot use afternoon proceeds from A.
        let rule = FnPay(|ctx: &mut Ctx| {
            let day = ctx.timestamp() / DAY;
            match (ctx.ticker_name(), day) {
                ("A", 0) => {
                    ctx.submit_bracket(Bracket {
                        entry: Order::market(ctx.ticker(), Side::Buy, 10.0),
                        take_profit: Some(OrderKind::Limit { price: 105.0 }),
                        stop_loss: None,
                    });
                }
                ("B", 1) => {
                    ctx.buy(10.0);
                }
                _ => {}
            }
            pass()
        });
        let a = vec![
            flat(0, 100.0),
            flat(1, 100.0),
            test_bar(2 * DAY, 100.0, 106.0, 99.0, 105.0),
        ];
        let b = vec![flat(0, 100.0), flat(1, 100.0), flat(2, 100.0)];
        let cfg = config(vec!["A", "B"]).with_cash(1_000.0);
        let r = engine(cfg, rule, vec![("A", a), ("B", b)]).run().unwrap();
        assert!(
            r.unfilled
                .iter()
                .any(|u| u.order.ticker == TickerId(1)
                    && u.reason == UnfilledReason::InsufficientFunds),
            "open buy on B must be rejected before intrabar TP on A fills: {:?}",
            r.unfilled
        );
        assert_eq!(r.portfolio.position(TickerId(1)).quantity(), 0.0);
    }

    #[test]
    fn short_cover_frees_margin_for_new_short() {
        use crate::backtest::config::Margin;
        // Start with 1000 cash, Reg T initial=0.5 (max gross exposure 2000).
        // Day 0: short 19 shares of A at 100 (exposure 1900).
        // Day 1: submit market buy to cover A (reduces_position=true -> class 0)
        //        and market sell to short 19 shares of B (reduces_position=false -> class 1).
        // Covering A frees margin so shorting B succeeds!
        let rule = FnPay(|ctx: &mut Ctx| {
            let day = ctx.timestamp() / DAY;
            match (ctx.ticker_name(), day) {
                ("A", 0) => _ = ctx.sell(19.0),
                ("B", 1) => _ = ctx.sell(19.0), // submitted first in ticker order if B listed first
                ("A", 1) => _ = ctx.buy(19.0),
                _ => {}
            }
            pass()
        });
        let a = vec![flat(0, 100.0), flat(1, 100.0), flat(2, 100.0)];
        let b = vec![flat(0, 100.0), flat(1, 100.0), flat(2, 100.0)];
        // List B before A so B's short sell has a lower book index than A's cover buy.
        let cfg = config(vec!["B", "A"])
            .with_cash(1_000.0)
            .with_margin(Margin::reg_t());
        let r = engine(cfg, rule, vec![("B", b), ("A", a)]).run().unwrap();
        assert!(
            r.unfilled.is_empty(),
            "unexpected unfilled: {:?}",
            r.unfilled
        );
        assert_eq!(r.portfolio.position(TickerId(1)).quantity(), 0.0);
        assert_eq!(r.portfolio.position(TickerId(0)).quantity(), -19.0);
    }

    #[test]
    fn bracket_stop_triggers_on_entry_bar_market_and_limit() {
        // Case 1: Market entry at open=100, low=94 breaches stop=95 on the entry bar.
        let market_rule = FnPay(|ctx: &mut Ctx| {
            if ctx.timestamp() / DAY == 0 {
                ctx.submit_bracket(Bracket {
                    entry: Order::market(ctx.ticker(), Side::Buy, 10.0),
                    take_profit: Some(OrderKind::Limit { price: 110.0 }),
                    stop_loss: Some(OrderKind::Stop { trigger: 95.0 }),
                });
            }
            pass()
        });
        let bars_m = vec![
            flat(0, 100.0),
            test_bar(DAY, 100.0, 102.0, 94.0, 98.0),
            flat(2, 105.0),
        ];
        let r_m = engine(config(vec!["A"]), market_rule, vec![("A", bars_m)])
            .run()
            .unwrap();
        assert_eq!(r_m.fills.len(), 2);
        assert_eq!(r_m.fills[0].timestamp, DAY);
        assert_eq!(r_m.fills[1].timestamp, DAY);
        assert!((r_m.fills[1].price - 95.0).abs() < 1e-9);
        assert_eq!(r_m.portfolio.position(TickerId(0)).quantity(), 0.0);

        // Case 2: Limit entry at 99 (open=100, low=94), stop=95 breaches on entry bar.
        let limit_rule = FnPay(|ctx: &mut Ctx| {
            if ctx.timestamp() / DAY == 0 {
                ctx.submit_bracket(Bracket {
                    entry: Order::new(
                        ctx.ticker(),
                        Side::Buy,
                        OrderKind::Limit { price: 99.0 },
                        10.0,
                    ),
                    take_profit: Some(OrderKind::Limit { price: 110.0 }),
                    stop_loss: Some(OrderKind::Stop { trigger: 95.0 }),
                });
            }
            pass()
        });
        let bars_l = vec![
            flat(0, 100.0),
            test_bar(DAY, 100.0, 102.0, 94.0, 98.0),
            flat(2, 105.0),
        ];
        let r_l = engine(config(vec!["A"]), limit_rule, vec![("A", bars_l)])
            .run()
            .unwrap();
        assert_eq!(r_l.fills.len(), 2);
        assert_eq!(r_l.fills[0].timestamp, DAY);
        assert!((r_l.fills[0].price - 99.0).abs() < 1e-9);
        assert_eq!(r_l.fills[1].timestamp, DAY);
        assert!((r_l.fills[1].price - 95.0).abs() < 1e-9);
        assert_eq!(r_l.portfolio.position(TickerId(0)).quantity(), 0.0);
    }

    #[test]
    fn bracket_tp_skipped_on_limit_entry_bar() {
        // Limit buy at 99 on a bar with open=100, high=106, low=98, close=105.
        // Path is ambiguous (high could have occurred before low), so TP at 104
        // must NOT fill on the entry bar; it waits until day 2.
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.timestamp() / DAY == 0 {
                ctx.submit_bracket(Bracket {
                    entry: Order::new(
                        ctx.ticker(),
                        Side::Buy,
                        OrderKind::Limit { price: 99.0 },
                        10.0,
                    ),
                    take_profit: Some(OrderKind::Limit { price: 104.0 }),
                    stop_loss: Some(OrderKind::Stop { trigger: 95.0 }),
                });
            }
            pass()
        });
        let bars = vec![
            flat(0, 100.0),
            test_bar(DAY, 100.0, 106.0, 98.0, 105.0),
            test_bar(2 * DAY, 103.0, 105.0, 102.0, 104.5),
        ];
        let r = engine(config(vec!["A"]), rule, vec![("A", bars)])
            .run()
            .unwrap();
        assert_eq!(r.fills.len(), 2);
        assert_eq!(r.fills[0].timestamp, DAY);
        assert_eq!(r.fills[1].timestamp, 2 * DAY);
        assert!((r.fills[1].price - 104.0).abs() < 1e-9);
    }

    #[test]
    fn limit_penetration_rejects_bare_touch() {
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.timestamp() / DAY == 0 {
                ctx.submit(Order::new(
                    ctx.ticker(),
                    Side::Buy,
                    OrderKind::Limit { price: 100.0 },
                    10.0,
                ));
            }
            pass()
        });
        let bars = vec![
            flat(0, 102.0),
            // Bare touch at 100.0 (low=100.0): rejected when penetration=0.005 (needs <= 99.5).
            test_bar(DAY, 102.0, 103.0, 100.0, 101.0),
            // Penetrates to 99.4 <= 99.5: fills at limit price 100.0.
            test_bar(2 * DAY, 101.0, 102.0, 99.4, 101.0),
        ];
        let cfg = config(vec!["A"]).with_limit_penetration(0.005);
        let r = engine(cfg, rule, vec![("A", bars)]).run().unwrap();
        assert_eq!(r.fills.len(), 1);
        assert_eq!(r.fills[0].timestamp, 2 * DAY);
        assert!((r.fills[0].price - 100.0).abs() < 1e-9);
    }

    #[test]
    fn gap_through_limit_applies_slippage() {
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.timestamp() / DAY == 0 {
                ctx.submit(Order::new(
                    ctx.ticker(),
                    Side::Buy,
                    OrderKind::Limit { price: 100.0 },
                    10.0,
                ));
            }
            pass()
        });
        let bars = vec![
            flat(0, 102.0),
            // Gaps open to 90.0 <= 100.0: marketable at open, slips by 1% -> 90.9.
            test_bar(DAY, 90.0, 95.0, 89.0, 94.0),
        ];
        let cfg = config(vec!["A"]).with_slippage(0.01);
        let r = engine(cfg, rule, vec![("A", bars)]).run().unwrap();
        assert_eq!(r.fills.len(), 1);
        assert!((r.fills[0].price - 90.9).abs() < 1e-9);
    }

    #[test]
    fn stop_limit_slips_and_rests_if_slip_breaches_limit() {
        // Sell StopLimit: trigger=95, limit=94.5. Slippage=1% -> slipped trigger = 94.05 < 94.5!
        // Must NOT fill on day 1; sets triggered=Some(94.5) and rests as limit for day 2.
        let rule = FnPay(|ctx: &mut Ctx| {
            let day = ctx.timestamp() / DAY;
            if day == 0 {
                ctx.buy(10.0);
            } else if day == 1 {
                ctx.submit(Order::new(
                    ctx.ticker(),
                    Side::Sell,
                    OrderKind::StopLimit {
                        trigger: 95.0,
                        price: 94.5,
                    },
                    10.0,
                ));
            }
            pass()
        });
        let bars = vec![
            flat(0, 100.0),
            flat(1, 100.0),
            // Day 2: triggers stop at 95, slipped = 94.05 < 94.5 -> rests as limit at 94.5.
            test_bar(2 * DAY, 99.0, 99.5, 93.0, 93.5),
            // Day 3: bounces to 95.0 -> fills resting sell limit at 94.5 (passive, no slip).
            test_bar(3 * DAY, 93.5, 95.0, 93.0, 94.8),
        ];
        let cfg = config(vec!["A"]).with_slippage(0.01);
        let r = engine(cfg, rule, vec![("A", bars)]).run().unwrap();
        assert_eq!(r.fills.len(), 2);
        assert_eq!(r.fills[1].timestamp, 3 * DAY);
        assert!((r.fills[1].price - 94.5).abs() < 1e-9);
    }

    #[test]
    fn carry_excludes_spot_short_proceeds_and_ignores_derivatives() {
        use crate::backtest::config::Margin;
        // Case 1 (Spot): equity=100, buy 150 of L, short 50 of S => cash = 0,
        // spot_short_mv = 50, interest_base = 0 - 50 = -50.
        // Over 1 year at 10% interest_rate, interest charged = 5.0!
        let spot_rule = FnPay(|ctx: &mut Ctx| {
            if ctx.timestamp() / DAY == 0 {
                match ctx.ticker_name() {
                    "L" => _ = ctx.buy(15.0), // 150
                    "S" => _ = ctx.sell(5.0), // 50 short
                    _ => {}
                }
            }
            pass()
        });
        let l_bars = vec![flat(0, 10.0), flat(1, 10.0), flat(366, 10.0)];
        let s_bars = vec![flat(0, 10.0), flat(1, 10.0), flat(366, 10.0)];
        let margin = Margin::reg_t().with_interest_rate(0.10);
        let cfg = config(vec!["L", "S"]).with_cash(100.0).with_margin(margin);
        let r = engine(cfg, spot_rule, vec![("L", l_bars), ("S", s_bars)])
            .run()
            .unwrap();
        // Interest accrued between day 1 and day 366 (365 days): 50 * 0.10 * 365 / 365.25.
        let expected_interest = 50.0 * 0.10 * (365.0 / 365.25);
        assert!(
            (r.portfolio.cash() + expected_interest).abs() < 1e-6,
            "expected cash ≈ -{expected_interest}, got {}",
            r.portfolio.cash()
        );

        // Case 2 (Derivative): shorting a future does NOT add sale proceeds to cash,
        // so interest_base stays equal to cash (100 > 0) and 0 margin interest is charged.
        #[cfg(feature = "futures")]
        {
            use crate::backtest::instrument::{Future, Instrument, MarginRate};
            let fut = Instrument::Future(Future {
                multiplier: 1.0,
                initial: MarginRate::PerContract(10.0),
                maintenance: MarginRate::PerContract(5.0),
            });
            let fut_rule = FnPay(|ctx: &mut Ctx| {
                if ctx.timestamp() / DAY == 0 {
                    ctx.sell(5.0);
                }
                pass()
            });
            let f_bars = vec![flat(0, 10.0), flat(1, 10.0), flat(366, 10.0)];
            let cfg_f = config(vec!["F"])
                .with_cash(100.0)
                .with_margin(margin)
                .with_instrument("F", fut);
            let r_f = engine(cfg_f, fut_rule, vec![("F", f_bars)]).run().unwrap();
            assert!(
                (r_f.portfolio.cash() - 100.0).abs() < 1e-9,
                "derivative short must not trigger spot-short margin interest, cash = {}",
                r_f.portfolio.cash()
            );
        }
    }

    #[test]
    fn idle_cash_earning_variable_rate_has_zero_excess_sharpe() {
        use crate::metrics::Metrics;
        // 100% idle cash earning a time-varying ^IRX rate across weekdays & 3-day weekends.
        let mut a_bars = Vec::new();
        let mut irx_bars = Vec::new();
        let mut day = 0_i64;
        for step in 0..120 {
            // Simulate trading calendar: 5 weekdays then skip 2 weekend days.
            if step > 0 && step % 5 == 0 {
                day += 3;
            } else if step > 0 {
                day += 1;
            }
            a_bars.push(flat(day, 100.0));
            // Variable rate from 2.0% to 5.5%.
            let rate_pct = 2.0 + 3.5 * ((step as f64) / 120.0);
            irx_bars.push(flat(day, rate_pct));
        }
        let cfg = config(vec!["A"]).with_cash_rate(Rate::series("^IRX", 0.0, 0.0));
        let r = engine(
            cfg,
            FnPay(|_: &mut Ctx| pass()),
            vec![("A", a_bars), ("^IRX", irx_bars)],
        )
        .run()
        .unwrap();
        assert!(r.portfolio.cash() > 10_000.0, "cash must earn interest");
        let m = Metrics::compute_excess(&r);
        assert!(m.cagr > 0.01, "nominal CAGR must reflect cash interest");
        assert_eq!(m.sharpe, 0.0, "idle cash excess Sharpe must be 0");
        assert_eq!(m.sortino, 0.0, "idle cash excess Sortino must be 0");
        assert_eq!(m.excess_cagr, 0.0, "idle cash excess CAGR must be 0");
        assert!(
            r.excess_returns().iter().all(|&x| x == 0.0),
            "every idle cash excess return must be 0"
        );
    }

    #[test]
    fn intrabar_fill_resolves_tp_before_stop_on_cash_account() {
        let rule = FnPay(|ctx: &mut Ctx| {
            if ctx.timestamp() / DAY == 0 {
                ctx.submit_bracket(Bracket {
                    entry: Order::market(ctx.ticker(), Side::Buy, 10.0),
                    take_profit: Some(OrderKind::Limit { price: 105.0 }),
                    stop_loss: Some(OrderKind::Stop { trigger: 95.0 }),
                });
            }
            pass()
        });
        let daily = vec![
            flat(0, 100.0),
            flat(1, 100.0),
            // Day 2 coarse bar touches BOTH TP (105) and Stop (95).
            test_bar(2 * DAY, 100.0, 106.0, 94.0, 95.0),
            flat(3, 95.0),
        ];
        // Finer H1 bars on Day 2: hour 1 rallies to 106 (hits TP 105 first),
        // hour 2 crashes to 94 (hits stop 95 later).
        let hourly = vec![
            test_bar(2 * DAY + 3_600, 100.0, 106.0, 99.0, 105.0),
            test_bar(2 * DAY + 7_200, 105.0, 105.0, 94.0, 95.0),
        ];
        // Cash account (no margin): intrabar must STILL resolve TP before stop!
        let cfg = config(vec!["A"]).with_intrabar(Interval::H1);
        let mut e = engine(cfg, rule, vec![("A", daily)]);
        e.add_intrabar_data("A", hourly).unwrap();
        let r = e.run().unwrap();
        assert_eq!(r.fills.len(), 2);
        assert!(
            (r.fills[1].price - 105.0).abs() < 1e-9,
            "expected TP fill at 105 via intrabar, got {}",
            r.fills[1].price
        );
        assert!(
            r.unfilled
                .iter()
                .any(|u| u.reason == UnfilledReason::BracketSibling)
        );
    }

    #[test]
    fn fast_market_fill_and_block_active_match_general_path_bit_exact() {
        use crate::indicator::{Indicator, Source, average::Ema, average::Sma, momentum::Rsi};
        use crate::rule::Rule;

        // 150 bars crosses two 64-bar blocks plus a 22-bar partial tail block.
        let make_bars = |offset: f64| -> Vec<Bar> {
            (0..150)
                .map(|d| {
                    let c = 50.0
                        + offset
                        + ((d as f64) * 0.23 + offset).sin() * 15.0
                        + (d as f64) * 0.1;
                    let o = c * 0.995;
                    let h = c.max(o) * 1.01;
                    let l = c.min(o) * 0.99;
                    test_bar(d * DAY, o, h, l, c)
                })
                .collect()
        };

        // Strategy mixes static block-transposed signals (`Then`) with buys,
        // partial sells, full sells, insufficient-cash buys, and invalid sells.
        #[derive(Clone, Copy)]
        struct StressTrader;
        impl Payable for StressTrader {
            type State = ();
            fn execute(&self, ctx: &mut Ctx<'_>, _: &mut ()) -> ControlFlow<Stop> {
                let t = ctx.ticker();
                let q = ctx.portfolio().position(t).quantity();
                let day = ctx.timestamp() / DAY;
                if q > 0.0 {
                    if day % 3 == 0 {
                        ctx.sell((q / 2.0).floor().max(1.0));
                    } else {
                        ctx.sell(q);
                    }
                    // Also test a second sell on the same slot exceeding held.
                    if day % 7 == 0 {
                        ctx.sell(100.0);
                    }
                } else {
                    ctx.buy(15.0);
                    if day % 11 == 0 {
                        // Forces InsufficientFunds on cash account (<= bar volume 1000).
                        ctx.buy(900.0);
                    }
                }
                pass()
            }
        }

        let rule = Source::Close
            .above(Sma::new(10))
            .or(Rsi::new(7).below(40.0))
            .and(Ema::new(5).above(Ema::new(12)).not().not())
            .then(StressTrader);

        let bars_a = make_bars(0.0);
        let bars_b = make_bars(5.0);
        let bars_c = make_bars(10.0);

        let cfg_fast = config(vec!["A", "B", "C"])
            .with_cash(2_500.0)
            .with_slippage(0.001)
            .with_fee(Fee(FeeKind::Percentage(0.001)));
        // Setting volume_limit(1.0) bypasses `fill_market_fast` while allowing
        // full fills (bar volume = 1000 >= max order quantity = 15).
        let cfg_general = cfg_fast.clone().with_volume_limit(1.0);

        let r_fast = engine(
            cfg_fast.clone(),
            rule,
            vec![
                ("A", bars_a.clone()),
                ("B", bars_b.clone()),
                ("C", bars_c.clone()),
            ],
        )
        .run()
        .unwrap();
        let r_general = engine(
            cfg_general,
            rule,
            vec![
                ("A", bars_a.clone()),
                ("B", bars_b.clone()),
                ("C", bars_c.clone()),
            ],
        )
        .run()
        .unwrap();

        assert!(!r_fast.fills.is_empty());
        assert!(!r_fast.unfilled.is_empty());
        assert!(!r_fast.trades.is_empty());
        assert_eq!(r_fast.equity_curve, r_general.equity_curve);
        assert_eq!(r_fast.fills, r_general.fills);
        assert_eq!(r_fast.trades, r_general.trades);
        assert_eq!(r_fast.unfilled, r_general.unfilled);
        assert_eq!(r_fast.portfolio, r_general.portfolio);

        // Also verify with a mid-block delisting (switches aligned -> delisted).
        let mut e_delist_fast = engine(
            cfg_fast.clone(),
            rule,
            vec![
                ("A", bars_a.clone()),
                ("B", bars_b.clone()),
                ("C", bars_c.clone()),
            ],
        );
        e_delist_fast
            .add_corporate_actions(
                "B",
                vec![CorporateAction {
                    timestamp: 80 * DAY,
                    kind: CorporateActionKind::Delisting { price: None },
                }],
            )
            .unwrap();
        let mut e_delist_gen = engine(
            cfg_fast.with_volume_limit(1.0),
            rule,
            vec![("A", bars_a), ("B", bars_b), ("C", bars_c)],
        );
        e_delist_gen
            .add_corporate_actions(
                "B",
                vec![CorporateAction {
                    timestamp: 80 * DAY,
                    kind: CorporateActionKind::Delisting { price: None },
                }],
            )
            .unwrap();
        let rd_fast = e_delist_fast.run().unwrap();
        let rd_gen = e_delist_gen.run().unwrap();
        assert_eq!(rd_fast.equity_curve, rd_gen.equity_curve);
        assert_eq!(rd_fast.fills, rd_gen.fills);
        assert_eq!(rd_fast.trades, rd_gen.trades);
        assert_eq!(rd_fast.portfolio, rd_gen.portfolio);
    }
}
