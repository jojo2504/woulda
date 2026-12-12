//! Rate of change.

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{Indicator, Source, finite};
use crate::indicator::{Series, cached_history};

/// Rate of change in percent: `100 * (x_now - x_then) / x_then`, where
/// `x_then` is the value `period` bars ago. `None` if `x_then` is 0.
///
/// Warm-up: needs `period + 1` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Roc<I = Source> {
    period: usize,
    input: I,
}

impl Roc {
    /// Rate of change over `period` bars of closes.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "Roc period must be at least 1");
        Self {
            period,
            input: Source::Close,
        }
    }
}

impl<I> Roc<I> {
    /// Reads `input` instead of the close: a [`Source`] or any `f64`
    /// indicator, e.g. `.on(Source::Volume)` or `.on(Rsi::default())`.
    pub fn on<J: Indicator<Output = f64>>(self, input: J) -> Roc<J> {
        Roc {
            period: self.period,
            input,
        }
    }
}

impl Default for Roc {
    /// Rate of change over 12 bars of closes.
    fn default() -> Self {
        Self::new(12)
    }
}

impl<I: Indicator<Output = f64>> Roc<I> {
    /// Result for one full window of input values, oldest first.
    fn of_window(&self, window: &[f64]) -> Option<f64> {
        let then = *window.first()?;
        let now = *window.last()?;
        if then == 0.0 {
            return None;
        }
        finite(100.0 * (now - then) / then)
    }
}

impl<I: Indicator<Output = f64>> Indicator for Roc<I> {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{:?}({})", self.period, self.input.key()?))
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.input.tickers(out);
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        self.of_window(&self.input.tail(series, self.period + 1)?)
    }

    // Direct O(n) pass over the input's history without intermediate buffers.
    // Note: matches `window_history(..., period + 1, ...)` semantics: any gap
    // inside `i - period ..= i` makes bar `i` `None`.
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let input = cached_history(&self.input, series);
        let n = input.len();
        let p = self.period;
        let mut out = Vec::with_capacity(n);
        let mut run = 0usize;
        for i in 0..n {
            if let Some(now) = input[i] {
                run += 1;
                if run > p {
                    let then = input[i - p].unwrap_or(0.0);
                    out.push(if then == 0.0 {
                        None
                    } else {
                        finite(100.0 * (now - then) / then)
                    });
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes};

    #[test]
    fn warm_up() {
        assert_eq!(Roc::new(2).value(&closes(&[1.0, 2.0])), None);
        assert!(Roc::new(2).value(&closes(&[1.0, 2.0, 3.0])).is_some());
    }

    #[test]
    fn percent_change() {
        // 100 * (12 - 10) / 10 = 20.
        approx(
            Roc::new(2).value(&closes(&[10.0, 11.0, 12.0])).unwrap(),
            20.0,
        );
        // Falling: 100 * (9 - 10) / 10 = -10, using the two last bars only.
        approx(
            Roc::new(1).value(&closes(&[50.0, 10.0, 9.0])).unwrap(),
            -10.0,
        );
    }

    #[test]
    fn flat_series_is_zero() {
        approx(Roc::new(3).value(&closes(&[4.0; 4])).unwrap(), 0.0);
    }

    #[test]
    fn zero_base_is_none() {
        // x_then = 0 for period 2 on [0,1,2].
        assert_eq!(Roc::new(2).value(&closes(&[0.0, 1.0, 2.0])), None);
    }

    #[test]
    fn non_finite_is_none() {
        assert_eq!(Roc::new(2).value(&closes(&[f64::NAN, 1.0, 2.0])), None);
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        Roc::new(0);
    }
}
