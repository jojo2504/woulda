//! True strength index.

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{Indicator, Source, defined, ema_series, finite, pad, tail_of};
use crate::indicator::{Series, cached_history};

/// True strength index: double-smoothed momentum over double-smoothed
/// absolute momentum, from -100 to 100.
///
/// `TSI = 100 * EMA(EMA(x - x[1], long), short) / EMA(EMA(|x - x[1]|, long), short)`.
///
/// Warm-up: `long + short` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tsi<I = Source> {
    long: usize,
    short: usize,
    input: I,
}

impl Tsi {
    /// TSI with the given long and short smoothing periods, on close.
    ///
    /// # Panics
    ///
    /// Panics if a period is 0.
    pub fn new(long: usize, short: usize) -> Self {
        assert!(long > 0 && short > 0, "Tsi periods must be at least 1");
        Self {
            long,
            short,
            input: Source::Close,
        }
    }
}

impl<I> Tsi<I> {
    /// Reads `input` instead of the close: a [`Source`] or any `f64`
    /// indicator.
    pub fn on<J: Indicator<Output = f64>>(self, input: J) -> Tsi<J> {
        Tsi {
            long: self.long,
            short: self.short,
            input,
        }
    }
}

impl Default for Tsi {
    /// TSI(25, 13) on close.
    fn default() -> Self {
        Self::new(25, 13)
    }
}

impl<I: Indicator<Output = f64>> Indicator for Tsi<I> {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!(
            "{:?}({})",
            (self.long, self.short),
            self.input.key()?
        ))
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
        let change: Vec<f64> = v.windows(2).map(|w| w[1] - w[0]).collect();
        let abs: Vec<f64> = change.iter().map(|c| c.abs()).collect();
        let smooth = |x: &[f64]| ema_series(&ema_series(x, self.long), self.short);
        let out = smooth(&change)
            .into_iter()
            .zip(smooth(&abs))
            .map(|(num, den)| finite(100.0 * num / den))
            .collect::<Vec<_>>();
        pad(series.len(), out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes};

    #[test]
    fn warm_up() {
        // long 2 + short 2 = 4 bars.
        let bars = closes(&[1.0, 2.0, 3.0, 4.0]);
        assert_eq!(Tsi::new(2, 2).value(&bars[..3]), None);
        assert!(Tsi::new(2, 2).value(&bars).is_some());
    }

    #[test]
    fn steady_rise_is_100() {
        let bars = closes(&(1..=20).map(f64::from).collect::<Vec<_>>());
        approx(Tsi::new(5, 3).value(&bars).unwrap(), 100.0);
    }

    #[test]
    fn hand_computed() {
        // long 1, short 1: no smoothing, TSI = 100 * sign of the last change.
        approx(Tsi::new(1, 1).value(&closes(&[3.0, 1.0])).unwrap(), -100.0);
    }

    #[test]
    fn flat_series_is_none() {
        assert_eq!(Tsi::new(2, 2).value(&closes(&[5.0; 10])), None);
    }
}
