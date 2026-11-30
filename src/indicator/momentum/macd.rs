//! Moving average convergence/divergence (MACD).

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{Indicator, Source, defined, ema_series, finite, pad, tail_of};
use crate::indicator::{Series, cached_history};

/// MACD: fast EMA minus slow EMA, the EMA of that line, and their difference.
///
/// `macd = EMA(fast) - EMA(slow)`, `signal = EMA(macd, signal)`,
/// `histogram = macd - signal`.
///
/// Warm-up: `slow + signal - 1` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Macd<I = Source> {
    fast: usize,
    slow: usize,
    signal: usize,
    input: I,
}

impl Macd {
    /// MACD with the given fast, slow and signal periods, on close.
    ///
    /// # Panics
    ///
    /// Panics if any period is 0, or if `fast` is not less than `slow`.
    pub fn new(fast: usize, slow: usize, signal: usize) -> Self {
        assert!(
            fast > 0 && slow > 0 && signal > 0,
            "Macd periods must be at least 1"
        );
        assert!(
            fast < slow,
            "Macd fast period must be less than slow period"
        );
        Self {
            fast,
            slow,
            signal,
            input: Source::Close,
        }
    }
}

impl<I> Macd<I> {
    /// Reads `input` instead of the close: a [`Source`] or any `f64`
    /// indicator, e.g. `.on(Source::Volume)` or `.on(Rsi::default())`.
    pub fn on<J: Indicator<Output = f64>>(self, input: J) -> Macd<J> {
        Macd {
            fast: self.fast,
            slow: self.slow,
            signal: self.signal,
            input,
        }
    }
}

impl Default for Macd {
    /// MACD(12, 26, 9) on close.
    fn default() -> Self {
        Self::new(12, 26, 9)
    }
}

/// One MACD reading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MacdOutput {
    /// MACD line: fast EMA minus slow EMA.
    pub macd: f64,
    /// Signal line: EMA of the MACD line.
    pub signal: f64,
    /// `macd - signal`.
    pub histogram: f64,
}

impl<I: Indicator<Output = f64>> Indicator for Macd<I> {
    type Output = MacdOutput;

    fn key(&self) -> Option<String> {
        Some(format!(
            "{:?}({})",
            (self.fast, self.slow, self.signal),
            self.input.key()?
        ))
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.input.tickers(out);
    }

    fn value(&self, series: &[Bar]) -> Option<MacdOutput> {
        self.history(&Series::new(series)).pop().flatten()
    }

    fn tail(&self, series: &[Bar], n: usize) -> Option<Vec<MacdOutput>> {
        tail_of(&self.history(&Series::new(series)), n)
    }

    // EMAs depend on the whole history: compute every bar in one pass.
    fn history(&self, series: &Series<'_>) -> Vec<Option<MacdOutput>> {
        let v = defined(&cached_history(&self.input, series));
        let fast = ema_series(&v, self.fast);
        let slow = ema_series(&v, self.slow);
        // slow[j] is at input index j + slow - 1. The fast EMA at that same
        // input index is fast[j + slow - fast]. `new` asserts fast < slow.
        let offset = self.slow - self.fast;
        let macd_line: Vec<f64> = slow
            .iter()
            .zip(fast.iter().skip(offset))
            .map(|(s, f)| f - s)
            .collect();
        let signal = ema_series(&macd_line, self.signal);
        // signal[k] lines up with macd_line[k + signal - 1].
        let out = macd_line
            .iter()
            .skip(self.signal - 1)
            .zip(signal)
            .map(|(&macd, signal)| {
                Some(MacdOutput {
                    macd: finite(macd)?,
                    signal: finite(signal)?,
                    histogram: finite(macd - signal)?,
                })
            });
        pad(series.len(), out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes};

    fn small() -> Macd {
        Macd::new(2, 3, 2)
    }

    // Hand-computed for (fast, slow, signal) = (2, 3, 2) on closes [1, 2, 4, 3].
    // fast EMA (alpha 2/3): seed 1.5 at idx 1, then 19/6 at idx 2, 55/18 at idx 3.
    // slow EMA (alpha 1/2): seed 7/3 at idx 2, then 8/3 at idx 3.
    // macd line at idx 2: 19/6 - 7/3 = 5/6. At idx 3: 55/18 - 8/3 = 7/18.
    // signal: seed = mean(5/6, 7/18) = 11/18.
    // histogram: 7/18 - 11/18 = -2/9.
    #[test]
    fn hand_computed_alignment() {
        let out = small().value(&closes(&[1.0, 2.0, 4.0, 3.0])).unwrap();
        approx(out.macd, 7.0 / 18.0);
        approx(out.signal, 11.0 / 18.0);
        approx(out.histogram, -2.0 / 9.0);
    }

    #[test]
    fn warm_up() {
        // slow + signal - 1 = 4 bars.
        assert_eq!(small().value(&closes(&[1.0, 2.0, 4.0])), None);
        assert!(small().value(&closes(&[1.0, 2.0, 4.0, 3.0])).is_some());
    }

    #[test]
    fn flat_series_is_zero() {
        let out = small().value(&closes(&[5.0; 4])).unwrap();
        approx(out.macd, 0.0);
        approx(out.signal, 0.0);
        approx(out.histogram, 0.0);
    }

    #[test]
    fn non_finite_is_none() {
        assert_eq!(small().value(&closes(&[f64::NAN, 2.0, 4.0, 3.0])), None);
    }

    #[test]
    fn default_params() {
        let m = Macd::default();
        assert_eq!((m.fast, m.slow, m.signal), (12, 26, 9));
    }

    #[test]
    #[should_panic]
    fn fast_not_below_slow_panics() {
        Macd::new(3, 3, 2);
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        Macd::new(0, 3, 2);
    }
}
