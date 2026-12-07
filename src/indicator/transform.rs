//! Time-series transforms of any `f64` indicator: lag ([`Shift`]), rolling
//! windows ([`Rolling`]: highest, lowest, sum), unary math ([`Unary`]) and
//! the element-wise minimum and maximum of two indicators ([`Pair`]).
//! Build them with the methods on [`Indicator`]:
//!
//! ```
//! use woulda::prelude::*;
//!
//! // Close breaks the highest high of the 20 bars before this one.
//! let breakout = Source::Close.above(Source::High.highest(20).shift(1));
//! # let _ = breakout;
//! ```
//!
//! Unlike [`Indicator::map`] and [`Indicator::combine`], these keep a
//! [`key`](Indicator::key) (when their inputs have one), so identical
//! transforms are computed once per run.

use std::collections::VecDeque;
use std::fmt;

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{Indicator, Series, cached_history, finite};

/// `inner` as it was `bars` bars ago. `None` on the first `bars` bars.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shift<I> {
    inner: I,
    bars: usize,
}

/// Window statistic of [`Rolling`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Window {
    /// Largest value.
    Highest,
    /// Smallest value.
    Lowest,
    /// Sum.
    Sum,
}

/// A statistic of `inner` over the last `period` bars, this one included.
/// `None` until `period` values are defined, and on bars where any value of
/// the window is undefined.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rolling<I> {
    inner: I,
    period: usize,
    window: Window,
}

/// Unary functions of [`Unary`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnaryOp {
    /// Absolute value.
    Abs,
    /// Natural logarithm; `None` for values `<= 0`.
    Ln,
    /// Square root; `None` for negative values.
    Sqrt,
    /// -1, 0 or 1.
    Sign,
}

impl UnaryOp {
    /// Applies the function; `None` off its domain or when not finite.
    pub fn apply(self, x: f64) -> Option<f64> {
        let y = match self {
            UnaryOp::Abs => x.abs(),
            UnaryOp::Ln if x <= 0.0 => return None,
            UnaryOp::Ln => x.ln(),
            UnaryOp::Sqrt if x < 0.0 => return None,
            UnaryOp::Sqrt => x.sqrt(),
            UnaryOp::Sign if x == 0.0 => 0.0,
            UnaryOp::Sign => x.signum(),
        };
        finite(y)
    }
}

/// A unary function of `inner`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Unary<I> {
    inner: I,
    op: UnaryOp,
}

/// Element-wise binary functions of [`Pair`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PairOp {
    /// The smaller of the two.
    Min,
    /// The larger of the two.
    Max,
}

/// The smaller or larger of `a` and `b` on each bar; `None` where either
/// is undefined.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pair<A, B> {
    a: A,
    b: B,
    op: PairOp,
}

impl<I> Shift<I> {
    /// See [`Indicator::shift`].
    pub fn new(inner: I, bars: usize) -> Self {
        Self { inner, bars }
    }
}

impl<I> Rolling<I> {
    /// See [`Indicator::highest`], [`Indicator::lowest`], [`Indicator::sum`].
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(inner: I, period: usize, window: Window) -> Self {
        assert!(period > 0, "Rolling period must be at least 1");
        Self {
            inner,
            period,
            window,
        }
    }
}

impl<I> Unary<I> {
    /// See the type.
    pub fn new(inner: I, op: UnaryOp) -> Self {
        Self { inner, op }
    }
}

impl<A, B> Pair<A, B> {
    /// See the type.
    pub fn new(a: A, b: B, op: PairOp) -> Self {
        Self { a, b, op }
    }
}

/// `Name(inner_key, args)`, or `None` when the input has no key.
fn derived_key(name: &str, inner: Option<String>, args: impl fmt::Display) -> Option<String> {
    Some(format!("{name}({}, {args})", inner?))
}

impl<I: Indicator<Output = f64>> Indicator for Shift<I> {
    type Output = f64;

    fn key(&self) -> Option<String> {
        derived_key("Shift", self.inner.key(), self.bars)
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.inner.tickers(out);
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        let end = series.len().checked_sub(self.bars).filter(|&n| n > 0)?;
        self.inner.value(series.get(..end)?)
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let inner = cached_history(&self.inner, series);
        (0..series.len())
            .map(|i| {
                i.checked_sub(self.bars)
                    .and_then(|j| inner.get(j).copied().flatten())
            })
            .collect()
    }
}

impl<I: Indicator<Output = f64>> Indicator for Rolling<I> {
    type Output = f64;

    fn key(&self) -> Option<String> {
        derived_key(
            "Rolling",
            self.inner.key(),
            format_args!("{}, {:?}", self.period, self.window),
        )
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.inner.tickers(out);
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        let window = self.inner.tail(series, self.period)?;
        let y = match self.window {
            Window::Highest => window.iter().copied().reduce(f64::max)?,
            Window::Lowest => window.iter().copied().reduce(f64::min)?,
            Window::Sum => window.iter().sum(),
        };
        finite(y)
    }

    /// One pass: a monotonic deque for highest and lowest, a running sum
    /// (with a count of the undefined values in the window).
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let inner = cached_history(&self.inner, series);
        let period = self.period;
        let mut out = Vec::with_capacity(inner.len());
        // (index, value) pairs, values non-increasing (highest) or
        // non-decreasing (lowest) from front to back.
        let mut deque: VecDeque<(usize, f64)> = VecDeque::new();
        let mut sum = 0.0;
        // Undefined values in the current window.
        let mut missing = 0usize;
        for (i, value) in inner.iter().enumerate() {
            // Bar `i - period` leaves the window.
            if let Some(j) = i.checked_sub(period) {
                match inner[j] {
                    Some(old) => sum -= old,
                    None => missing -= 1,
                }
            }
            match *value {
                Some(v) => {
                    sum += v;
                    let dominated = |b: f64| match self.window {
                        Window::Highest => b <= v,
                        Window::Lowest => b >= v,
                        Window::Sum => false,
                    };
                    while deque.back().is_some_and(|&(_, b)| dominated(b)) {
                        deque.pop_back();
                    }
                    deque.push_back((i, v));
                }
                None => {
                    // Every window holding this bar is undefined, so the
                    // deque can restart after it.
                    missing += 1;
                    deque.clear();
                }
            }
            let start = (i + 1).saturating_sub(period);
            while deque.front().is_some_and(|&(j, _)| j < start) {
                deque.pop_front();
            }
            let y = if i + 1 < period || missing > 0 {
                None
            } else {
                match self.window {
                    Window::Sum => finite(sum),
                    Window::Highest | Window::Lowest => deque.front().and_then(|&(_, v)| finite(v)),
                }
            };
            out.push(y);
        }
        out
    }
}

impl<I: Indicator<Output = f64>> Indicator for Unary<I> {
    type Output = f64;

    fn key(&self) -> Option<String> {
        derived_key("Unary", self.inner.key(), format_args!("{:?}", self.op))
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.inner.tickers(out);
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        self.op.apply(self.inner.value(series)?)
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        cached_history(&self.inner, series)
            .iter()
            .map(|v| self.op.apply((*v)?))
            .collect()
    }
}

impl<A, B> Indicator for Pair<A, B>
where
    A: Indicator<Output = f64>,
    B: Indicator<Output = f64>,
{
    type Output = f64;

    fn key(&self) -> Option<String> {
        let b = self.b.key()?;
        derived_key("Pair", self.a.key(), format_args!("{b}, {:?}", self.op))
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.a.tickers(out);
        self.b.tickers(out);
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        let a = self.a.value(series)?;
        let b = self.b.value(series)?;
        finite(pick(self.op, a, b))
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let a = cached_history(&self.a, series);
        let b = cached_history(&self.b, series);
        a.iter()
            .zip(b.iter())
            .map(|(x, y)| finite(pick(self.op, (*x)?, (*y)?)))
            .collect()
    }
}

/// The smaller or larger of `a` and `b`.
fn pick(op: PairOp, a: f64, b: f64) -> f64 {
    match op {
        PairOp::Min => a.min(b),
        PairOp::Max => a.max(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::{Source, average::Sma, tail_of, test_util};

    const CLOSES: [f64; 5] = [1.0, 3.0, 2.0, 5.0, 4.0];

    fn bars() -> Vec<Bar> {
        test_util::closes(&CLOSES)
    }

    fn values<I: Indicator<Output = f64>>(ind: &I, bars: &[Bar]) -> Vec<Option<f64>> {
        ind.history(&Series::new(bars))
    }

    /// Reproducible random walk of `n` bars around 100.
    fn walk(n: usize) -> Vec<Bar> {
        let mut seed: u64 = 7;
        let mut price = 100.0;
        (0..n)
            .map(|_| {
                seed = seed
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let unit = (seed >> 11) as f64 / (1u64 << 53) as f64;
                price += 2.0 * unit - 1.0;
                test_util::bar(price, price + 0.5, price - 0.5, price, 1000)
            })
            .collect()
    }

    /// The `check_history` of indicator/mod.rs tests, on the given bars.
    fn check_history<I>(ind: I, bars: &[Bar])
    where
        I: Indicator,
        I::Output: PartialEq + fmt::Debug,
    {
        let h = ind.history(&Series::new(bars));
        assert_eq!(h.len(), bars.len());
        for (i, v) in h.iter().enumerate() {
            assert_eq!(*v, ind.value(&bars[..=i]), "bar {i}");
        }
        assert_eq!(ind.tail(bars, 5), tail_of(&h, 5));
    }

    /// Like `check_history`, within float rounding: for running sums.
    fn check_history_approx<I: Indicator<Output = f64>>(ind: I, bars: &[Bar]) {
        let h = ind.history(&Series::new(bars));
        assert_eq!(h.len(), bars.len());
        for (i, v) in h.iter().enumerate() {
            match (*v, ind.value(&bars[..=i])) {
                (Some(a), Some(b)) => assert!(
                    (a - b).abs() <= 1e-9 * b.abs().max(1.0),
                    "bar {i}: {a} != {b}"
                ),
                (a, b) => assert_eq!(a, b, "bar {i}"),
            }
        }
    }

    #[test]
    fn shift_lags_history() {
        let bars = bars();
        assert_eq!(
            values(&Source::Close.shift(1), &bars),
            vec![None, Some(1.0), Some(3.0), Some(2.0), Some(5.0)]
        );
        assert_eq!(
            values(&Source::Close.shift(0), &bars),
            values(&Source::Close, &bars)
        );
        assert!(
            values(&Source::Close.shift(9), &bars)
                .iter()
                .all(Option::is_none)
        );
    }

    #[test]
    fn shift_value_reads_older_bar() {
        let bars = bars();
        let lag = Source::Close.shift(1);
        assert_eq!(lag.value(&bars), Some(5.0));
        assert_eq!(lag.value(&bars[..3]), Some(3.0));
        assert_eq!(lag.value(&bars[..1]), None);
        assert_eq!(lag.value(&[]), None);
        assert_eq!(Source::Close.shift(0).value(&bars), Some(4.0));
        assert_eq!(Source::Close.shift(9).value(&bars), None);
    }

    #[test]
    fn highest_lowest_sum_over_window() {
        let bars = bars();
        assert_eq!(
            values(&Source::Close.highest(3), &bars),
            vec![None, None, Some(3.0), Some(5.0), Some(5.0)]
        );
        assert_eq!(
            values(&Source::Close.lowest(3), &bars),
            vec![None, None, Some(1.0), Some(2.0), Some(2.0)]
        );
        assert_eq!(
            values(&Source::Close.sum(2), &bars),
            vec![None, Some(4.0), Some(5.0), Some(7.0), Some(9.0)]
        );
        assert_eq!(Source::Close.highest(3).value(&bars), Some(5.0));
        assert_eq!(Source::Close.lowest(3).value(&bars), Some(2.0));
        assert_eq!(Source::Close.sum(2).value(&bars), Some(9.0));
        assert_eq!(Source::Close.sum(2).value(&bars[..1]), None);
    }

    #[test]
    fn rolling_window_with_undefined_input_is_undefined() {
        // Sma(2) is undefined on the first bar only.
        let bars = bars();
        assert_eq!(
            values(&Sma::new(2), &bars),
            vec![None, Some(2.0), Some(2.5), Some(3.5), Some(4.5)]
        );
        assert_eq!(
            values(&Sma::new(2).highest(2), &bars),
            vec![None, None, Some(2.5), Some(3.5), Some(4.5)]
        );
        assert_eq!(
            values(&Sma::new(2).lowest(2), &bars),
            vec![None, None, Some(2.0), Some(2.5), Some(3.5)]
        );
        assert_eq!(
            values(&Sma::new(2).sum(2), &bars),
            vec![None, None, Some(4.5), Some(6.0), Some(8.0)]
        );
        assert_eq!(Sma::new(2).highest(2).value(&bars), Some(4.5));
        assert_eq!(Sma::new(2).sum(2).value(&bars[..2]), None);
    }

    #[test]
    fn unary_functions() {
        let bars = bars();
        assert_eq!(
            values(&Source::Close.minus(10.0).apply(UnaryOp::Abs), &bars),
            vec![Some(9.0), Some(7.0), Some(8.0), Some(5.0), Some(6.0)]
        );
        assert_eq!(
            Source::Close
                .minus(10.0)
                .apply(UnaryOp::Abs)
                .value(&bars[..1]),
            Some(9.0)
        );
        let zero = test_util::closes(&[0.0]);
        assert_eq!(Source::Close.apply(UnaryOp::Ln).value(&zero), None);
        assert_eq!(
            Source::Close
                .apply(UnaryOp::Ln)
                .value(&test_util::closes(&[1.0])),
            Some(0.0)
        );
        assert_eq!(
            Source::Close
                .apply(UnaryOp::Sqrt)
                .value(&test_util::closes(&[-4.0])),
            None
        );
        assert_eq!(
            Source::Close
                .apply(UnaryOp::Sqrt)
                .value(&test_util::closes(&[9.0])),
            Some(3.0)
        );
        assert_eq!(Source::Close.apply(UnaryOp::Sign).value(&zero), Some(0.0));
        assert_eq!(
            Source::Close
                .apply(UnaryOp::Sign)
                .value(&test_util::closes(&[-2.0])),
            Some(-1.0)
        );
    }

    #[test]
    fn pair_takes_min_or_max_per_bar() {
        let bars = bars();
        assert_eq!(
            values(&Source::Close.min_with(3.0), &bars),
            vec![Some(1.0), Some(3.0), Some(2.0), Some(3.0), Some(3.0)]
        );
        assert_eq!(
            values(&Source::Close.max_with(3.0), &bars),
            vec![Some(3.0), Some(3.0), Some(3.0), Some(5.0), Some(4.0)]
        );
        assert_eq!(Source::Close.min_with(3.0).value(&bars), Some(3.0));
        assert_eq!(Source::Close.max_with(3.0).value(&bars), Some(4.0));
        assert_eq!(
            values(&Sma::new(2).min_with(Source::Close), &bars),
            vec![None, Some(2.0), Some(2.0), Some(3.5), Some(4.0)]
        );
        assert_eq!(
            values(&Sma::new(2).max_with(Source::Close), &bars),
            vec![None, Some(3.0), Some(2.5), Some(5.0), Some(4.5)]
        );
        assert_eq!(Sma::new(2).min_with(Source::Close).value(&bars[..1]), None);
    }

    #[test]
    fn keys_identify_transforms() {
        assert!(Source::Close.shift(1).key().is_some());
        assert_ne!(Source::Close.shift(1).key(), Source::Close.shift(2).key());
        assert_ne!(
            Source::Close.highest(20).key(),
            Source::Close.highest(10).key()
        );
        assert_ne!(
            Source::Close.highest(20).key(),
            Source::Close.lowest(20).key()
        );
        assert_ne!(Source::Close.highest(20).key(), Source::Close.sum(20).key());
        assert!(Source::Close.apply(UnaryOp::Abs).key().is_some());
        assert_ne!(
            Source::Close.min_with(3.0).key(),
            Source::Close.max_with(3.0).key()
        );
        assert_ne!(
            Source::Close.min_with(3.0).key(),
            Source::Close.min_with(4.0).key()
        );
        assert!(Source::Close.min_with(Source::High).key().is_some());
    }

    #[test]
    fn map_input_has_no_key() {
        assert_eq!(Source::Close.map(|v| v).shift(1).key(), None);
        assert_eq!(Source::Close.map(|v| v).highest(3).key(), None);
        assert_eq!(Source::Close.map(|v| v).apply(UnaryOp::Abs).key(), None);
        assert_eq!(Source::Close.min_with(Source::Close.map(|v| v)).key(), None);
    }

    #[test]
    fn history_matches_value() {
        let bars = walk(300);
        check_history(Source::Close.highest(20), &bars);
        check_history(Source::Close.lowest(20), &bars);
        check_history(Source::Close.shift(3), &bars);
        check_history(Source::Close.shift(1).highest(20), &bars);
        check_history(Source::Close.min_with(Source::Close.shift(1)), &bars);
        check_history_approx(Source::Close.sum(20), &bars);
        check_history_approx(Sma::new(2).sum(5), &bars);
    }
}
