//! Rolling volume-weighted average price.
//!
//! This is a rolling N-bar VWAP, not the session-anchored VWAP that resets
//! each day.

use crate::data::{Bar, BarData};
use crate::indicator::{Indicator, Source, finite, last_n};

/// Rolling VWAP: `sum(typical price * volume) / sum(volume)` over the last
/// `period` bars, where typical price is `(high + low + close) / 3`.
///
/// This is a rolling N-bar VWAP, not the session-anchored VWAP that resets
/// each day. If the window has zero total volume, the value is `None`.
///
/// Warm-up: `period` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Vwap {
    period: usize,
}

impl Vwap {
    /// Rolling VWAP over `period` bars.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "Vwap period must be at least 1");
        Self { period }
    }
}

impl Default for Vwap {
    /// Rolling VWAP(20).
    fn default() -> Self {
        Self::new(20)
    }
}

impl Indicator for Vwap {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        let window = last_n(series, self.period)?;
        let mut price_volume = 0.0;
        let mut volume = 0.0;
        for bar in window {
            let v = bar.volume() as f64;
            price_volume += Source::Typical.read(bar) * v;
            volume += v;
        }
        if volume == 0.0 {
            return None;
        }
        finite(price_volume / volume)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, bar};

    /// Bar whose typical price is `tp` (high = low = close = tp).
    fn tp_bar(tp: f64, volume: u64) -> Bar {
        bar(tp, tp, tp, tp, volume)
    }

    #[test]
    fn warm_up() {
        assert_eq!(Vwap::new(2).value(&[tp_bar(10.0, 100)]), None);
        assert!(
            Vwap::new(2)
                .value(&[tp_bar(10.0, 100), tp_bar(20.0, 300)])
                .is_some()
        );
    }

    #[test]
    fn hand_computed_and_rolling() {
        // Window of 2 over tp 10 (vol 100), 20 (vol 300), 30 (vol 100):
        // (20 * 300 + 30 * 100) / (300 + 100) = 9000 / 400 = 22.5
        let s = [tp_bar(10.0, 100), tp_bar(20.0, 300), tp_bar(30.0, 100)];
        approx(Vwap::new(2).value(&s[..2]).unwrap(), 17.5); // (1000 + 6000) / 400
        approx(Vwap::new(2).value(&s).unwrap(), 22.5);
    }

    #[test]
    fn zero_total_volume_is_none() {
        let s = [tp_bar(10.0, 0), tp_bar(20.0, 0)];
        assert_eq!(Vwap::new(2).value(&s), None);
    }

    #[test]
    fn non_finite_is_none() {
        let s = [tp_bar(10.0, 100), tp_bar(f64::NAN, 100)];
        assert_eq!(Vwap::new(2).value(&s), None);
    }

    #[test]
    fn default_is_20() {
        assert_eq!(Vwap::default(), Vwap::new(20));
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        Vwap::new(0);
    }
}
