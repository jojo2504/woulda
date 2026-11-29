//! Simple moving average.

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{Indicator, Source, finite, mean};
use crate::indicator::{Series, cached_history};

/// Simple moving average: mean of the last `period` values.
///
/// Warm-up: needs `period` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sma<I = Source> {
    period: usize,
    input: I,
}

impl Sma {
    /// SMA over `period` closes.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "Sma period must be at least 1");
        Self {
            period,
            input: Source::Close,
        }
    }
}

impl<I> Sma<I> {
    /// Reads `input` instead of the close: a [`Source`] or any `f64`
    /// indicator, e.g. `.on(Source::Volume)` or `.on(Rsi::default())`.
    pub fn on<J: Indicator<Output = f64>>(self, input: J) -> Sma<J> {
        Sma {
            period: self.period,
            input,
        }
    }
}

impl Default for Sma {
    /// SMA(20) on close.
    fn default() -> Self {
        Self::new(20)
    }
}

impl<I: Indicator<Output = f64>> Sma<I> {
    /// Result for one full window of input values, oldest first.
    fn of_window(&self, window: &[f64]) -> Option<f64> {
        mean(window)
    }
}

impl<I: Indicator<Output = f64>> Indicator for Sma<I> {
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

    // Rolling sum: O(n) whatever the period. It can differ from `value`
    // in the last bits of the float, from summing in a different order.
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let input = cached_history(&self.input, series);
        let p = self.period;
        let mut out = Vec::with_capacity(input.len());
        // Sum of the last `run` values, all defined.
        let (mut sum, mut run) = (0.0, 0);
        for (i, v) in input.iter().enumerate() {
            let Some(x) = *v else {
                (sum, run) = (0.0, 0);
                out.push(None);
                continue;
            };
            sum += x;
            run += 1;
            if run > p {
                sum -= input[i - p].unwrap_or(0.0);
                run = p;
            }
            out.push(if run == p {
                finite(sum / p as f64)
            } else {
                None
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, bar, closes};

    #[test]
    fn warm_up() {
        assert_eq!(Sma::new(3).value(&closes(&[1.0, 2.0])), None);
    }

    #[test]
    fn mean_of_last_window() {
        approx(
            Sma::new(3).value(&closes(&[10.0, 1.0, 2.0, 3.0])).unwrap(),
            2.0,
        );
    }

    #[test]
    fn other_source() {
        let s = vec![bar(0.0, 0.0, 0.0, 0.0, 10), bar(0.0, 0.0, 0.0, 0.0, 30)];
        approx(Sma::new(2).on(Source::Volume).value(&s).unwrap(), 20.0);
    }

    #[test]
    fn non_finite_is_none() {
        assert_eq!(Sma::new(2).value(&closes(&[f64::NAN, 1.0])), None);
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        Sma::new(0);
    }
}
