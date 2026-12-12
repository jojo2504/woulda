//! Kaufman adaptive moving average.

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{Indicator, Source, defined, finite, pad, tail_of};
use crate::indicator::{Series, cached_history};

/// Kaufman adaptive moving average: an EMA whose speed follows the
/// efficiency ratio `ER = |x - x[period]| / sum(|x - x[1]|)`, between the
/// `fast` EMA (trending) and the `slow` EMA (choppy).
///
/// `sc = (ER * (2 / (fast + 1) - 2 / (slow + 1)) + 2 / (slow + 1))^2`,
/// `kama = kama[1] + sc * (x - kama[1])`, seeded with the value at bar
/// `period - 1`.
///
/// Warm-up: `period + 1` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kama<I = Source> {
    period: usize,
    fast: usize,
    slow: usize,
    input: I,
}

impl Kama {
    /// KAMA with the given efficiency period and fast/slow EMA periods.
    ///
    /// # Panics
    ///
    /// Panics if any period is 0, or if `fast` is not less than `slow`.
    pub fn new(period: usize, fast: usize, slow: usize) -> Self {
        assert!(
            period > 0 && fast > 0 && slow > 0,
            "Kama periods must be at least 1"
        );
        assert!(
            fast < slow,
            "Kama fast period must be less than slow period"
        );
        Self {
            period,
            fast,
            slow,
            input: Source::Close,
        }
    }
}

impl<I> Kama<I> {
    /// Reads `input` instead of the close: a [`Source`] or any `f64`
    /// indicator.
    pub fn on<J: Indicator<Output = f64>>(self, input: J) -> Kama<J> {
        Kama {
            period: self.period,
            fast: self.fast,
            slow: self.slow,
            input,
        }
    }
}

impl Default for Kama {
    /// KAMA(10, 2, 30) on close.
    fn default() -> Self {
        Self::new(10, 2, 30)
    }
}

impl<I: Indicator<Output = f64>> Indicator for Kama<I> {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!(
            "{:?}({})",
            (self.period, self.fast, self.slow),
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

    // Recursive: compute every bar in one O(n) pass with a rolling noise sum.
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let v = defined(&cached_history(&self.input, series));
        let n = self.period;
        let fast = 2.0 / (self.fast as f64 + 1.0);
        let slow = 2.0 / (self.slow as f64 + 1.0);
        let Some(&seed) = v.get(n - 1) else {
            return vec![None; series.len()];
        };
        let mut kama = seed;
        let mut out = Vec::with_capacity(v.len().saturating_sub(n));
        let mut noise: f64 = (1..n).map(|i| (v[i] - v[i - 1]).abs()).sum();
        for t in n..v.len() {
            noise += (v[t] - v[t - 1]).abs();
            if t > n {
                noise -= (v[t - n] - v[t - n - 1]).abs();
            }
            // Clamp negative float drift to 0 while keeping NaN as NaN.
            let noise_val = if noise < 0.0 { 0.0 } else { noise };
            let change = (v[t] - v[t - n]).abs();
            let er = if noise_val == 0.0 {
                0.0
            } else {
                change / noise_val
            };
            let sc = (er * (fast - slow) + slow).powi(2);
            kama += sc * (v[t] - kama);
            out.push(finite(kama));
        }
        pad(series.len(), out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes};

    #[test]
    fn warm_up() {
        let k = Kama::new(2, 2, 30);
        assert_eq!(k.value(&closes(&[1.0, 2.0])), None);
        assert!(k.value(&closes(&[1.0, 2.0, 3.0])).is_some());
    }

    #[test]
    fn trending_uses_fast_ema() {
        // A straight line has ER = 1: sc = (2/3)^2 = 4/9.
        // Seed 2 (bar 1), then 2 + 4/9 * (3 - 2) = 22/9.
        approx(
            Kama::new(2, 2, 30)
                .value(&closes(&[1.0, 2.0, 3.0]))
                .unwrap(),
            22.0 / 9.0,
        );
    }

    #[test]
    fn choppy_uses_slow_ema() {
        // [1, 2, 1]: change 0, ER = 0, sc = (2/31)^2.
        let sc = (2.0f64 / 31.0).powi(2);
        approx(
            Kama::new(2, 2, 30)
                .value(&closes(&[1.0, 2.0, 1.0]))
                .unwrap(),
            2.0 + sc * (1.0 - 2.0),
        );
    }

    #[test]
    fn flat_series_is_flat() {
        approx(Kama::default().value(&closes(&[5.0; 20])).unwrap(), 5.0);
    }
}
