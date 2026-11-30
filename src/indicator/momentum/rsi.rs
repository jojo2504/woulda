//! Relative strength index.

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{Indicator, Source, defined, finite, pad, tail_of, wilder_series};
use crate::indicator::{Series, cached_history};

/// Relative strength index: `100 - 100 / (1 + avg_gain / avg_loss)`, where
/// `avg_gain` and `avg_loss` are the Wilder-smoothed average gain and loss
/// of the last `period` bar-to-bar changes.
///
/// Output is in `[0, 100]`. If `avg_loss` is 0, the result is 100 when
/// `avg_gain` is positive and 50 when both averages are 0.
///
/// Warm-up: `period + 1` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rsi<I = Source> {
    period: usize,
    input: I,
}

impl Rsi {
    /// RSI over `period` changes, on close.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "Rsi period must be at least 1");
        Self {
            period,
            input: Source::Close,
        }
    }
}

impl<I> Rsi<I> {
    /// Reads `input` instead of the close: a [`Source`] or any `f64`
    /// indicator, e.g. `.on(Source::Volume)` or `.on(Rsi::default())`.
    pub fn on<J: Indicator<Output = f64>>(self, input: J) -> Rsi<J> {
        Rsi {
            period: self.period,
            input,
        }
    }
}

impl Default for Rsi {
    /// RSI(14) on close.
    fn default() -> Self {
        Self::new(14)
    }
}

impl<I: Indicator<Output = f64>> Indicator for Rsi<I> {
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

    // Wilder smoothing depends on the whole history: compute every bar in one pass.
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let values = defined(&cached_history(&self.input, series));
        let deltas: Vec<f64> = values
            .iter()
            .zip(values.iter().skip(1))
            .map(|(prev, next)| next - prev)
            .collect();
        // `f64::max` ignores NaN and would turn it into a zero change,
        // so keep NaN as NaN: it then poisons every later average.
        let clip = |d: f64| if d.is_nan() { d } else { d.max(0.0) };
        let gains: Vec<f64> = deltas.iter().map(|&d| clip(d)).collect();
        let losses: Vec<f64> = deltas.iter().map(|&d| clip(-d)).collect();
        let avg_gain = wilder_series(&gains, self.period);
        let avg_loss = wilder_series(&losses, self.period);
        pad(
            series.len(),
            avg_gain
                .into_iter()
                .zip(avg_loss)
                .map(|(g, l)| finite(rsi(g, l))),
        )
    }
}

/// RSI from the two averages. Non-finite averages give `NaN`.
fn rsi(avg_gain: f64, avg_loss: f64) -> f64 {
    if !(avg_gain.is_finite() && avg_loss.is_finite()) {
        f64::NAN
    } else if avg_loss == 0.0 {
        if avg_gain > 0.0 { 100.0 } else { 50.0 }
    } else {
        100.0 - 100.0 / (1.0 + avg_gain / avg_loss)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes};

    #[test]
    fn warm_up() {
        // period 2 needs 3 bars (2 changes).
        assert_eq!(Rsi::new(2).value(&closes(&[1.0, 2.0])), None);
        assert!(Rsi::new(2).value(&closes(&[1.0, 2.0, 3.0])).is_some());
    }

    #[test]
    fn strictly_rising_is_100() {
        approx(
            Rsi::new(3)
                .value(&closes(&[1.0, 2.0, 3.0, 4.0, 5.0]))
                .unwrap(),
            100.0,
        );
    }

    #[test]
    fn flat_is_50() {
        approx(Rsi::new(3).value(&closes(&[5.0; 5])).unwrap(), 50.0);
    }

    #[test]
    fn strictly_falling_is_0() {
        approx(
            Rsi::new(3)
                .value(&closes(&[5.0, 4.0, 3.0, 2.0, 1.0]))
                .unwrap(),
            0.0,
        );
    }

    #[test]
    fn mixed_hand_computed() {
        // Closes 10, 12, 11, 13, 12, period 2 (Wilder alpha = 1/2).
        // Changes +2, -1, +2, -1 -> gains 2, 0, 2, 0; losses 0, 1, 0, 1.
        // Gains: seed mean(2, 0) = 1; then 1 + 0.5*(2-1) = 1.5; then 1.5 + 0.5*(0-1.5) = 0.75.
        // Losses: seed mean(0, 1) = 0.5; then 0.5 + 0.5*(0-0.5) = 0.25; then 0.25 + 0.5*(1-0.25) = 0.625.
        // RS = 0.75 / 0.625 = 1.2, so RSI = 100 - 100 / 2.2 = 600 / 11.
        approx(
            Rsi::new(2)
                .value(&closes(&[10.0, 12.0, 11.0, 13.0, 12.0]))
                .unwrap(),
            600.0 / 11.0,
        );
    }

    #[test]
    fn nan_is_none() {
        assert_eq!(Rsi::new(2).value(&closes(&[1.0, f64::NAN, 2.0, 3.0])), None);
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        Rsi::new(0);
    }
}
