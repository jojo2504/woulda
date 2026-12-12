//! Arnaud Legoux moving average.

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{Indicator, Source, finite, window_history};
use crate::indicator::{Series, cached_history};

/// Arnaud Legoux moving average: a window average with Gaussian weights
/// centered at `offset * (period - 1)` (0 = oldest bar, 1 = newest), of
/// width `period / sigma`. Same definition as TradingView's `ta.alma`.
///
/// Warm-up: `period` bars.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Alma<I = Source> {
    period: usize,
    offset: f64,
    sigma: f64,
    input: I,
}

impl Alma {
    /// ALMA over `period` closes.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0, `offset` is not in `[0, 1]`, or `sigma` is
    /// not positive.
    pub fn new(period: usize, offset: f64, sigma: f64) -> Self {
        assert!(period > 0, "Alma period must be at least 1");
        assert!(
            (0.0..=1.0).contains(&offset),
            "Alma offset must be in [0, 1]"
        );
        assert!(
            sigma > 0.0 && sigma.is_finite(),
            "Alma sigma must be positive"
        );
        Self {
            period,
            offset,
            sigma,
            input: Source::Close,
        }
    }
}

impl<I> Alma<I> {
    /// Reads `input` instead of the close: a [`Source`] or any `f64`
    /// indicator.
    pub fn on<J: Indicator<Output = f64>>(self, input: J) -> Alma<J> {
        Alma {
            period: self.period,
            offset: self.offset,
            sigma: self.sigma,
            input,
        }
    }

    /// Result for one full window of input values, oldest first.
    fn of_window(&self, window: &[f64]) -> Option<f64> {
        let m = self.offset * (self.period as f64 - 1.0);
        let s = self.period as f64 / self.sigma;
        let (mut sum, mut norm) = (0.0, 0.0);
        for (i, v) in window.iter().enumerate() {
            let w = (-(i as f64 - m).powi(2) / (2.0 * s * s)).exp();
            sum += w * v;
            norm += w;
        }
        finite(sum / norm)
    }
}

impl Default for Alma {
    /// ALMA(9, 0.85, 6) on close.
    fn default() -> Self {
        Self::new(9, 0.85, 6.0)
    }
}

impl<I: Indicator<Output = f64>> Indicator for Alma<I> {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!(
            "{:?}({})",
            (self.period, self.offset, self.sigma),
            self.input.key()?
        ))
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.input.tickers(out);
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        self.of_window(&self.input.tail(series, self.period)?)
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        // Precompute the Gaussian weights once instead of calling `exp()` on every bar.
        let m = self.offset * (self.period as f64 - 1.0);
        let s = self.period as f64 / self.sigma;
        let denom = 2.0 * s * s;
        let mut weights = Vec::with_capacity(self.period);
        let mut norm = 0.0;
        for i in 0..self.period {
            let w = (-(i as f64 - m).powi(2) / denom).exp();
            weights.push(w);
            norm += w;
        }
        window_history(
            &cached_history(&self.input, series),
            self.period,
            |window| {
                let mut sum = 0.0;
                for (&w, &v) in weights.iter().zip(window) {
                    sum += w * v;
                }
                finite(sum / norm)
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes};

    #[test]
    fn warm_up() {
        assert_eq!(Alma::new(3, 0.85, 6.0).value(&closes(&[1.0, 2.0])), None);
        assert!(
            Alma::new(3, 0.85, 6.0)
                .value(&closes(&[1.0, 2.0, 3.0]))
                .is_some()
        );
    }

    #[test]
    fn centered_weights_are_symmetric() {
        // offset 0.5 on 3 values: weights e^-x, 1, e^-x, so the mean of a
        // straight line is its middle value.
        approx(
            Alma::new(3, 0.5, 6.0)
                .value(&closes(&[1.0, 2.0, 3.0]))
                .unwrap(),
            2.0,
        );
    }

    #[test]
    fn hand_computed() {
        // period 2, offset 1, sigma 1: m = 1, s = 2.
        // weights: e^(-1/8) for the oldest, 1 for the newest.
        let w = (-1.0f64 / 8.0).exp();
        approx(
            Alma::new(2, 1.0, 1.0).value(&closes(&[1.0, 3.0])).unwrap(),
            (w + 3.0) / (w + 1.0),
        );
    }
}
