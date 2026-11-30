//! Donchian Channels.

use crate::data::{Bar, BarData};
use crate::indicator::{Bands, Indicator, finite, last_n};

/// Donchian Channels: highest high and lowest low of the last `period` bars.
///
/// `upper = max(high)`, `lower = min(low)`, `middle = (upper + lower) / 2`.
///
/// Warm-up: needs `period` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Donchian {
    period: usize,
}

impl Donchian {
    /// Channel over the last `period` bars.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "Donchian period must be at least 1");
        Self { period }
    }
}

impl Default for Donchian {
    /// Donchian(20).
    fn default() -> Self {
        Self::new(20)
    }
}

impl Indicator for Donchian {
    type Output = Bands;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<Bands> {
        let mut upper = f64::NEG_INFINITY;
        let mut lower = f64::INFINITY;
        for b in last_n(series, self.period)? {
            upper = upper.max(finite(b.high())?);
            lower = lower.min(finite(b.low())?);
        }
        Some(Bands {
            upper,
            middle: finite((upper + lower) / 2.0)?,
            lower,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes, hlc};

    // Hand-computed for Donchian(3). Last 3 bars are (12, 7), (11, 9), (13, 10)
    // as (high, low). upper = max(12, 11, 13) = 13. lower = min(7, 9, 10) = 7.
    // middle = (13 + 7) / 2 = 10. The first bar (high 10) is outside the window.
    #[test]
    fn hand_computed_window() {
        let bars = hlc(&[
            (10.0, 8.0, 9.0),
            (12.0, 7.0, 11.0),
            (11.0, 9.0, 10.0),
            (13.0, 10.0, 12.0),
        ]);
        let b = Donchian::new(3).value(&bars).unwrap();
        approx(b.upper, 13.0);
        approx(b.lower, 7.0);
        approx(b.middle, 10.0);
    }

    #[test]
    fn warm_up() {
        assert_eq!(Donchian::new(3).value(&closes(&[1.0, 2.0])), None);
        assert!(Donchian::new(3).value(&closes(&[1.0, 2.0, 3.0])).is_some());
    }

    #[test]
    fn flat_series_collapses_bands() {
        let b = Donchian::new(3).value(&closes(&[5.0; 3])).unwrap();
        assert_eq!(b.upper, b.middle);
        assert_eq!(b.lower, b.middle);
        approx(b.middle, 5.0);
    }

    #[test]
    fn non_finite_is_none() {
        let bars = hlc(&[(f64::NAN, 1.0, 1.0), (2.0, 1.0, 1.5)]);
        assert_eq!(Donchian::new(2).value(&bars), None);
    }

    #[test]
    fn default_period() {
        assert_eq!(Donchian::default().period, 20);
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        Donchian::new(0);
    }
}
