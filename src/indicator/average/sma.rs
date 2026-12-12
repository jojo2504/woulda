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
        let n = input.len();
        let p = self.period;
        if n < p {
            return vec![None; n];
        }
        let inv_p = 1.0 / p as f64;
        let mut out = Vec::with_capacity(n);
        let mut sum = 0.0;
        let mut run = 0usize;
        let mut i = 0usize;
        while i < n {
            if let Some(x) = input[i] {
                sum += x;
                run += 1;
                if run == p {
                    out.push(finite(sum * inv_p));
                    i += 1;
                    // Tight 4-way unrolled prefix-sum loop while the window stays gap-free.
                    while i + 4 <= n {
                        if let (Some(n0), Some(n1), Some(n2), Some(n3)) =
                            (input[i], input[i + 1], input[i + 2], input[i + 3])
                        {
                            let d0 = n0 - input[i - p].unwrap_or(0.0);
                            let d1 = n1 - input[i + 1 - p].unwrap_or(0.0);
                            let d2 = n2 - input[i + 2 - p].unwrap_or(0.0);
                            let d3 = n3 - input[i + 3 - p].unwrap_or(0.0);
                            let d01 = d0 + d1;
                            let d23 = d2 + d3;
                            let s0 = sum + d0;
                            let s1 = sum + d01;
                            let s2 = s1 + d2;
                            let s3 = sum + (d01 + d23);
                            sum = s3;
                            out.extend_from_slice(&[
                                finite(s0 * inv_p),
                                finite(s1 * inv_p),
                                finite(s2 * inv_p),
                                finite(s3 * inv_p),
                            ]);
                            i += 4;
                        } else {
                            break;
                        }
                    }
                    while i < n {
                        let Some(next) = input[i] else {
                            (sum, run) = (0.0, 0);
                            out.push(None);
                            i += 1;
                            break;
                        };
                        let old = input[i - p].unwrap_or(0.0);
                        sum += next - old;
                        out.push(finite(sum * inv_p));
                        i += 1;
                    }
                    continue;
                }
                out.push(None);
            } else {
                (sum, run) = (0.0, 0);
                out.push(None);
            }
            i += 1;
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
