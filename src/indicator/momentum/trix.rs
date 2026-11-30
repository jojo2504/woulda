//! TRIX.

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{Indicator, Source, defined, ema_series, finite, pad, tail_of};
use crate::indicator::{Series, cached_history};

/// TRIX: percent change, from one bar to the next, of a triple-smoothed
/// EMA: `100 * (e3 - e3[1]) / e3[1]` with `e3 = EMA(EMA(EMA(x)))`.
///
/// Warm-up: `3 * period - 1` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trix<I = Source> {
    period: usize,
    input: I,
}

impl Trix {
    /// TRIX over `period` closes.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "Trix period must be at least 1");
        Self {
            period,
            input: Source::Close,
        }
    }
}

impl<I> Trix<I> {
    /// Reads `input` instead of the close: a [`Source`] or any `f64`
    /// indicator.
    pub fn on<J: Indicator<Output = f64>>(self, input: J) -> Trix<J> {
        Trix {
            period: self.period,
            input,
        }
    }
}

impl Default for Trix {
    /// TRIX(18) on close.
    fn default() -> Self {
        Self::new(18)
    }
}

impl<I: Indicator<Output = f64>> Indicator for Trix<I> {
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

    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let v = defined(&cached_history(&self.input, series));
        let e1 = ema_series(&v, self.period);
        let e3 = ema_series(&ema_series(&e1, self.period), self.period);
        let out = e3.windows(2).map(|w| finite(100.0 * (w[1] - w[0]) / w[0]));
        pad(series.len(), out.collect::<Vec<_>>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes};

    #[test]
    fn warm_up() {
        // period 2: 3 * 2 - 1 = 5 bars.
        let bars = closes(&[1.0, 2.0, 3.0, 4.0, 5.0]);
        assert_eq!(Trix::new(2).value(&bars[..4]), None);
        assert!(Trix::new(2).value(&bars).is_some());
    }

    #[test]
    fn period_one_is_plain_change() {
        // EMA(1) is the input itself: TRIX(1) is the percent change.
        approx(Trix::new(1).value(&closes(&[4.0, 5.0])).unwrap(), 25.0);
    }

    #[test]
    fn flat_series_is_zero() {
        approx(Trix::new(3).value(&closes(&[5.0; 12])).unwrap(), 0.0);
    }
}
