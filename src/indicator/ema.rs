//! Exponential moving average.

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{Indicator, Source, defined, ema_series, finite, pad, tail_of};
use crate::indicator::{Series, cached_history};

/// Exponential moving average, seeded with the SMA of the first `period`
/// values, then `alpha = 2 / (period + 1)`.
///
/// Warm-up: needs `period` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ema<I = Source> {
    period: usize,
    input: I,
}

impl Ema {
    /// EMA over `period` closes.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "Ema period must be at least 1");
        Self {
            period,
            input: Source::Close,
        }
    }
}

impl<I> Ema<I> {
    /// Reads `input` instead of the close: a [`Source`] or any `f64`
    /// indicator, e.g. `.on(Source::Volume)` or `.on(Rsi::default())`.
    pub fn on<J: Indicator<Output = f64>>(self, input: J) -> Ema<J> {
        Ema {
            period: self.period,
            input,
        }
    }
}

impl Default for Ema {
    /// EMA(20) on close.
    fn default() -> Self {
        Self::new(20)
    }
}

impl<I: Indicator<Output = f64>> Indicator for Ema<I> {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{:?}({})", self.period, self.input.key()?))
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.input.tickers(out);
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        self.history(&Series::new(series)).pop().flatten()
    }

    fn tail(&self, series: &[Bar], n: usize) -> Option<Vec<f64>> {
        tail_of(&self.history(&Series::new(series)), n)
    }

    // The EMA depends on the whole history: compute every bar in one pass.
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let values = defined(&cached_history(&self.input, series));
        pad(
            series.len(),
            ema_series(&values, self.period).into_iter().map(finite),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes};

    #[test]
    fn warm_up() {
        assert_eq!(Ema::new(3).value(&closes(&[1.0, 2.0])), None);
        assert!(Ema::new(3).value(&closes(&[1.0, 2.0, 3.0])).is_some());
    }

    #[test]
    fn seed_then_smooth() {
        // [1,2,3,4], period 3: seed mean(1,2,3)=2, alpha 0.5, 2 + 0.5*(4-2) = 3.
        approx(
            Ema::new(3).value(&closes(&[1.0, 2.0, 3.0, 4.0])).unwrap(),
            3.0,
        );
        // [1,2,3,4], period 2: seed mean(1,2)=1.5, alpha 2/3.
        // 1.5 + (2/3)*(3-1.5) = 2.5; then 2.5 + (2/3)*(4-2.5) = 3.5.
        approx(
            Ema::new(2).value(&closes(&[1.0, 2.0, 3.0, 4.0])).unwrap(),
            3.5,
        );
    }

    #[test]
    fn flat_series_is_flat() {
        approx(Ema::new(4).value(&closes(&[7.0; 10])).unwrap(), 7.0);
    }

    #[test]
    fn non_finite_is_none() {
        // A gap after the first value poisons every later value.
        assert_eq!(Ema::new(2).value(&closes(&[1.0, f64::NAN, 2.0, 3.0])), None);
    }

    #[test]
    fn leading_gap_is_warm_up() {
        // Undefined values before the first defined one count as warm-up.
        approx(
            Ema::new(2).value(&closes(&[f64::NAN, 1.0, 2.0])).unwrap(),
            1.5,
        );
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        Ema::new(0);
    }
}
