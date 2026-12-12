//! Average true range.

use crate::data::{Bar, BarData};
use crate::indicator::Series;
use crate::indicator::{Indicator, finite, tail_of};

/// Average true range: Wilder smoothing of the true range.
///
/// `TR = max(high - low, |high - prev close|, |low - prev close|)`. The first
/// bar's true range is `high - low` (there is no previous close).
///
/// Warm-up: needs `period` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Atr {
    period: usize,
}

impl Atr {
    /// ATR over `period` bars.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "Atr period must be at least 1");
        Self { period }
    }
}

impl Default for Atr {
    /// ATR(14).
    fn default() -> Self {
        Self::new(14)
    }
}

impl Indicator for Atr {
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

    // Wilder smoothing depends on the whole history: compute every bar in one
    // fused streaming pass with zero intermediate allocations.
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let len = series.len();
        let p = self.period;
        if len < p {
            return vec![None; len];
        }
        let mut out = Vec::with_capacity(len);
        out.resize(p - 1, None);
        let b0 = &series[0];
        let mut sum = if b0.high().is_finite() && b0.low().is_finite() {
            b0.high() - b0.low()
        } else {
            f64::NAN
        };
        let mut prev_c = b0.close();
        for b in &series[1..p] {
            let (h, l) = (b.high(), b.low());
            let tr = if h.is_finite() && l.is_finite() && prev_c.is_finite() {
                (h - l).max((h - prev_c).abs()).max((l - prev_c).abs())
            } else {
                f64::NAN
            };
            sum += tr;
            prev_c = b.close();
        }
        let alpha = 1.0 / p as f64;
        let b1 = 1.0 - alpha;
        let mut atr = sum * alpha;
        out.push(finite(atr));
        for b in &series[p..] {
            let (h, l) = (b.high(), b.low());
            let tr = if h.is_finite() && l.is_finite() && prev_c.is_finite() {
                (h - l).max((h - prev_c).abs()).max((l - prev_c).abs())
            } else {
                f64::NAN
            };
            atr = b1 * atr + alpha * tr;
            out.push(finite(atr));
            prev_c = b.close();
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
        let bars = hlc(&[(10.0, 8.0, 9.0), (12.0, 9.0, 11.0)]);
        assert_eq!(Atr::new(2).value(&bars[..1]), None);
        assert!(Atr::new(2).value(&bars).is_some());
    }

    #[test]
    fn wilder_average_of_true_range() {
        // TR0 = 10 - 8 = 2.
        // TR1 = max(12 - 9, |12 - 9|, |9 - 9|) = 3.
        // TR2 = max(13 - 10, |13 - 11|, |10 - 11|) = 3.
        // Seed = mean(2, 3) = 2.5. Then 2.5 + 0.5 * (3 - 2.5) = 2.75.
        let bars = hlc(&[(10.0, 8.0, 9.0), (12.0, 9.0, 11.0), (13.0, 10.0, 12.0)]);
        approx(Atr::new(2).value(&bars).unwrap(), 2.75);
    }

    #[test]
    fn non_finite_is_none() {
        let bars = hlc(&[(10.0, 8.0, 9.0), (f64::NAN, 9.0, 11.0)]);
        assert_eq!(Atr::new(2).value(&bars), None);
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        Atr::new(0);
    }
}
