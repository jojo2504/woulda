//! Classic floor pivot points.

use crate::data::{Bar, BarData};
use crate::indicator::{Indicator, finite, last_n};

/// Classic floor pivot points from the high, low and close of the last
/// `period` bars: the levels for the bars that follow. With daily bars,
/// `period = 1` gives the daily pivots and `5` roughly the weekly ones.
///
/// `P = (H + L + C) / 3`, `R1 = 2P - L`, `S1 = 2P - H`,
/// `R2 = P + (H - L)`, `S2 = P - (H - L)`,
/// `R3 = H + 2 (P - L)`, `S3 = L - 2 (H - P)`.
///
/// Warm-up: `period` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PivotPoints {
    period: usize,
}

/// One set of pivot levels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PivotLevels {
    /// Pivot.
    pub pivot: f64,
    /// First resistance.
    pub r1: f64,
    /// Second resistance.
    pub r2: f64,
    /// Third resistance.
    pub r3: f64,
    /// First support.
    pub s1: f64,
    /// Second support.
    pub s2: f64,
    /// Third support.
    pub s3: f64,
}

impl PivotPoints {
    /// Pivots from the last `period` bars.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "PivotPoints period must be at least 1");
        Self { period }
    }
}

impl Default for PivotPoints {
    /// Pivots from the last bar.
    fn default() -> Self {
        Self::new(1)
    }
}

impl Indicator for PivotPoints {
    type Output = PivotLevels;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<PivotLevels> {
        let window = last_n(series, self.period)?;
        let mut h = f64::NEG_INFINITY;
        let mut l = f64::INFINITY;
        for b in window {
            h = h.max(finite(b.high())?);
            l = l.min(finite(b.low())?);
        }
        let c = finite(window.last()?.close())?;
        let p = (h + l + c) / 3.0;
        Some(PivotLevels {
            pivot: p,
            r1: 2.0 * p - l,
            r2: p + (h - l),
            r3: h + 2.0 * (p - l),
            s1: 2.0 * p - h,
            s2: p - (h - l),
            s3: l - 2.0 * (h - p),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, hlc};

    #[test]
    fn hand_computed() {
        // H 12, L 6, C 9: P 9, R1 12, S1 6, R2 15, S2 3, R3 18, S3 0.
        let bars = hlc(&[(12.0, 7.0, 8.0), (11.0, 6.0, 9.0)]);
        let out = PivotPoints::new(2).value(&bars).unwrap();
        approx(out.pivot, 9.0);
        approx(out.r1, 12.0);
        approx(out.s1, 6.0);
        approx(out.r2, 15.0);
        approx(out.s2, 3.0);
        approx(out.r3, 18.0);
        approx(out.s3, 0.0);
        assert_eq!(PivotPoints::new(3).value(&bars), None);
    }
}
