//! Commodity channel index.

use crate::data::Bar;
use crate::indicator::{Indicator, Series, Source, finite, last_n, mean};

/// Commodity channel index on the typical price `(high + low + close) / 3`:
/// `(tp - m) / (0.015 * md)`, where `tp` is the last typical price, `m` is
/// the mean of the last `period` typical prices and `md` is their mean
/// absolute deviation from `m`.
///
/// Returns 0 when `md` is 0.
///
/// Warm-up: `period` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cci {
    period: usize,
}

impl Cci {
    /// CCI over `period` bars.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "Cci period must be at least 1");
        Self { period }
    }
}

impl Default for Cci {
    /// CCI(20).
    fn default() -> Self {
        Self::new(20)
    }
}

impl Indicator for Cci {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<f64> {
        let window = last_n(series, self.period)?;
        let tp = Source::Typical.values(window);
        cci_of_window(&tp)
    }

    /// Precomputes typical prices once, eliminating 2 Vec allocations per bar.
    fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
        let n = series.len();
        let p = self.period;
        if n < p {
            return vec![None; n];
        }
        let tp = Source::Typical.values(series);
        let mut out = Vec::with_capacity(n);
        out.resize(p - 1, None);
        for i in (p - 1)..n {
            out.push(cci_of_window(&tp[i + 1 - p..=i]));
        }
        out
    }
}

#[inline]
fn cci_of_window(tp: &[f64]) -> Option<f64> {
    let m = mean(tp)?;
    let (mut s0, mut s1, mut s2, mut s3) = (0.0, 0.0, 0.0, 0.0);
    let mut chunks = tp.chunks_exact(4);
    for c in &mut chunks {
        s0 += (c[0] - m).abs();
        s1 += (c[1] - m).abs();
        s2 += (c[2] - m).abs();
        s3 += (c[3] - m).abs();
    }
    let mut sum = (s0 + s1) + (s2 + s3);
    for &v in chunks.remainder() {
        sum += (v - m).abs();
    }
    let md = finite(sum / tp.len() as f64)?;
    if md == 0.0 {
        return Some(0.0);
    }
    finite((*tp.last()? - m) / (0.015 * md))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes, hlc};

    #[test]
    fn warm_up() {
        assert_eq!(Cci::new(3).value(&closes(&[1.0, 2.0])), None);
        assert!(Cci::new(3).value(&closes(&[1.0, 2.0, 3.0])).is_some());
    }

    #[test]
    fn hand_computed_rising() {
        // Window 1, 2, 3: m = 2, md = (1 + 0 + 1) / 3 = 2/3.
        // CCI = (3 - 2) / (0.015 * 2/3) = 1 / 0.01 = 100.
        approx(
            Cci::new(3).value(&closes(&[10.0, 1.0, 2.0, 3.0])).unwrap(),
            100.0,
        );
    }

    #[test]
    fn hand_computed_falling() {
        // Window 3, 2, 1: m = 2, md = 2/3, CCI = (1 - 2) / 0.01 = -100.
        approx(
            Cci::new(3).value(&closes(&[3.0, 2.0, 1.0])).unwrap(),
            -100.0,
        );
    }

    #[test]
    fn uses_typical_price() {
        // Typical prices: (4+2+3)/3 = 3, (6+4+5)/3 = 5, (2+0+1)/3 = 1.
        // m = 3, md = (0 + 2 + 2) / 3 = 4/3, CCI = (1 - 3) / (0.015 * 4/3) = -100.
        let bars = hlc(&[(4.0, 2.0, 3.0), (6.0, 4.0, 5.0), (2.0, 0.0, 1.0)]);
        approx(Cci::new(3).value(&bars).unwrap(), -100.0);
    }

    #[test]
    fn flat_is_0() {
        approx(Cci::new(3).value(&closes(&[4.0, 4.0, 4.0])).unwrap(), 0.0);
    }

    #[test]
    fn nan_is_none() {
        assert_eq!(Cci::new(3).value(&closes(&[1.0, f64::NAN, 3.0])), None);
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        Cci::new(0);
    }
}
