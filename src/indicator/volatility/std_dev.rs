//! Standard deviation.

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{Indicator, Source, rolling_mean_and_std_history, std_dev};
use crate::indicator::{Series, cached_history};

/// Population standard deviation of the last `period` values.
///
/// Warm-up: needs `period` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StdDev<I = Source> {
    period: usize,
    input: I,
}

impl StdDev {
    /// Standard deviation over `period` closes.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "StdDev period must be at least 1");
        Self {
            period,
            input: Source::Close,
        }
    }
}

impl<I> StdDev<I> {
    /// Reads `input` instead of the close: a [`Source`] or any `f64`
    /// indicator, e.g. `.on(Source::Volume)` or `.on(Rsi::default())`.
    pub fn on<J: Indicator<Output = f64>>(self, input: J) -> StdDev<J> {
        StdDev {
            period: self.period,
            input,
        }
    }
}

impl Default for StdDev {
    /// Standard deviation over 20 closes.
    fn default() -> Self {
        Self::new(20)
    }
}

impl<I: Indicator<Output = f64>> StdDev<I> {
    /// Result for one full window of input values, oldest first.
    fn of_window(&self, window: &[f64]) -> Option<f64> {
        std_dev(window)
    }
}

impl<I: Indicator<Output = f64>> Indicator for StdDev<I> {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{:?}({})", self.period, self.input.key()?))
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.input.tickers(out);
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        self.of_window(&self.input.tail(series, self.period)?)
    }

    // Rolling O(n) pass for period > 8; exact per-window pass for small periods.
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        rolling_mean_and_std_history(
            &cached_history(&self.input, series),
            self.period,
            |_, sd| Some(sd),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes};

    #[test]
    fn warm_up() {
        assert_eq!(StdDev::new(3).value(&closes(&[1.0, 2.0])), None);
        assert!(StdDev::new(3).value(&closes(&[1.0, 2.0, 3.0])).is_some());
    }

    #[test]
    fn population_formula() {
        // [1,2,3]: mean 2, squared deviations 1,0,1, variance 2/3.
        approx(
            StdDev::new(3).value(&closes(&[1.0, 2.0, 3.0])).unwrap(),
            (2.0f64 / 3.0).sqrt(),
        );
    }

    #[test]
    fn only_last_window_counts() {
        // Window [2,4]: mean 3, deviations -1,1, variance 1, std 1. The 100 is outside.
        approx(
            StdDev::new(2).value(&closes(&[100.0, 2.0, 4.0])).unwrap(),
            1.0,
        );
    }

    #[test]
    fn flat_series_is_zero() {
        approx(StdDev::new(4).value(&closes(&[5.0; 4])).unwrap(), 0.0);
    }

    #[test]
    fn non_finite_is_none() {
        assert_eq!(StdDev::new(2).value(&closes(&[f64::NAN, 1.0])), None);
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        StdDev::new(0);
    }
}
