//! Williams %R.

use crate::data::{Bar, BarData};
use crate::indicator::{Indicator, finite, last_n};

/// Williams %R: `-100 * (HH - close) / (HH - LL)` over the last `period`
/// bars (current included), where HH and LL are the highest high and the
/// lowest low of that window.
///
/// Output is in `[-100, 0]`. If HH equals LL, the result is -50.
///
/// Warm-up: `period` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WilliamsR {
    period: usize,
}

impl WilliamsR {
    /// %R over `period` bars.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "WilliamsR period must be at least 1");
        Self { period }
    }
}

impl Default for WilliamsR {
    /// Williams %R(14).
    fn default() -> Self {
        Self::new(14)
    }
}

impl Indicator for WilliamsR {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        let window = last_n(series, self.period)?;
        // `f64::max` and `f64::min` ignore NaN, so reject it explicitly.
        if window
            .iter()
            .any(|b| !(b.high().is_finite() && b.low().is_finite() && b.close().is_finite()))
        {
            return None;
        }
        let high = window
            .iter()
            .map(|b| b.high())
            .fold(f64::NEG_INFINITY, f64::max);
        let low = window.iter().map(|b| b.low()).fold(f64::INFINITY, f64::min);
        let close = window.last()?.close();

        let r = if high == low {
            -50.0
        } else {
            -100.0 * (high - close) / (high - low)
        };
        finite(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, hlc};

    #[test]
    fn warm_up() {
        let bars = hlc(&[(10.0, 8.0, 9.0), (12.0, 9.0, 11.0)]);
        assert_eq!(WilliamsR::new(3).value(&bars), None);
        let bars = hlc(&[(10.0, 8.0, 9.0), (12.0, 9.0, 11.0), (11.0, 7.0, 8.0)]);
        assert!(WilliamsR::new(3).value(&bars).is_some());
    }

    #[test]
    fn hand_computed() {
        // Window of 3 bars: (10, 8, 9), (12, 9, 11), (11, 7, 8).
        // HH = 12, LL = 7, close = 8. The oldest bar (100, 0, 50) is outside it.
        // %R = -100 * (12 - 8) / (12 - 7) = -80.
        let bars = hlc(&[
            (100.0, 0.0, 50.0),
            (10.0, 8.0, 9.0),
            (12.0, 9.0, 11.0),
            (11.0, 7.0, 8.0),
        ]);
        approx(WilliamsR::new(3).value(&bars).unwrap(), -80.0);
    }

    #[test]
    fn close_at_high_is_0() {
        let bars = hlc(&[(10.0, 8.0, 9.0), (12.0, 8.0, 12.0)]);
        approx(WilliamsR::new(2).value(&bars).unwrap(), 0.0);
    }

    #[test]
    fn flat_range_is_minus_50() {
        let bars = hlc(&[(5.0, 5.0, 5.0); 3]);
        approx(WilliamsR::new(3).value(&bars).unwrap(), -50.0);
    }

    #[test]
    fn nan_is_none() {
        let bars = hlc(&[(10.0, 8.0, 9.0), (f64::NAN, 9.0, 11.0)]);
        assert_eq!(WilliamsR::new(2).value(&bars), None);
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        WilliamsR::new(0);
    }
}
