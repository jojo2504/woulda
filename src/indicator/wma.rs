//! Linearly weighted moving average.

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{Indicator, Source, finite, window_history};
use crate::indicator::{Series, cached_history};

/// Linearly weighted moving average: the last `period` values, weighted
/// `1..=period` with the newest value weighted `period`.
///
/// Warm-up: needs `period` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wma<I = Source> {
    period: usize,
    input: I,
}

impl Wma {
    /// WMA over `period` closes.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "Wma period must be at least 1");
        Self {
            period,
            input: Source::Close,
        }
    }
}

impl<I> Wma<I> {
    /// Reads `input` instead of the close: a [`Source`] or any `f64`
    /// indicator, e.g. `.on(Source::Volume)` or `.on(Rsi::default())`.
    pub fn on<J: Indicator<Output = f64>>(self, input: J) -> Wma<J> {
        Wma {
            period: self.period,
            input,
        }
    }
}

impl Default for Wma {
    /// WMA(20) on close.
    fn default() -> Self {
        Self::new(20)
    }
}

impl<I: Indicator<Output = f64>> Wma<I> {
    /// Result for one full window of input values, oldest first.
    fn of_window(&self, window: &[f64]) -> Option<f64> {
        let weighted: f64 = window
            .iter()
            .enumerate()
            .map(|(i, v)| (i + 1) as f64 * v)
            .sum();
        let n = self.period as f64;
        finite(weighted / (n * (n + 1.0) / 2.0))
    }
}

impl<I: Indicator<Output = f64>> Indicator for Wma<I> {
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

    // One pass over the input's history, instead of one input history per bar.
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        window_history(&cached_history(&self.input, series), self.period, |w| {
            self.of_window(w)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes};

    #[test]
    fn warm_up() {
        assert_eq!(Wma::new(3).value(&closes(&[1.0, 2.0])), None);
        assert!(Wma::new(3).value(&closes(&[1.0, 2.0, 3.0])).is_some());
    }

    #[test]
    fn linear_weights() {
        // [1,2,3], period 3: (1*1 + 2*2 + 3*3) / 6 = 14/6.
        approx(
            Wma::new(3).value(&closes(&[1.0, 2.0, 3.0])).unwrap(),
            14.0 / 6.0,
        );
    }

    #[test]
    fn only_last_window_counts() {
        // Window [1,2], weights 1,2: (1*1 + 2*2) / 3 = 5/3. The 10 is outside.
        approx(
            Wma::new(2).value(&closes(&[10.0, 1.0, 2.0])).unwrap(),
            5.0 / 3.0,
        );
    }

    #[test]
    fn flat_series_is_flat() {
        approx(Wma::new(5).value(&closes(&[4.0; 5])).unwrap(), 4.0);
    }

    #[test]
    fn non_finite_is_none() {
        assert_eq!(Wma::new(2).value(&closes(&[1.0, f64::NAN])), None);
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        Wma::new(0);
    }
}
