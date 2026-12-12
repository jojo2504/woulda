//! Technical indicators, and rules that compare them.
//!
//! Indicators are grouped by what they measure:
//!
//! | Module | Indicators |
//! |---|---|
//! | [`average`] | SMA, EMA, WMA, HMA, DEMA, TEMA, KAMA, ALMA |
//! | [`trend`] | ADX, Parabolic SAR, SuperTrend, Ichimoku, Aroon, Vortex, linear regression |
//! | [`momentum`] | RSI, MACD, Stochastic, Stochastic RSI, ROC, CCI, Williams %R, TRIX, TSI, Ultimate, Awesome, Elder ray |
//! | [`volatility`] | ATR, standard deviation, Bollinger, Keltner, Donchian |
//! | [`volume`] | OBV, MFI, VWAP, A/D line, Chaikin money flow, Chaikin oscillator, force index, ease of movement |
//! | [`price`] | pivot points, Heikin Ashi, ZigZag |
//!
//! An [`Indicator`] reads a bar series and returns its value at the last bar.
//! Indicators are stateless: each call recomputes from `series`, so one
//! indicator gives correct values for every ticker.
//!
//! Indicators compose:
//!
//! ```ignore
//! Source::Close.above(Sma::new(200))                 // compare two indicators
//! Sma::new(10).on(Rsi::default())                    // indicator of an indicator
//! Ema::new(12).minus(Ema::new(26))                   // arithmetic
//! Bollinger::default().map(move |b| b.upper * k)     // closures may capture
//! Macd::default().map(|m| m.macd)
//!     .crosses_above(Macd::default().map(|m| m.signal))
//! ```
//!
//! # Writing your own indicator
//!
//! Implement [`Indicator::value`]. It receives every bar up to now, with
//! every field readable through [`BarData`]. The other methods have
//! working defaults. Override [`Indicator::history`] (and
//! [`Indicator::tail`]) when your indicator naturally computes all bars in
//! one pass, such as a running average: nesting it then stays fast.
//!
//! # Performance
//!
//! Before a run, the engine calls [`Rule::prepare`](crate::rule::Rule::prepare)
//! once per ticker. Comparison rules use it to compute each side's
//! [`history`](Indicator::history) once, into a [`Column`]; every bar then
//! reads its value in O(1). Use a [`Column`] in your own rules the same way.

pub mod average;
pub mod calendar;
pub mod momentum;
pub mod price;
pub mod session;
pub mod signal;
pub mod transform;
pub mod trend;
pub mod volatility;
pub mod volume;

use std::any::Any;
use std::collections::HashMap;
use std::fmt;
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::Deref;
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use crate::backtest::Ctx;
use crate::backtest::config::{Ticker, TickerId};
use crate::data::{Bar, BarData};
use crate::rule::State;
use signal::{Above, Below, CrossesAbove, CrossesBelow};

/// Which value of a bar an indicator reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Source {
    /// Opening price.
    Open,
    /// Highest price.
    High,
    /// Lowest price.
    Low,
    /// Closing price.
    #[default]
    Close,
    /// Close adjusted for splits and dividends.
    AdjClose,
    /// Traded volume.
    Volume,
    /// `(high + low) / 2`.
    Median,
    /// `(high + low + close) / 3`.
    Typical,
}

impl Source {
    /// Reads this value from `bar`.
    pub fn read(self, bar: &Bar) -> f64 {
        match self {
            Source::Open => bar.open(),
            Source::High => bar.high(),
            Source::Low => bar.low(),
            Source::Close => bar.close(),
            Source::AdjClose => bar.adjclose(),
            Source::Volume => bar.volume() as f64,
            Source::Median => (bar.high() + bar.low()) / 2.0,
            Source::Typical => (bar.high() + bar.low() + bar.close()) / 3.0,
        }
    }

    /// Reads this value from every bar of `series`.
    pub fn values(self, series: &[Bar]) -> Vec<f64> {
        series.iter().map(|b| self.read(b)).collect()
    }
}

/// Every ticker's bars in a run, for indicators that read other tickers
/// (see [`Indicator::of`]).
#[derive(Debug, Clone, Copy)]
pub struct Market<'a> {
    names: &'a [Ticker],
    data: &'a [Vec<Bar>],
    memos: &'a [Memo],
}

impl<'a> Market<'a> {
    /// A market of `names[i]` with bars `data[i]`. The engine builds one
    /// for every run; build your own to test indicators that read other
    /// tickers:
    ///
    /// ```
    /// use woulda::indicator::{Indicator, Market, Source};
    /// # use woulda::data::{Bar, BarData};
    /// # struct C(i64, f64);
    /// # impl BarData for C {
    /// #     fn timestamp(&self) -> i64 { self.0 }
    /// #     fn open(&self) -> f64 { self.1 } fn high(&self) -> f64 { self.1 }
    /// #     fn low(&self) -> f64 { self.1 } fn close(&self) -> f64 { self.1 }
    /// #     fn adjclose(&self) -> f64 { self.1 } fn volume(&self) -> u64 { 0 }
    /// # }
    /// # let bars = |p: f64| -> Vec<Bar> { (0..3).map(|d| C(d * 86_400, p).to_bar()).collect() };
    /// let names = ["AAPL", "SPY"];
    /// let data = vec![bars(10.0), bars(400.0)];
    /// let market = Market::new(&names, &data);
    /// let aapl = market.series(market.id("AAPL").unwrap()).unwrap();
    /// assert_eq!(Source::Close.of("SPY").value_in(&aapl), Some(400.0));
    /// ```
    pub fn new(names: &'a [Ticker], data: &'a [Vec<Bar>]) -> Self {
        Self {
            names,
            data,
            memos: &[],
        }
    }

    /// Shares computations through `memos[i]` for ticker `i`.
    pub fn with_memos(mut self, memos: &'a [Memo]) -> Self {
        self.memos = memos;
        self
    }

    /// Id of a ticker symbol, if the run has it.
    pub fn id(&self, name: &str) -> Option<TickerId> {
        self.names.iter().position(|&n| n == name).map(TickerId)
    }

    /// Symbol of a ticker id, if the run has it.
    pub fn name(&self, ticker: TickerId) -> Option<Ticker> {
        self.names.get(ticker.0).copied()
    }

    /// Every bar of one ticker, with this market attached.
    pub fn series(&self, ticker: TickerId) -> Option<Series<'a>> {
        Some(Series {
            bars: self.data.get(ticker.0)?,
            market: Some(*self),
            memo: self.memos.get(ticker.0),
            ticker: Some(ticker),
        })
    }
}

/// One ticker's bars, plus the market they belong to when available.
///
/// Derefs to `[Bar]`, so it reads like a slice. Indicators receive it in
/// [`Indicator::history`] and pass it on to their inputs, which is how
/// [`Indicator::of`] reaches other tickers from deep inside a formula.
#[derive(Debug, Clone, Copy)]
pub struct Series<'a> {
    bars: &'a [Bar],
    market: Option<Market<'a>>,
    memo: Option<&'a Memo>,
    /// Id of the ticker in `market`, when it came from one.
    ticker: Option<TickerId>,
}

/// Fast non-cryptographic hasher for internal indicator memo tables.
#[derive(Default)]
struct FxHasher(u64);

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut h = self.0;
        while bytes.len() >= 8 {
            let chunk = u64::from_ne_bytes(bytes[..8].try_into().unwrap());
            h = (h.rotate_left(5) ^ chunk).wrapping_mul(K);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let chunk = u32::from_ne_bytes(bytes[..4].try_into().unwrap()) as u64;
            h = (h.rotate_left(5) ^ chunk).wrapping_mul(K);
            bytes = &bytes[4..];
        }
        for &b in bytes {
            h = (h.rotate_left(5) ^ u64::from(b)).wrapping_mul(K);
        }
        self.0 = h;
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
}

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

/// Histories already computed for one ticker, by [`Indicator::key`].
///
/// The engine keeps one per ticker for a whole run (and for every run of
/// a [`sweep`](crate::backtest::Engine::sweep)), so an indicator used by
/// several rules, several sweep variants, or through
/// [`of`](Indicator::of) from other tickers is computed once. Safe to share
/// between threads.
#[derive(Default)]
pub struct Memo(RwLock<FastMap<MemoKey, Arc<dyn Any + Send + Sync>>>);

/// Key into [`Memo`]. Stores `&'static str` type names directly to avoid
/// heap-allocating formatted type names on every lookup.
#[derive(Eq, Hash)]
enum MemoKey {
    Named(&'static str, String),
    Signal(&'static str, &'static str, &'static str, String),
}

impl PartialEq for MemoKey {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        #[inline]
        fn fast_str_eq(a: &'static str, b: &'static str) -> bool {
            (a.as_ptr() == b.as_ptr() && a.len() == b.len()) || a == b
        }
        match (self, other) {
            (MemoKey::Named(k1, s1), MemoKey::Named(k2, s2)) => s1 == s2 && fast_str_eq(k1, k2),
            (MemoKey::Signal(n1, a1, b1, s1), MemoKey::Signal(n2, a2, b2, s2)) => {
                s1 == s2 && fast_str_eq(n1, n2) && fast_str_eq(a1, a2) && fast_str_eq(b1, b2)
            }
            _ => false,
        }
    }
}

impl Memo {
    /// Number of cached values.
    pub fn len(&self) -> usize {
        self.0.read().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// Whether nothing is cached.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Drops every cached value.
    pub fn clear(&mut self) {
        self.0
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

impl fmt::Debug for Memo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let entries = self.0.read().unwrap_or_else(PoisonError::into_inner).len();
        f.debug_struct("Memo").field("entries", &entries).finish()
    }
}

/// History of an indicator: one value per bar, shared without copying.
pub type History<T> = Arc<Vec<Option<T>>>;

/// `indicator.history(series)`, computed once per ticker and key when the
/// series carries a [`Memo`] and the indicator has a [`key`](Indicator::key).
/// Indicators call this on their inputs instead of `history`. A hit costs
/// one key and no copy.
pub fn cached_history<I: Indicator>(indicator: &I, series: &Series<'_>) -> History<I::Output> {
    match indicator.__memo_key() {
        Some(key) => memoize_key(
            series,
            MemoKey::Named(std::any::type_name::<I>(), key),
            || indicator.history(series),
        ),
        None => Arc::new(indicator.history(series)),
    }
}

/// `compute()`, shared through the series' [`Memo`] under `(kind, key)`:
/// computed once per ticker, even when threads ask at the same time.
/// Without a memo, computed every time. `kind` must decide the value's type.
pub fn memoize<T: Send + Sync + 'static>(
    series: &Series<'_>,
    kind: &'static str,
    key: String,
    compute: impl FnOnce() -> T,
) -> Arc<T> {
    memoize_key(series, MemoKey::Named(kind, key), compute)
}

/// Like [`memoize`], for comparison signals keyed by `(op, type_a, type_b, key)`.
pub(crate) fn memoize_signal<T: Send + Sync + 'static>(
    series: &Series<'_>,
    op: &'static str,
    type_a: &'static str,
    type_b: &'static str,
    key: String,
    compute: impl FnOnce() -> T,
) -> Arc<T> {
    memoize_key(series, MemoKey::Signal(op, type_a, type_b, key), compute)
}

fn memoize_key<T: Send + Sync + 'static>(
    series: &Series<'_>,
    key: MemoKey,
    compute: impl FnOnce() -> T,
) -> Arc<T> {
    let Some(memo) = series.memo else {
        return Arc::new(compute());
    };
    // Fast path: concurrent read lock when the entry already exists.
    let slot = {
        let guard = memo.0.read().unwrap_or_else(PoisonError::into_inner);
        guard.get(&key).cloned()
    };
    let slot = match slot {
        Some(slot) => slot,
        None => memo
            .0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key)
            .or_insert_with(|| Arc::new(OnceLock::<Arc<T>>::new()))
            .clone(),
    };
    match slot.downcast::<OnceLock<Arc<T>>>() {
        Ok(slot) => Arc::clone(slot.get_or_init(|| Arc::new(compute()))),
        // `kind` / `type_id` decides the type, so this does not happen.
        Err(_) => Arc::new(compute()),
    }
}

impl<'a> Series<'a> {
    /// Bars without a market. [`Indicator::of`] gives `None` on it.
    pub fn new(bars: &'a [Bar]) -> Self {
        Self {
            bars,
            market: None,
            memo: None,
            ticker: None,
        }
    }

    /// The same series, sharing computations through `memo`.
    pub fn with_memo(mut self, memo: &'a Memo) -> Self {
        self.memo = Some(memo);
        self
    }

    /// The bars.
    pub fn bars(&self) -> &'a [Bar] {
        self.bars
    }

    /// The market, during a backtest.
    pub fn market(&self) -> Option<Market<'a>> {
        self.market
    }

    /// Id of this ticker in [`market`](Self::market) (the same as
    /// [`View::ticker`](crate::backtest::View::ticker) during the run),
    /// `None` without a market.
    pub fn ticker(&self) -> Option<TickerId> {
        self.ticker
    }
}

impl Deref for Series<'_> {
    type Target = [Bar];

    fn deref(&self) -> &[Bar] {
        self.bars
    }
}

impl<'a> From<&'a [Bar]> for Series<'a> {
    fn from(bars: &'a [Bar]) -> Self {
        Self::new(bars)
    }
}

/// Binary operation used by [`Indicator::plus`] and the other arithmetic methods.
pub type BinOp = fn(f64, f64) -> f64;

/// A value computed from a bar series.
pub trait Indicator {
    /// Value type: `f64`, or a struct for multi-line indicators.
    type Output: Copy + Send + Sync + 'static;

    /// Value at the last bar of `series`.
    /// `None` during warm-up or when the inputs hold non-finite values.
    fn value(&self, series: &[Bar]) -> Option<Self::Output>;

    /// Values at the last `n` bars, oldest first.
    /// `None` unless all `n` values are defined.
    ///
    /// Window indicators such as [`average::Sma`] read their input through this.
    /// The default calls [`value`](Indicator::value) `n` times.
    fn tail(&self, series: &[Bar], n: usize) -> Option<Vec<Self::Output>> {
        let start = series.len().checked_sub(n)?;
        (start + 1..=series.len())
            .map(|end| self.value(series.get(..end)?))
            .collect()
    }

    /// Value at every bar: element `i` is the value over `series[..=i]`.
    ///
    /// Running indicators such as [`average::Ema`] read their input through this.
    /// The default calls [`value`](Indicator::value) once per bar.
    fn history(&self, series: &Series<'_>) -> Vec<Option<Self::Output>> {
        (1..=series.len())
            .map(|end| self.value(series.get(..end)?))
            .collect()
    }

    /// Value at the last bar of a [`Series`], which may carry a [`Market`]:
    /// unlike [`value`](Indicator::value), this works for indicators that
    /// read other tickers ([`of`](Indicator::of)). Costs a full
    /// [`history`](Indicator::history).
    fn value_in(&self, series: &Series<'_>) -> Option<Self::Output> {
        self.history(series).pop().flatten()
    }

    /// Value at the bar before the last one.
    fn prev_value(&self, series: &[Bar]) -> Option<Self::Output> {
        self.value(series.split_last()?.1)
    }

    /// Identity for sharing computation: two indicators with the same key
    /// (and type) must give the same history on the same bars. `None`
    /// (the default) never shares. Built-in indicators return their
    /// `Debug` text, unless they hold a closure.
    fn key(&self) -> Option<String> {
        None
    }

    /// Internal memoization key: matches [`key`](Indicator::key) for all
    /// standard indicators, and also allows stateless (zero-sized) `Map`
    /// closures to share their history across sweep runs.
    #[doc(hidden)]
    fn __memo_key(&self) -> Option<String> {
        self.key()
    }

    /// Returns `Some(val)` if this indicator is a compile-time constant
    /// (e.g. `f64`), allowing signal packers to compare directly against a
    /// scalar without allocating a history vector.
    #[doc(hidden)]
    #[inline]
    fn __constant(&self) -> Option<Option<f64>> {
        None
    }

    /// Adds the tickers this indicator reads besides the current one (see
    /// [`of`](Indicator::of)), so a backtest can reject unknown names
    /// before it starts. Indicators with inputs must forward this call.
    fn tickers(&self, out: &mut Vec<Ticker>) {
        let _ = out;
    }

    /// This indicator computed on another ticker, e.g. a market filter
    /// `Rsi::default().of("SPY").above(50.0)`, or relative strength
    /// `Source::Close.divided_by(Source::Close.of("SPY"))`.
    ///
    /// On each bar, the value is the other ticker's value at its last bar
    /// complete by then (see [`View::series_of`](crate::backtest::View::series_of)). Only available inside a backtest, where the
    /// engine provides the [`Market`]: [`value`](Indicator::value) on plain
    /// bars gives `None`. To test outside a backtest, build a [`Market`] and
    /// use [`value_in`](Indicator::value_in). An unknown ticker gives `None` on every bar.
    /// List data-only tickers with
    /// [`Config::with_references`](crate::backtest::Config::with_references).
    fn of(self, ticker: &str) -> Of<Self>
    where
        Self: Sized,
    {
        Of {
            inner: self,
            ticker: crate::backtest::config::intern(ticker),
        }
    }

    /// Projects the output to one `f64`, e.g. `macd.map(|m| m.signal)`.
    /// The closure may capture variables.
    fn map<F>(self, f: F) -> Map<Self, F>
    where
        Self: Sized,
        F: Fn(Self::Output) -> f64,
    {
        Map { inner: self, f }
    }

    /// Combines two indicators bar by bar with `f`,
    /// e.g. `high.combine(low, |h, l| (h + l) / 2.0)`.
    fn combine<B, F>(self, other: B, f: F) -> Combine<Self, B, F>
    where
        Self: Sized + Indicator<Output = f64>,
        B: Indicator<Output = f64>,
        F: Fn(f64, f64) -> f64,
    {
        Combine {
            a: self,
            b: other,
            f,
        }
    }

    /// `self + other`.
    fn plus<B: Indicator<Output = f64>>(self, other: B) -> Combine<Self, B, BinOp>
    where
        Self: Sized + Indicator<Output = f64>,
    {
        self.combine(other, |a, b| a + b)
    }

    /// `self - other`, e.g. `Ema::new(12).minus(Ema::new(26))`.
    fn minus<B: Indicator<Output = f64>>(self, other: B) -> Combine<Self, B, BinOp>
    where
        Self: Sized + Indicator<Output = f64>,
    {
        self.combine(other, |a, b| a - b)
    }

    /// `self * other`.
    fn times<B: Indicator<Output = f64>>(self, other: B) -> Combine<Self, B, BinOp>
    where
        Self: Sized + Indicator<Output = f64>,
    {
        self.combine(other, |a, b| a * b)
    }

    /// `self / other`. Division by zero gives `None`.
    fn divided_by<B: Indicator<Output = f64>>(self, other: B) -> Combine<Self, B, BinOp>
    where
        Self: Sized + Indicator<Output = f64>,
    {
        self.combine(other, |a, b| a / b)
    }

    /// Multiplies the value by `factor`, e.g. `Sma::new(20).on(Source::Volume).scale(2.0)`.
    /// Same as `self.times(factor)`.
    fn scale(self, factor: f64) -> Combine<Self, f64, BinOp>
    where
        Self: Sized + Indicator<Output = f64>,
    {
        self.times(factor)
    }

    /// This indicator `bars` bars ago, e.g. yesterday's high
    /// `Source::High.shift(1)`. See [`transform::Shift`].
    fn shift(self, bars: usize) -> transform::Shift<Self>
    where
        Self: Sized + Indicator<Output = f64>,
    {
        transform::Shift::new(self, bars)
    }

    /// Highest value over the last `period` bars, this one included.
    /// See [`transform::Rolling`].
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    fn highest(self, period: usize) -> transform::Rolling<Self>
    where
        Self: Sized + Indicator<Output = f64>,
    {
        transform::Rolling::new(self, period, transform::Window::Highest)
    }

    /// Lowest value over the last `period` bars, this one included.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    fn lowest(self, period: usize) -> transform::Rolling<Self>
    where
        Self: Sized + Indicator<Output = f64>,
    {
        transform::Rolling::new(self, period, transform::Window::Lowest)
    }

    /// Sum over the last `period` bars, this one included.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    fn sum(self, period: usize) -> transform::Rolling<Self>
    where
        Self: Sized + Indicator<Output = f64>,
    {
        transform::Rolling::new(self, period, transform::Window::Sum)
    }

    /// A unary function of this indicator: absolute value, logarithm,
    /// square root or sign. See [`transform::UnaryOp`].
    fn apply(self, op: transform::UnaryOp) -> transform::Unary<Self>
    where
        Self: Sized + Indicator<Output = f64>,
    {
        transform::Unary::new(self, op)
    }

    /// The smaller of this and `other` on each bar.
    fn min_with<B: Indicator<Output = f64>>(self, other: B) -> transform::Pair<Self, B>
    where
        Self: Sized + Indicator<Output = f64>,
    {
        transform::Pair::new(self, other, transform::PairOp::Min)
    }

    /// The larger of this and `other` on each bar.
    fn max_with<B: Indicator<Output = f64>>(self, other: B) -> transform::Pair<Self, B>
    where
        Self: Sized + Indicator<Output = f64>,
    {
        transform::Pair::new(self, other, transform::PairOp::Max)
    }

    /// Rule: passes while `self > other`.
    fn above<B: Indicator<Output = f64>>(self, other: B) -> Above<Self, B>
    where
        Self: Sized + Indicator<Output = f64>,
    {
        Above::new(self, other)
    }

    /// Rule: passes while `self < other`.
    fn below<B: Indicator<Output = f64>>(self, other: B) -> Below<Self, B>
    where
        Self: Sized + Indicator<Output = f64>,
    {
        Below::new(self, other)
    }

    /// Rule: passes on the bar where `self` goes from `<= other` to `> other`.
    fn crosses_above<B: Indicator<Output = f64>>(self, other: B) -> CrossesAbove<Self, B>
    where
        Self: Sized + Indicator<Output = f64>,
    {
        CrossesAbove::new(self, other)
    }

    /// Rule: passes on the bar where `self` goes from `>= other` to `< other`.
    fn crosses_below<B: Indicator<Output = f64>>(self, other: B) -> CrossesBelow<Self, B>
    where
        Self: Sized + Indicator<Output = f64>,
    {
        CrossesBelow::new(self, other)
    }
}

/// A constant, e.g. the `30.0` in `rsi.below(30.0)`.
impl Indicator for f64 {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, _series: &[Bar]) -> Option<f64> {
        finite(*self)
    }

    fn tail(&self, series: &[Bar], n: usize) -> Option<Vec<f64>> {
        if n > series.len() {
            return None;
        }
        Some(vec![finite(*self)?; n])
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        vec![finite(*self); series.len()]
    }

    #[doc(hidden)]
    #[inline]
    fn __constant(&self) -> Option<Option<f64>> {
        Some(finite(*self))
    }
}

/// The raw bar value, e.g. `Source::Close.above(Sma::new(200))`.
impl Indicator for Source {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        finite(self.read(series.last()?))
    }

    fn tail(&self, series: &[Bar], n: usize) -> Option<Vec<f64>> {
        last_n(series, n)?
            .iter()
            .map(|b| finite(self.read(b)))
            .collect()
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        // Hoist Source dispatch out of the bar loop for a tight stride-64 scan.
        let bars = series.bars();
        let mut out = Vec::with_capacity(bars.len());
        match *self {
            Source::Open => out.extend(bars.iter().map(|b| finite(b.open()))),
            Source::High => out.extend(bars.iter().map(|b| finite(b.high()))),
            Source::Low => out.extend(bars.iter().map(|b| finite(b.low()))),
            Source::Close => out.extend(bars.iter().map(|b| finite(b.close()))),
            Source::AdjClose => out.extend(bars.iter().map(|b| finite(b.adjclose()))),
            Source::Volume => out.extend(bars.iter().map(|b| Some(b.volume() as f64))),
            Source::Median => out.extend(bars.iter().map(|b| finite((b.high() + b.low()) / 2.0))),
            Source::Typical => out.extend(
                bars.iter()
                    .map(|b| finite((b.high() + b.low() + b.close()) / 3.0)),
            ),
        }
        out
    }
}

/// See [`Indicator::of`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Of<I> {
    inner: I,
    ticker: Ticker,
}

impl<I: Indicator> Indicator for Of<I> {
    type Output = I::Output;

    fn key(&self) -> Option<String> {
        Some(format!("{}@{}", self.inner.key()?, self.ticker))
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        out.push(self.ticker);
        self.inner.tickers(out);
    }

    /// Always `None`: plain bars carry no market. Use
    /// [`value_in`](Indicator::value_in) with a [`Series`] from a [`Market`].
    fn value(&self, _series: &[Bar]) -> Option<I::Output> {
        None
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<I::Output>> {
        let other = series.market().and_then(|m| m.series(m.id(self.ticker)?));
        let Some(other) = other else {
            return vec![None; series.len()];
        };
        let values = cached_history(&self.inner, &other);
        // For each of our bars, the other ticker's last bar complete by then
        // (same rule as `Ctx::series_of`).
        let tolerance = crate::backtest::KNOWN_AT_TOLERANCE;
        let mut seen = 0;
        series
            .iter()
            .map(|bar| {
                while other
                    .get(seen)
                    .is_some_and(|b| b.known_at() <= bar.known_at() + tolerance)
                {
                    seen += 1;
                }
                values.get(seen.checked_sub(1)?).copied().flatten()
            })
            .collect()
    }
}

/// See [`Indicator::map`].
#[derive(Clone, Copy)]
pub struct Map<I, F> {
    inner: I,
    f: F,
}

impl<I: fmt::Debug, F> fmt::Debug for Map<I, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Map")
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}

impl<I, F> Indicator for Map<I, F>
where
    I: Indicator,
    F: Fn(I::Output) -> f64,
{
    type Output = f64;

    // No public `key`: closures may capture state. Zero-sized (stateless)
    // closures have a unique type per closure expression and carry no state,
    // so they can safely share computations via `__memo_key`.
    fn __memo_key(&self) -> Option<String> {
        if std::mem::size_of::<F>() == 0 {
            self.inner.__memo_key()
        } else {
            None
        }
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.inner.tickers(out);
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        finite((self.f)(self.inner.value(series)?))
    }

    fn tail(&self, series: &[Bar], n: usize) -> Option<Vec<f64>> {
        self.inner
            .tail(series, n)?
            .into_iter()
            .map(|v| finite((self.f)(v)))
            .collect()
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        cached_history(&self.inner, series)
            .iter()
            .map(|v| finite((self.f)((*v)?)))
            .collect()
    }
}

/// See [`Indicator::combine`].
#[derive(Clone, Copy)]
pub struct Combine<A, B, F> {
    a: A,
    b: B,
    f: F,
}

impl<A: fmt::Debug, B: fmt::Debug, F> fmt::Debug for Combine<A, B, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Combine")
            .field("a", &self.a)
            .field("b", &self.b)
            .finish_non_exhaustive()
    }
}

impl<A, B, F> Indicator for Combine<A, B, F>
where
    A: Indicator<Output = f64>,
    B: Indicator<Output = f64>,
    F: Fn(f64, f64) -> f64,
{
    type Output = f64;

    // No `key`: the closure cannot be compared. Its inputs are still shared.
    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.a.tickers(out);
        self.b.tickers(out);
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        finite((self.f)(self.a.value(series)?, self.b.value(series)?))
    }

    fn tail(&self, series: &[Bar], n: usize) -> Option<Vec<f64>> {
        let a = self.a.tail(series, n)?;
        let b = self.b.tail(series, n)?;
        a.into_iter()
            .zip(b)
            .map(|(a, b)| finite((self.f)(a, b)))
            .collect()
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let a = cached_history(&self.a, series);
        let b = cached_history(&self.b, series);
        a.iter()
            .zip(b.iter())
            .map(|(a, b)| finite((self.f)((*a)?, (*b)?)))
            .collect()
    }
}

/// An indicator's value at every bar of one ticker, computed once.
///
/// Keep one in a rule's state, fill it in
/// [`Rule::prepare`](crate::rule::Rule::prepare), and read it on each bar:
///
/// ```ignore
/// fn prepare(&self, series: &Series, atr: &mut Column<f64>) {
///     *atr = Column::compute(&Atr::default(), series);
/// }
/// fn execute_on_bar(&self, ctx: &mut Ctx, atr: &mut Column<f64>) -> ControlFlow<Stop> {
///     let Some(atr) = atr.at(ctx) else { return ControlFlow::Break(Stop::Fail) };
///     // ...
/// }
/// ```
///
/// Element `i` only depends on bars `0..=i` (see [`Indicator::history`]),
/// so reading it on bar `i` is not look-ahead.
#[derive(Debug, Clone, PartialEq)]
pub struct Column<T>(History<T>);

impl<T> Default for Column<T> {
    fn default() -> Self {
        Self(Arc::new(Vec::new()))
    }
}

impl<T> State for Column<T> {}

impl<T: Copy> Column<T> {
    /// Computes `indicator` at every bar of `series`.
    pub fn compute<I: Indicator<Output = T>>(indicator: &I, series: &Series<'_>) -> Self {
        Self(cached_history(indicator, series))
    }

    /// Value at the current bar of `ctx`.
    pub fn at(&self, ctx: &Ctx) -> Option<T> {
        self.get(ctx.series().len().checked_sub(1)?)
    }

    /// Value at the bar before the current one.
    pub fn prev(&self, ctx: &Ctx) -> Option<T> {
        self.get(ctx.series().len().checked_sub(2)?)
    }

    /// Value at bar `i`. `None` during warm-up, or past the end.
    pub fn get(&self, i: usize) -> Option<T> {
        self.0.get(i).copied().flatten()
    }

    /// `Some(value)` if bar `i` was computed, `None` if it is past the end
    /// (for example when [`compute`](Self::compute) never ran).
    pub fn cached(&self, i: usize) -> Option<Option<T>> {
        self.0.get(i).copied()
    }

    /// Number of bars computed.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether nothing was computed.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Upper, middle and lower lines of a channel indicator.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bands {
    /// Upper line.
    pub upper: f64,
    /// Middle line.
    pub middle: f64,
    /// Lower line.
    pub lower: f64,
}

// ---------------------------------------------------------------------------
// Shared math. Every helper returns `None` (or skips) on non-finite results.
// ---------------------------------------------------------------------------

/// `Some(x)` if `x` is finite.
#[inline]
pub fn finite(x: f64) -> Option<f64> {
    x.is_finite().then_some(x)
}

/// The last `period` bars, or `None` if the series is shorter.
#[inline]
pub fn last_n(series: &[Bar], period: usize) -> Option<&[Bar]> {
    series.get(series.len().checked_sub(period)?..)
}

/// Linearly weighted mean: weights `1, 2, ..., n`, oldest first.
/// `None` if empty or non-finite.
#[inline]
pub fn weighted_mean(values: &[f64]) -> Option<f64> {
    let n = values.len() as f64;
    let sum: f64 = values
        .iter()
        .enumerate()
        .map(|(i, v)| (i + 1) as f64 * v)
        .sum();
    finite(sum / (n * (n + 1.0) / 2.0))
}

/// Arithmetic mean. `None` if empty or non-finite.
#[inline]
pub fn mean(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let (mut s0, mut s1, mut s2, mut s3) = (0.0, 0.0, 0.0, 0.0);
    let mut chunks = values.chunks_exact(4);
    for c in &mut chunks {
        s0 += c[0];
        s1 += c[1];
        s2 += c[2];
        s3 += c[3];
    }
    let mut sum = (s0 + s1) + (s2 + s3);
    for &v in chunks.remainder() {
        sum += v;
    }
    finite(sum / values.len() as f64)
}

/// Population mean and standard deviation in a single SIMD-friendly shifted
/// pass (avoids catastrophic cancellation and eliminates the second pass).
#[inline]
pub(crate) fn mean_and_std(values: &[f64]) -> Option<(f64, f64)> {
    let n = values.len();
    if n == 0 {
        return None;
    }
    let base = values[0];
    if !base.is_finite() {
        return None;
    }
    let (mut s0, mut s1, mut s2, mut s3) = (0.0, 0.0, 0.0, 0.0);
    let (mut q0, mut q1, mut q2, mut q3) = (0.0, 0.0, 0.0, 0.0);
    let mut chunks = values.chunks_exact(4);
    for c in &mut chunks {
        let d0 = c[0] - base;
        let d1 = c[1] - base;
        let d2 = c[2] - base;
        let d3 = c[3] - base;
        s0 += d0;
        s1 += d1;
        s2 += d2;
        s3 += d3;
        q0 += d0 * d0;
        q1 += d1 * d1;
        q2 += d2 * d2;
        q3 += d3 * d3;
    }
    let mut sum_d = (s0 + s1) + (s2 + s3);
    let mut sum_d2 = (q0 + q1) + (q2 + q3);
    for &v in chunks.remainder() {
        let d = v - base;
        sum_d += d;
        sum_d2 += d * d;
    }
    let inv_n = 1.0 / n as f64;
    let mean_d = sum_d * inv_n;
    let mean = base + mean_d;
    let var = (sum_d2 * inv_n - mean_d * mean_d).max(0.0);
    let sd = var.sqrt();
    if mean.is_finite() && sd.is_finite() {
        Some((mean, sd))
    } else {
        None
    }
}

/// Population standard deviation. `None` if empty or non-finite.
#[inline]
pub fn std_dev(values: &[f64]) -> Option<f64> {
    mean_and_std(values).map(|(_, sd)| sd)
}

/// Population standard deviation of `values` around their mean `m`, for
/// callers that already have it.
#[inline]
pub fn std_dev_around(values: &[f64], m: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let (mut q0, mut q1, mut q2, mut q3) = (0.0, 0.0, 0.0, 0.0);
    let mut chunks = values.chunks_exact(4);
    for c in &mut chunks {
        let d0 = c[0] - m;
        let d1 = c[1] - m;
        let d2 = c[2] - m;
        let d3 = c[3] - m;
        q0 += d0 * d0;
        q1 += d1 * d1;
        q2 += d2 * d2;
        q3 += d3 * d3;
    }
    let mut sum_sq = (q0 + q1) + (q2 + q3);
    for &v in chunks.remainder() {
        let d = v - m;
        sum_sq += d * d;
    }
    finite((sum_sq / values.len() as f64).sqrt())
}

/// The values of an input history from its first defined value on.
/// Later gaps become `NaN`, so they poison any running average after them.
pub fn defined(history: &[Option<f64>]) -> Vec<f64> {
    let start = history
        .iter()
        .position(Option::is_some)
        .unwrap_or(history.len());
    history
        .get(start..)
        .unwrap_or_default()
        .iter()
        .map(|v| v.unwrap_or(f64::NAN))
        .collect()
}

/// Left-pads `values` with `None` up to `len`, so the last value lines up
/// with the last bar. Builds the result of [`Indicator::history`].
pub fn pad<T, I>(len: usize, values: I) -> Vec<Option<T>>
where
    I: IntoIterator<Item = Option<T>>,
    I::IntoIter: ExactSizeIterator,
{
    let values = values.into_iter();
    let lead = len.saturating_sub(values.len());
    // One allocation, no copy: the leading gaps, then the values.
    let mut out = Vec::with_capacity(lead + values.len());
    out.extend((0..lead).map(|_| None));
    out.extend(values);
    out
}

/// `f` over each full window of `period` values of `history`.
/// `None` where the window is not full yet or holds a gap.
/// Builds [`Indicator::history`] for window indicators in `O(n * period)`.
#[inline]
pub fn window_history<T>(
    history: &[Option<f64>],
    period: usize,
    f: impl Fn(&[f64]) -> Option<T>,
) -> Vec<Option<T>> {
    let n = history.len();
    let mut out = Vec::with_capacity(n);
    if period == 0 || n < period {
        out.resize_with(n, || None);
        return out;
    }
    let mut values = Vec::with_capacity(n);
    let mut has_gaps = false;
    for v in history {
        match *v {
            Some(x) => values.push(x),
            None => {
                has_gaps = true;
                values.push(0.0);
            }
        }
    }
    if !has_gaps {
        // Common fast path: no gaps at all — skip prefix-sum allocation and checks.
        out.resize_with(period - 1, || None);
        for i in (period - 1)..n {
            out.push(f(&values[i + 1 - period..=i]));
        }
        return out;
    }
    // Track length of current contiguous run of `Some` values (no extra `gaps` Vec).
    let mut run = 0usize;
    for (i, v) in history.iter().enumerate() {
        if v.is_some() {
            run += 1;
            if run >= period {
                out.push(f(&values[i + 1 - period..=i]));
            } else {
                out.push(None);
            }
        } else {
            run = 0;
            out.push(None);
        }
    }
    out
}

/// Rolling mean and population standard deviation over each full window of
/// `period` values of `history`.
///
/// For `period <= 8`, evaluates each window directly with [`mean_and_std`]
/// (bit-exact with [`Indicator::value`]). For `period > 8`, maintains a
/// shifted O(1)-per-bar rolling sum and sum-of-squares with exact rebasing
/// every 256 bars (and on gaps/overflow) and 4-way unrolled inner blocks to
/// overlap `sqrt` latencies.
pub(crate) fn rolling_mean_and_std_history<T>(
    history: &[Option<f64>],
    period: usize,
    f: impl Fn(f64, f64) -> Option<T>,
) -> Vec<Option<T>> {
    if period <= 8 {
        return window_history(history, period, |w| {
            let (m, sd) = mean_and_std(w)?;
            f(m, sd)
        });
    }
    let n = history.len();
    let mut out = Vec::with_capacity(n);
    if n < period {
        out.resize_with(n, || None);
        return out;
    }
    let inv_p = 1.0 / period as f64;
    let mut exact_buf: Vec<f64> = Vec::new();

    #[inline]
    fn rebase(history: &[Option<f64>], end: usize, period: usize) -> (f64, f64, f64) {
        let start = end + 1 - period;
        let anchor = history[end].unwrap_or(0.0);
        let mut s = 0.0;
        let mut s2 = 0.0;
        for item in &history[start..=end] {
            let d = item.unwrap_or(0.0) - anchor;
            s += d;
            s2 += d * d;
        }
        (anchor, s, s2)
    }

    let mut run = 0usize;
    let mut i = 0usize;
    while i < n {
        if history[i].is_none() {
            run = 0;
            out.push(None);
            i += 1;
            continue;
        }
        run += 1;
        if run < period {
            out.push(None);
            i += 1;
            continue;
        }
        // Rebase on the first full window and every 256 bars thereafter.
        let (anchor, mut sum_d, mut sum_d2) = rebase(history, i, period);
        let mean0 = anchor + sum_d * inv_p;
        let var0 = (sum_d2 - sum_d * sum_d * inv_p) * inv_p;
        if mean0.is_finite() && var0.is_finite() {
            out.push(f(mean0, var0.max(0.0).sqrt()));
        } else {
            exact_buf.clear();
            exact_buf.extend(
                history[i + 1 - period..=i]
                    .iter()
                    .map(|x| x.unwrap_or(f64::NAN)),
            );
            out.push(mean_and_std(&exact_buf).and_then(|(m, sd)| f(m, sd)));
        }
        i += 1;
        // Tight gap-free block of up to 256 bars, 4-way unrolled so 4 `sqrt`s overlap.
        let block_end = (i + 256).min(n);
        while i + 4 <= block_end && sum_d2.is_finite() {
            let (Some(in0), Some(in1), Some(in2), Some(in3)) =
                (history[i], history[i + 1], history[i + 2], history[i + 3])
            else {
                break;
            };
            let d_in0 = in0 - anchor;
            let d_out0 = history[i - period].unwrap_or(0.0) - anchor;
            let s0 = sum_d + (d_in0 - d_out0);
            let q0 = sum_d2 + (d_in0 * d_in0 - d_out0 * d_out0);

            let d_in1 = in1 - anchor;
            let d_out1 = history[i + 1 - period].unwrap_or(0.0) - anchor;
            let s1 = s0 + (d_in1 - d_out1);
            let q1 = q0 + (d_in1 * d_in1 - d_out1 * d_out1);

            let d_in2 = in2 - anchor;
            let d_out2 = history[i + 2 - period].unwrap_or(0.0) - anchor;
            let s2 = s1 + (d_in2 - d_out2);
            let q2 = q1 + (d_in2 * d_in2 - d_out2 * d_out2);

            let d_in3 = in3 - anchor;
            let d_out3 = history[i + 3 - period].unwrap_or(0.0) - anchor;
            let s3 = s2 + (d_in3 - d_out3);
            let q3 = q2 + (d_in3 * d_in3 - d_out3 * d_out3);

            let m0 = anchor + s0 * inv_p;
            let diff0 = q0 - s0 * s0 * inv_p;
            let m1 = anchor + s1 * inv_p;
            let diff1 = q1 - s1 * s1 * inv_p;
            let m2 = anchor + s2 * inv_p;
            let diff2 = q2 - s2 * s2 * inv_p;
            let m3 = anchor + s3 * inv_p;
            let diff3 = q3 - s3 * s3 * inv_p;

            // Detect catastrophic cancellation (e.g. entering a flat stretch after
            // drifting far from `anchor`) and rebase cleanly when >8 digits are lost.
            let well_conditioned = m0.is_finite()
                && diff0.is_finite()
                && diff0 >= 1e-8 * q0
                && m1.is_finite()
                && diff1.is_finite()
                && diff1 >= 1e-8 * q1
                && m2.is_finite()
                && diff2.is_finite()
                && diff2 >= 1e-8 * q2
                && m3.is_finite()
                && diff3.is_finite()
                && diff3 >= 1e-8 * q3;

            if well_conditioned {
                sum_d = s3;
                sum_d2 = q3;
                let sd0 = (diff0 * inv_p).max(0.0).sqrt();
                let sd1 = (diff1 * inv_p).max(0.0).sqrt();
                let sd2 = (diff2 * inv_p).max(0.0).sqrt();
                let sd3 = (diff3 * inv_p).max(0.0).sqrt();
                out.push(f(m0, sd0));
                out.push(f(m1, sd1));
                out.push(f(m2, sd2));
                out.push(f(m3, sd3));
                i += 4;
            } else {
                // Re-process from `i` via exact rebase/fallback.
                break;
            }
        }
        while i < block_end {
            let Some(x_in) = history[i] else {
                run = 0;
                out.push(None);
                i += 1;
                break;
            };
            if !sum_d2.is_finite() {
                break;
            }
            let x_out = history[i - period].unwrap_or(0.0);
            let d_in = x_in - anchor;
            let d_out = x_out - anchor;
            sum_d += d_in - d_out;
            sum_d2 += d_in * d_in - d_out * d_out;
            let mean = anchor + sum_d * inv_p;
            let diff = sum_d2 - sum_d * sum_d * inv_p;
            if mean.is_finite() && diff.is_finite() && diff >= 1e-8 * sum_d2 {
                out.push(f(mean, (diff * inv_p).max(0.0).sqrt()));
            } else {
                // Rebase on cancellation or extreme magnitude.
                exact_buf.clear();
                exact_buf.extend(
                    history[i + 1 - period..=i]
                        .iter()
                        .map(|x| x.unwrap_or(f64::NAN)),
                );
                out.push(mean_and_std(&exact_buf).and_then(|(m, sd)| f(m, sd)));
                i += 1;
                break;
            }
            i += 1;
        }
    }
    out
}

/// Rolling linearly weighted moving average over each full window of `period`
/// values of `history`.
///
/// For `period <= 8`, evaluates each window directly with [`weighted_mean`]
/// (bit-exact with [`Indicator::value`]). For `period > 8`, maintains the
/// O(1)-per-bar recurrence `W' = W - S + p * x_in`, `S' = S - x_out + x_in`
/// with exact rebasing every 256 bars to achieve O(n) runtime.
pub(crate) fn rolling_wma_history(history: &[Option<f64>], period: usize) -> Vec<Option<f64>> {
    if period <= 8 {
        return window_history(history, period, weighted_mean);
    }
    let n = history.len();
    let mut out = Vec::with_capacity(n);
    if n < period {
        out.resize_with(n, || None);
        return out;
    }
    let pf = period as f64;
    let inv_denom = 2.0 / (pf * (pf + 1.0));
    let mut run = 0usize;
    let mut i = 0usize;
    while i < n {
        if history[i].is_none() {
            run = 0;
            out.push(None);
            i += 1;
            continue;
        }
        run += 1;
        if run < period {
            out.push(None);
            i += 1;
            continue;
        }
        // Rebase on first full window and every 256 bars thereafter.
        let start = i + 1 - period;
        let mut simple = 0.0;
        let mut weighted = 0.0;
        for (idx, item) in history[start..=i].iter().enumerate() {
            let x = item.unwrap_or(0.0);
            simple += x;
            weighted += (idx + 1) as f64 * x;
        }
        out.push(finite(weighted * inv_denom));
        i += 1;
        let block_end = (i + 256).min(n);
        while i < block_end {
            let Some(x_in) = history[i] else {
                run = 0;
                out.push(None);
                i += 1;
                break;
            };
            let x_out = history[i - period].unwrap_or(0.0);
            weighted = weighted - simple + pf * x_in;
            simple = simple - x_out + x_in;
            out.push(finite(weighted * inv_denom));
            i += 1;
        }
    }
    out
}

/// The last `n` values of a history, all defined. Implements
/// [`Indicator::tail`] for indicators that override [`Indicator::history`].
pub fn tail_of<T: Copy>(history: &[Option<T>], n: usize) -> Option<Vec<T>> {
    history
        .get(history.len().checked_sub(n)?..)?
        .iter()
        .copied()
        .collect()
}

/// Exponential smoothing with factor `alpha`, seeded with the mean of the
/// first `period` values.
///
/// Output `i` is the smoothed value at input `i + period - 1`, so the output
/// is `period - 1` shorter than the input. Empty if the input is shorter
/// than `period`.
///
/// Uses a 4-step prefix-invariant blocked recurrence (`y_k = b^k * acc + p_k`)
/// to cut the loop-carried floating-point dependency chain by 4x while
/// keeping `smooth_series(v)[i]` bit-for-bit identical to `smooth_series(&v[..=i+p-1])[i]`.
pub fn smooth_series(values: &[f64], period: usize, alpha: f64) -> Vec<f64> {
    if period == 0 || values.len() < period {
        return Vec::new();
    }
    let n = values.len() - period + 1;
    let mut out = Vec::with_capacity(n);
    let mut acc = values[..period].iter().sum::<f64>() / period as f64;
    out.push(acc);
    let rest = &values[period..];
    let b1 = 1.0 - alpha;
    let b2 = b1 * b1;
    let b3 = b2 * b1;
    let b4 = b2 * b2;
    let mut chunks = rest.chunks_exact(4);
    for c in &mut chunks {
        let x0 = alpha * c[0];
        let x1 = alpha * c[1];
        let x2 = alpha * c[2];
        let x3 = alpha * c[3];
        let p1 = b1 * x0 + x1;
        let p2 = b1 * p1 + x2;
        let p3 = b1 * p2 + x3;
        let y0 = b1 * acc + x0;
        let y1 = b2 * acc + p1;
        let y2 = b3 * acc + p2;
        let y3 = b4 * acc + p3;
        acc = y3;
        out.extend_from_slice(&[y0, y1, y2, y3]);
    }
    let rem = chunks.remainder();
    match rem.len() {
        0 => {}
        1 => {
            let x0 = alpha * rem[0];
            out.push(b1 * acc + x0);
        }
        2 => {
            let x0 = alpha * rem[0];
            let x1 = alpha * rem[1];
            let p1 = b1 * x0 + x1;
            out.extend_from_slice(&[b1 * acc + x0, b2 * acc + p1]);
        }
        _ => {
            let x0 = alpha * rem[0];
            let x1 = alpha * rem[1];
            let x2 = alpha * rem[2];
            let p1 = b1 * x0 + x1;
            let p2 = b1 * p1 + x2;
            out.extend_from_slice(&[b1 * acc + x0, b2 * acc + p1, b3 * acc + p2]);
        }
    }
    out
}

/// Like [`smooth_series`], reading directly from `history: &[Option<f64>]`
/// and writing the padded `Vec<Option<f64>>` in a single allocation.
pub(crate) fn smooth_option_history(
    history: &[Option<f64>],
    period: usize,
    alpha: f64,
) -> Vec<Option<f64>> {
    let total = history.len();
    let start = history.iter().position(Option::is_some).unwrap_or(total);
    let avail = total - start;
    if period == 0 || avail < period {
        return vec![None; total];
    }
    let mut out = Vec::with_capacity(total);
    let lead = start + period - 1;
    out.resize(lead, None);
    let slice = &history[start..];
    let mut sum = 0.0;
    for v in &slice[..period] {
        sum += v.unwrap_or(f64::NAN);
    }
    let mut acc = sum / period as f64;
    out.push(finite(acc));
    let rest = &slice[period..];
    let b1 = 1.0 - alpha;
    let b2 = b1 * b1;
    let b3 = b2 * b1;
    let b4 = b2 * b2;
    let mut chunks = rest.chunks_exact(4);
    for c in &mut chunks {
        let x0 = alpha * c[0].unwrap_or(f64::NAN);
        let x1 = alpha * c[1].unwrap_or(f64::NAN);
        let x2 = alpha * c[2].unwrap_or(f64::NAN);
        let x3 = alpha * c[3].unwrap_or(f64::NAN);
        let p1 = b1 * x0 + x1;
        let p2 = b1 * p1 + x2;
        let p3 = b1 * p2 + x3;
        let y0 = b1 * acc + x0;
        let y1 = b2 * acc + p1;
        let y2 = b3 * acc + p2;
        let y3 = b4 * acc + p3;
        acc = y3;
        out.extend_from_slice(&[finite(y0), finite(y1), finite(y2), finite(y3)]);
    }
    let rem = chunks.remainder();
    match rem.len() {
        0 => {}
        1 => {
            let x0 = alpha * rem[0].unwrap_or(f64::NAN);
            out.push(finite(b1 * acc + x0));
        }
        2 => {
            let x0 = alpha * rem[0].unwrap_or(f64::NAN);
            let x1 = alpha * rem[1].unwrap_or(f64::NAN);
            let p1 = b1 * x0 + x1;
            out.extend_from_slice(&[finite(b1 * acc + x0), finite(b2 * acc + p1)]);
        }
        _ => {
            let x0 = alpha * rem[0].unwrap_or(f64::NAN);
            let x1 = alpha * rem[1].unwrap_or(f64::NAN);
            let x2 = alpha * rem[2].unwrap_or(f64::NAN);
            let p1 = b1 * x0 + x1;
            let p2 = b1 * p1 + x2;
            out.extend_from_slice(&[
                finite(b1 * acc + x0),
                finite(b2 * acc + p1),
                finite(b3 * acc + p2),
            ]);
        }
    }
    out
}

/// EMA series: [`smooth_series`] with `alpha = 2 / (period + 1)`.
pub fn ema_series(values: &[f64], period: usize) -> Vec<f64> {
    smooth_series(values, period, 2.0 / (period as f64 + 1.0))
}

/// Wilder's smoothing (RMA), used by RSI, ATR and ADX:
/// [`smooth_series`] with `alpha = 1 / period`.
pub fn wilder_series(values: &[f64], period: usize) -> Vec<f64> {
    smooth_series(values, period, 1.0 / period as f64)
}

/// True range of each bar. The first bar has no previous close and uses
/// `high - low`.
///
/// A non-finite high, low or previous close gives `NaN` for that bar.
/// (`f64::max` alone would silently drop the `NaN`.)
pub fn true_ranges(series: &[Bar]) -> Vec<f64> {
    let mut prev_close: Option<f64> = None;
    series
        .iter()
        .map(|b| {
            let (h, l) = (b.high(), b.low());
            let tr = match prev_close {
                _ if !(h.is_finite() && l.is_finite()) => f64::NAN,
                Some(pc) if !pc.is_finite() => f64::NAN,
                Some(pc) => (h - l).max((h - pc).abs()).max((l - pc).abs()),
                None => h - l,
            };
            prev_close = Some(b.close());
            tr
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod test_util {
    use crate::data::{Bar, BarData};

    struct Raw {
        open: f64,
        high: f64,
        low: f64,
        close: f64,
        volume: u64,
    }

    impl BarData for Raw {
        fn timestamp(&self) -> i64 {
            0
        }
        fn open(&self) -> f64 {
            self.open
        }
        fn high(&self) -> f64 {
            self.high
        }
        fn low(&self) -> f64 {
            self.low
        }
        fn volume(&self) -> u64 {
            self.volume
        }
        fn close(&self) -> f64 {
            self.close
        }
        fn adjclose(&self) -> f64 {
            self.close
        }
    }

    /// One bar with every field given.
    pub fn bar(open: f64, high: f64, low: f64, close: f64, volume: u64) -> Bar {
        Raw {
            open,
            high,
            low,
            close,
            volume,
        }
        .to_bar()
    }

    /// Bars where open = high = low = close, volume 0.
    pub fn closes(values: &[f64]) -> Vec<Bar> {
        values.iter().map(|&c| bar(c, c, c, c, 0)).collect()
    }

    /// Bars from `(high, low, close)` triples, open = close, volume 0.
    pub fn hlc(values: &[(f64, f64, f64)]) -> Vec<Bar> {
        values.iter().map(|&(h, l, c)| bar(c, h, l, c, 0)).collect()
    }

    /// Asserts `a` and `b` differ by less than `1e-6`.
    pub fn approx(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-6, "{a} != {b}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smooth_series_seeds_with_mean() {
        let s = ema_series(&[1.0, 2.0, 3.0, 4.0], 3);
        assert_eq!(s.len(), 2);
        test_util::approx(s[0], 2.0);
        test_util::approx(s[1], 3.0); // 2 + 0.5 * (4 - 2)
        assert!(ema_series(&[1.0], 3).is_empty());
    }

    #[test]
    fn true_range_uses_prev_close() {
        let bars = test_util::hlc(&[(10.0, 8.0, 9.0), (12.0, 11.0, 11.5)]);
        assert_eq!(true_ranges(&bars), vec![2.0, 3.0]);
    }

    #[test]
    fn true_range_propagates_nan() {
        let bars = test_util::hlc(&[(10.0, 8.0, f64::NAN), (12.0, 11.0, 11.5)]);
        assert!(true_ranges(&bars)[1].is_nan());
    }

    use crate::indicator::{
        average::{Alma, Dema, Ema, Hma, Kama, Sma, Tema, Wma},
        momentum::{
            AwesomeOscillator, Cci, ElderRay, Macd, Roc, Rsi, StochRsi, Stochastic, Trix, Tsi,
            UltimateOscillator, WilliamsR,
        },
        price::{HeikinAshi, PivotPoints, ZigZag},
        trend::{Adx, Aroon, Ichimoku, LinReg, Psar, Supertrend, Vortex},
        volatility::{Atr, Bollinger, Donchian, Keltner, StdDev},
        volume::{Adl, ChaikinOscillator, Cmf, EaseOfMovement, ForceIndex, Mfi, Obv, Vwap},
    };

    /// Mixed up/down bars with volume, enough for every default period.
    fn sample() -> Vec<Bar> {
        (0..60)
            .map(|i| {
                let c = 100.0 + (i as f64 * 0.7).sin() * 5.0 + i as f64 * 0.1;
                test_util::bar(c - 0.5, c + 1.0, c - 1.0, c, 1000 + i * 10)
            })
            .collect()
    }

    /// `history[i]` must equal `value(&series[..=i])`, and `tail` must
    /// equal the end of `history`.
    fn check_history<I>(ind: I)
    where
        I: Indicator,
        I::Output: PartialEq + fmt::Debug,
    {
        let s = sample();
        let h = ind.history(&Series::new(&s));
        assert_eq!(h.len(), s.len());
        for (i, v) in h.iter().enumerate() {
            assert_eq!(*v, ind.value(&s[..=i]), "bar {i}");
        }
        assert_eq!(ind.tail(&s, 5), tail_of(&h, 5));
        assert_eq!(ind.tail(&s, s.len() + 1), None);
    }

    /// Like `check_history`, within float rounding: for rolling sums.
    fn check_history_approx<I: Indicator<Output = f64>>(ind: I) {
        let s = sample();
        let h = ind.history(&Series::new(&s));
        assert_eq!(h.len(), s.len());
        for (i, v) in h.iter().enumerate() {
            match (*v, ind.value(&s[..=i])) {
                (Some(a), Some(b)) => assert!(
                    (a - b).abs() <= 1e-9 * b.abs().max(1.0),
                    "bar {i}: {a} != {b}"
                ),
                (a, b) => assert_eq!(a, b, "bar {i}"),
            }
        }
    }

    #[test]
    fn history_matches_value() {
        check_history(Source::Close);
        check_history(3.0);
        check_history(Ema::new(10));
        check_history(Rsi::default());
        check_history(Macd::default());
        check_history(Atr::default());
        check_history(Obv);
        check_history_approx(Sma::new(5));
        check_history(Ema::new(5).on(Rsi::new(7)));
        check_history_approx(Sma::new(5).on(Obv));
        check_history(Macd::default().map(|m| m.histogram));
        check_history(Ema::new(12).minus(Ema::new(26)));
        check_history(Stochastic::default().map(|s| s.k));
        check_history(Stochastic::default());
        check_history(Adx::new(5));
        check_history(Psar::default());
        check_history(Keltner::new(5, 3, 2.0));
        check_history(Bollinger::new(5, 2.0));
        check_history(Bollinger::new(5, 2.0).on(Rsi::new(7)));
        check_history(Wma::new(5).on(Obv));
        check_history(StdDev::new(5));
        check_history(Roc::new(5).on(Ema::new(3)));
        check_history(Cci::new(5));
        check_history(Mfi::new(5));
        check_history(Vwap::new(5));
        check_history(WilliamsR::new(5));
        check_history(Donchian::new(5));
        check_history(Hma::new(5));
        check_history(Dema::new(5));
        check_history(Tema::new(5).on(Obv));
        check_history(Kama::new(5, 2, 10));
        check_history(Alma::new(5, 0.85, 6.0));
        check_history(Supertrend::new(5, 2.0));
        check_history(Ichimoku::new(3, 5, 8, 4));
        check_history(Aroon::new(5));
        check_history(Vortex::new(5));
        check_history(LinReg::new(5).on(Rsi::new(5)));
        check_history(StochRsi::new(5, 5, 3, 3));
        check_history(Trix::new(4));
        check_history(Tsi::new(6, 3));
        check_history(UltimateOscillator::new(3, 5, 8));
        check_history(AwesomeOscillator::new(3, 8));
        check_history(ElderRay::new(5));
        check_history(Adl);
        check_history_approx(Cmf::new(5));
        check_history(ChaikinOscillator::new(3, 6));
        check_history(ForceIndex::new(5));
        check_history(EaseOfMovement::new(5, 10_000.0));
        check_history(PivotPoints::new(3));
        check_history(HeikinAshi);
        check_history(ZigZag::new(0.02));
    }

    #[test]
    fn nested_sma_of_rsi() {
        let s = sample();
        let rsi = Rsi::new(7);
        let expected = mean(&rsi.tail(&s, 5).unwrap()).unwrap();
        test_util::approx(Sma::new(5).on(rsi).value(&s).unwrap(), expected);
        // Warm-up adds up: RSI(7) needs 8 bars, then SMA(5) needs 5 RSI values.
        assert_eq!(Sma::new(5).on(rsi).value(&s[..11]), None);
        assert!(Sma::new(5).on(rsi).value(&s[..12]).is_some());
    }

    #[test]
    fn arithmetic() {
        let s = test_util::closes(&[4.0]);
        assert_eq!(Source::Close.plus(1.0).value(&s), Some(5.0));
        assert_eq!(Source::Close.minus(1.0).value(&s), Some(3.0));
        assert_eq!(Source::Close.times(2.0).value(&s), Some(8.0));
        assert_eq!(Source::Close.divided_by(2.0).value(&s), Some(2.0));
        assert_eq!(Source::Close.divided_by(0.0).value(&s), None);
        assert_eq!(Source::Close.scale(0.5).value(&s), Some(2.0));
        let mid = Source::High.combine(Source::Low, |h, l| (h + l) / 2.0);
        assert_eq!(mid.value(&test_util::hlc(&[(10.0, 6.0, 8.0)])), Some(8.0));
    }

    #[test]
    fn map_closure_can_capture_and_debug_print() {
        let k = 3.0;
        let ind = Source::Close.map(move |c| c * k);
        assert_eq!(ind.value(&test_util::closes(&[2.0])), Some(6.0));
        let printed = format!("{:?}", ind.above(Sma::new(2)));
        assert!(printed.contains("Map"), "{printed}");
    }

    #[test]
    fn std_dev_population() {
        test_util::approx(
            std_dev(&[2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0]).unwrap(),
            2.0,
        );
    }

    #[test]
    fn rolling_bollinger_stddev_wma_hma_match_exact_value_over_long_series() {
        // 700 bars crosses multiple 256-bar rebases, includes large prices (~1e6),
        // flat runs, oscillations, and interior NaN gaps.
        let mut s = Vec::with_capacity(700);
        for i in 0..700 {
            let p = if i == 310 || i == 600 {
                f64::NAN
            } else if (400..440).contains(&i) {
                1_000_000.0
            } else {
                1_000_000.0 + (i as f64) * 1.3 + ((i as f64) * 0.27).sin() * 25.0
            };
            s.push(test_util::bar(
                p,
                p + 2.0,
                p - 2.0,
                p,
                1_000 + (i as u64) * 7,
            ));
        }

        let bb20 = Bollinger::new(20, 2.0);
        let h_bb = bb20.history(&Series::new(&s));
        for i in 0..s.len() {
            match (h_bb[i], bb20.value(&s[..=i])) {
                (Some(a), Some(b)) => {
                    assert!(
                        (a.middle - b.middle).abs() <= 1e-6 * b.middle.abs().max(1.0),
                        "bb mid bar {i}"
                    );
                    assert!(
                        (a.upper - b.upper).abs() <= 1e-6 * b.upper.abs().max(1.0),
                        "bb up bar {i}"
                    );
                    assert!(
                        (a.lower - b.lower).abs() <= 1e-6 * b.lower.abs().max(1.0),
                        "bb lo bar {i}"
                    );
                }
                (a, b) => assert_eq!(a, b, "bb bar {i}"),
            }
        }

        let sd20 = StdDev::new(20);
        let h_sd = sd20.history(&Series::new(&s));
        for i in 0..s.len() {
            match (h_sd[i], sd20.value(&s[..=i])) {
                (Some(a), Some(b)) => {
                    assert!(
                        (a - b).abs() <= 1e-6 * b.abs().max(1.0),
                        "sd bar {i}: {a} != {b}"
                    );
                }
                (a, b) => assert_eq!(a, b, "sd bar {i}"),
            }
        }

        let wma20 = Wma::new(20);
        let h_wma = wma20.history(&Series::new(&s));
        for i in 0..s.len() {
            match (h_wma[i], wma20.value(&s[..=i])) {
                (Some(a), Some(b)) => {
                    assert!(
                        (a - b).abs() <= 1e-6 * b.abs().max(1.0),
                        "wma bar {i}: {a} != {b}"
                    );
                }
                (a, b) => assert_eq!(a, b, "wma bar {i}"),
            }
        }

        let hma16 = Hma::new(16);
        let h_hma = hma16.history(&Series::new(&s));
        for i in (0..s.len()).step_by(17) {
            match (h_hma[i], hma16.value(&s[..=i])) {
                (Some(a), Some(b)) => {
                    assert!(
                        (a - b).abs() <= 1e-5 * b.abs().max(1.0),
                        "hma bar {i}: {a} != {b}"
                    );
                }
                (a, b) => assert_eq!(a, b, "hma bar {i}"),
            }
        }
    }

    #[test]
    fn constant_signal_fast_paths_match_unprepared_compute() {
        use crate::rule::Rule;
        let mut s = sample();
        // Inject a NaN bar to test NaN-handling in branchless signal packers.
        s.push(test_util::bar(f64::NAN, f64::NAN, f64::NAN, f64::NAN, 100));
        s.extend(sample());

        fn verify_rule<R: Rule>(rule: R, bars: &[Bar]) {
            let mut state = R::State::default();
            rule.prepare(&Series::new(bars), &mut state);
            for i in 0..bars.len() {
                let prepared = rule.known(&state, i).unwrap();
                // Compare against un-prepared state (forces `compute()`).
                let mut fresh = R::State::default();
                let mut config = crate::backtest::Config::new(
                    ["A"],
                    crate::backtest::config::Fee(crate::backtest::config::FeeKind::Constant(0.0)),
                    crate::backtest::config::DateRange::new(
                        time::macros::datetime!(2020-01-01 0:00 UTC),
                        time::macros::datetime!(2021-01-01 0:00 UTC),
                    )
                    .unwrap(),
                    crate::data::Interval::D1,
                );
                let _ = &mut config;
                let data = vec![bars.to_vec()];
                let cursors = vec![i + 1];
                let fx = vec![Some(1.0)];
                let portfolio = crate::portfolio::Portfolio::new(1_000.0, 1);
                let slot = crate::backtest::ctx::SlotView {
                    timestamp: 0,
                    config: &config,
                    fx: &fx,
                    data: &data,
                    cursors: &cursors,
                    aligned_cursor: i + 1,
                    portfolio: &portfolio,
                    pending: &[],
                    totals: Default::default(),
                };
                let view = crate::backtest::ctx::View::new(
                    &slot,
                    crate::backtest::config::TickerId(0),
                    &bars[..=i],
                    false,
                );
                assert_eq!(prepared, rule.holds(&view, &mut fresh), "bar {i}");
            }
        }

        verify_rule(Rsi::new(7).above(50.0), &s);
        verify_rule(Rsi::new(7).below(45.0), &s);
        verify_rule(Rsi::new(7).crosses_above(50.0), &s);
        verify_rule(Rsi::new(7).crosses_below(50.0), &s);
        verify_rule(50.0.above(Rsi::new(7)), &s);
        verify_rule(50.0.below(Rsi::new(7)), &s);
        verify_rule(50.0.crosses_above(Rsi::new(7)), &s);
        verify_rule(50.0.crosses_below(Rsi::new(7)), &s);
        verify_rule(Rsi::new(7).above(f64::NAN), &s);
        verify_rule(f64::NAN.below(Rsi::new(7)), &s);
    }
}
