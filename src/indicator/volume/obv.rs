//! On-balance volume.

use crate::data::{Bar, BarData};
use crate::indicator::Series;
use crate::indicator::{Indicator, finite, tail_of};

/// On-balance volume: a running total of volume. Each bar adds its volume
/// if the close rose, subtracts it if the close fell, and leaves the total
/// unchanged on an unchanged close. OBV is 0 on the first bar.
///
/// The level depends on where the series starts, so do not compare it to a
/// fixed number. Compare it to its own average, or use its crossings.
///
/// Warm-up: 1 bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Obv;

impl Indicator for Obv {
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

    // A running total: compute every bar in one pass.
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let Some((first, rest)) = series.split_first() else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(series.len());
        let mut prev = first.close();
        let mut obv = if prev.is_finite() { 0.0 } else { f64::NAN };
        out.push(finite(obv));
        for bar in rest {
            let close = bar.close();
            if close.is_finite() {
                // Branchless sign avoids ~50% branch mispredictions on random-walk closes.
                let sign = (i32::from(close > prev) - i32::from(close < prev)) as f64;
                obv += sign * (bar.volume() as f64);
            } else {
                obv = f64::NAN;
            }
            prev = close;
            out.push(finite(obv));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, bar};

    #[test]
    fn warm_up() {
        assert_eq!(Obv.value(&[]), None);
        assert_eq!(Obv.value(&[bar(1.0, 1.0, 1.0, 1.0, 5)]), Some(0.0));
    }

    #[test]
    fn adds_and_subtracts_volume() {
        // closes 10, 11, 10, 10 with volumes 100, 200, 300, 400
        let s = [
            bar(10.0, 10.0, 10.0, 10.0, 100),
            bar(11.0, 11.0, 11.0, 11.0, 200), // up: 0 + 200 = 200
            bar(10.0, 10.0, 10.0, 10.0, 300), // down: 200 - 300 = -100
            bar(10.0, 10.0, 10.0, 10.0, 400), // equal: -100
        ];
        approx(Obv.value(&s[..2]).unwrap(), 200.0);
        approx(Obv.value(&s[..3]).unwrap(), -100.0);
        approx(Obv.value(&s).unwrap(), -100.0);
    }

    #[test]
    fn flat_series_is_zero() {
        let s = [
            bar(5.0, 5.0, 5.0, 5.0, 100),
            bar(5.0, 5.0, 5.0, 5.0, 900),
            bar(5.0, 5.0, 5.0, 5.0, 50),
        ];
        approx(Obv.value(&s).unwrap(), 0.0);
    }

    #[test]
    fn non_finite_is_none() {
        let s = [
            bar(1.0, 1.0, 1.0, 1.0, 5),
            bar(f64::NAN, f64::NAN, f64::NAN, f64::NAN, 5),
        ];
        assert_eq!(Obv.value(&s), None);
    }
}
