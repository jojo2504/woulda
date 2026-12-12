//! Awesome oscillator.

use crate::data::Bar;
use crate::indicator::{Indicator, Series, Source, finite, last_n, mean};

/// Awesome oscillator: `SMA(median, fast) - SMA(median, slow)`, with
/// `median = (high + low) / 2`.
///
/// Warm-up: `slow` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AwesomeOscillator {
    fast: usize,
    slow: usize,
}

impl AwesomeOscillator {
    /// Awesome oscillator with the given fast and slow periods.
    ///
    /// # Panics
    ///
    /// Panics unless `0 < fast < slow`.
    pub fn new(fast: usize, slow: usize) -> Self {
        assert!(
            0 < fast && fast < slow,
            "AwesomeOscillator needs 0 < fast < slow"
        );
        Self { fast, slow }
    }
}

impl Default for AwesomeOscillator {
    /// AwesomeOscillator(5, 34).
    fn default() -> Self {
        Self::new(5, 34)
    }
}

impl Indicator for AwesomeOscillator {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        let median = Source::Median.values(last_n(series, self.slow)?);
        let fast = mean(&median[self.slow - self.fast..])?;
        finite(fast - mean(&median)?)
    }

    /// Precomputes medians once, eliminating per-bar Vec allocations while
    /// remaining bit-exact with `value`.
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let n = series.len();
        if n < self.slow {
            return vec![None; n];
        }
        let medians = Source::Median.values(series);
        let mut out = Vec::with_capacity(n);
        out.resize(self.slow - 1, None);
        for i in (self.slow - 1)..n {
            let win = &medians[i + 1 - self.slow..=i];
            out.push(
                mean(&win[self.slow - self.fast..])
                    .zip(mean(win))
                    .and_then(|(f, s)| finite(f - s)),
            );
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, hlc};

    #[test]
    fn warm_up() {
        let bars = hlc(&[(2.0, 0.0, 1.0), (4.0, 2.0, 3.0), (6.0, 4.0, 5.0)]);
        let ao = AwesomeOscillator::new(1, 3);
        assert_eq!(ao.value(&bars[..2]), None);
        assert!(ao.value(&bars).is_some());
    }

    #[test]
    fn hand_computed() {
        // Medians 1, 3, 5: SMA(1) = 5, SMA(3) = 3.
        let bars = hlc(&[(2.0, 0.0, 1.0), (4.0, 2.0, 3.0), (6.0, 4.0, 5.0)]);
        approx(AwesomeOscillator::new(1, 3).value(&bars).unwrap(), 2.0);
    }
}
