//! Force index and ease of movement.

use crate::data::{Bar, BarData};
use crate::indicator::{Indicator, Series, ema_series, finite, last_n, mean};
use crate::indicator::{pad, tail_of};

/// Force index: EMA of `(close - prev close) * volume`.
///
/// Warm-up: `period + 1` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForceIndex {
    period: usize,
}

impl ForceIndex {
    /// Force index smoothed over `period` bars. `1` gives the raw value.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "ForceIndex period must be at least 1");
        Self { period }
    }
}

impl Default for ForceIndex {
    /// ForceIndex(13).
    fn default() -> Self {
        Self::new(13)
    }
}

impl Indicator for ForceIndex {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        self.history(&Series::new(series)).pop().flatten()
    }

    fn tail(&self, series: &[Bar], n: usize) -> Option<Vec<f64>> {
        tail_of(&self.history(&Series::new(series)), n)
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let raw: Vec<f64> = series
            .windows(2)
            .map(|w| (w[1].close() - w[0].close()) * w[1].volume() as f64)
            .collect();
        let force = ema_series(&raw, self.period);
        pad(series.len(), force.into_iter().map(finite))
    }
}

/// Ease of movement: how far the median price moves per unit of volume,
/// averaged over `period` bars. Same as TradingView's built-in.
///
/// `EOM = SMA(divisor * (median - prev median) * (high - low) / volume)`.
///
/// Warm-up: `period + 1` bars. A bar without volume gives `None`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EaseOfMovement {
    period: usize,
    divisor: f64,
}

impl EaseOfMovement {
    /// Ease of movement over `period` bars, scaled by `divisor`.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0 or `divisor` is not positive.
    pub fn new(period: usize, divisor: f64) -> Self {
        assert!(period > 0, "EaseOfMovement period must be at least 1");
        assert!(
            divisor > 0.0 && divisor.is_finite(),
            "EaseOfMovement divisor must be positive"
        );
        Self { period, divisor }
    }
}

impl Default for EaseOfMovement {
    /// EaseOfMovement(14, 10000).
    fn default() -> Self {
        Self::new(14, 10_000.0)
    }
}

impl Indicator for EaseOfMovement {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        let window = last_n(series, self.period + 1)?;
        let median = |b: &Bar| (b.high() + b.low()) / 2.0;
        let mut raw = Vec::with_capacity(self.period);
        for w in window.windows(2) {
            let b = &w[1];
            raw.push(
                self.divisor * (median(b) - median(&w[0])) * (b.high() - b.low())
                    / b.volume() as f64,
            );
        }
        finite(mean(&raw)?)
    }

    /// Precomputes raw ease-of-movement once (eliminating per-bar allocations
    /// and redundant divisions while remaining bit-exact with `value`).
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let n = series.len();
        let p = self.period;
        if n <= p {
            return vec![None; n];
        }
        let median = |b: &Bar| (b.high() + b.low()) / 2.0;
        let mut raw = Vec::with_capacity(n - 1);
        for w in series.windows(2) {
            let b = &w[1];
            raw.push(
                self.divisor * (median(b) - median(&w[0])) * (b.high() - b.low())
                    / b.volume() as f64,
            );
        }
        let mut out = Vec::with_capacity(n);
        out.resize(p, None);
        for i in p..n {
            out.push(mean(&raw[i - p..i]).and_then(finite));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, bar};

    #[test]
    fn force_hand_computed() {
        let bars = vec![
            bar(10.0, 10.0, 10.0, 10.0, 100),
            bar(12.0, 12.0, 12.0, 12.0, 50),  // +2 * 50 = 100
            bar(11.0, 11.0, 11.0, 11.0, 300), // -1 * 300 = -300
        ];
        assert_eq!(ForceIndex::new(1).value(&bars[..1]), None);
        approx(ForceIndex::new(1).value(&bars).unwrap(), -300.0);
        approx(ForceIndex::new(2).value(&bars).unwrap(), -100.0);
    }

    #[test]
    fn eom_hand_computed() {
        // Median 9 -> 10, range 2, volume 1000: 10000 * 1 * 2 / 1000 = 20.
        let bars = vec![
            bar(9.0, 10.0, 8.0, 9.0, 1_000),
            bar(10.0, 11.0, 9.0, 10.0, 1_000),
        ];
        assert_eq!(EaseOfMovement::default().value(&bars), None);
        approx(EaseOfMovement::new(1, 10_000.0).value(&bars).unwrap(), 20.0);
    }

    #[test]
    fn eom_no_volume_is_none() {
        let bars = vec![
            bar(9.0, 10.0, 8.0, 9.0, 1_000),
            bar(10.0, 11.0, 9.0, 10.0, 0),
        ];
        assert_eq!(EaseOfMovement::new(1, 10_000.0).value(&bars), None);
    }
}
