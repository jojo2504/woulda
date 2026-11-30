//! Hull moving average.

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{Indicator, Source, finite, tail_of, weighted_mean, window_history};
use crate::indicator::{Series, cached_history};

/// Hull moving average: a WMA of `2 * WMA(period / 2) - WMA(period)`
/// over `sqrt(period)` values. Smooth, with little lag.
///
/// Warm-up: `period + floor(sqrt(period)) - 1` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hma<I = Source> {
    period: usize,
    input: I,
}

impl Hma {
    /// HMA over `period` closes.
    ///
    /// # Panics
    ///
    /// Panics if `period` is less than 2.
    pub fn new(period: usize) -> Self {
        assert!(period >= 2, "Hma period must be at least 2");
        Self {
            period,
            input: Source::Close,
        }
    }
}

impl<I> Hma<I> {
    /// Reads `input` instead of the close: a [`Source`] or any `f64`
    /// indicator.
    pub fn on<J: Indicator<Output = f64>>(self, input: J) -> Hma<J> {
        Hma {
            period: self.period,
            input,
        }
    }
}

impl Default for Hma {
    /// HMA(9) on close.
    fn default() -> Self {
        Self::new(9)
    }
}

impl<I: Indicator<Output = f64>> Indicator for Hma<I> {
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
        let input = cached_history(&self.input, series);
        let half = window_history(&input, self.period / 2, weighted_mean);
        let full = window_history(&input, self.period, weighted_mean);
        let raw: Vec<Option<f64>> = half
            .iter()
            .zip(&full)
            .map(|(h, f)| finite(2.0 * (*h)? - (*f)?))
            .collect();
        let root = (self.period as f64).sqrt().floor() as usize;
        window_history(&raw, root, weighted_mean)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes};

    #[test]
    fn warm_up() {
        // period 4: 4 + 2 - 1 = 5 bars.
        assert_eq!(Hma::new(4).value(&closes(&[1.0, 2.0, 3.0, 4.0])), None);
        assert!(
            Hma::new(4)
                .value(&closes(&[1.0, 2.0, 3.0, 4.0, 5.0]))
                .is_some()
        );
    }

    #[test]
    fn hand_computed() {
        // period 4 on [1..5]: WMA(2) at idx 3 = (3 + 2*4)/3 = 11/3, at idx 4 = 14/3.
        // WMA(4) at idx 3 = (1+4+9+16)/10 = 3, at idx 4 = 4.
        // raw = 2*WMA(2) - WMA(4): 13/3, 16/3. WMA(2) of raw = (13/3 + 32/3)/3 = 5.
        approx(
            Hma::new(4)
                .value(&closes(&[1.0, 2.0, 3.0, 4.0, 5.0]))
                .unwrap(),
            5.0,
        );
    }

    #[test]
    fn flat_series_is_flat() {
        approx(Hma::new(9).value(&closes(&[7.0; 20])).unwrap(), 7.0);
    }

    #[test]
    #[should_panic]
    fn period_one_panics() {
        Hma::new(1);
    }
}
