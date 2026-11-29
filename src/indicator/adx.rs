//! Average directional index (Wilder), with +DI and -DI.

use crate::data::{Bar, BarData};
use crate::indicator::Series;
use crate::indicator::{Indicator, finite, pad, tail_of, true_ranges, wilder_series};

/// Output of [`Adx`]: trend strength and direction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AdxOutput {
    /// Trend strength: Wilder average of `DX`, 0 to 100.
    pub adx: f64,
    /// Upward directional indicator, `100 * smoothed(+DM) / smoothed(TR)`.
    pub plus_di: f64,
    /// Downward directional indicator, `100 * smoothed(-DM) / smoothed(TR)`.
    pub minus_di: f64,
}

/// Average directional index: `DX = 100 * |+DI - -DI| / (+DI + -DI)`, and
/// `ADX` is the Wilder average of `DX`.
///
/// Warm-up: needs `2 * period` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Adx {
    period: usize,
}

impl Adx {
    /// ADX over `period` bars.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "Adx period must be at least 1");
        Self { period }
    }
}

impl Default for Adx {
    /// ADX(14).
    fn default() -> Self {
        Self::new(14)
    }
}

impl Indicator for Adx {
    type Output = AdxOutput;

    fn key(&self) -> Option<String> {
        Some(format!("{self:?}"))
    }

    fn value(&self, series: &[Bar]) -> Option<AdxOutput> {
        self.history(&Series::new(series)).pop().flatten()
    }

    fn tail(&self, series: &[Bar], n: usize) -> Option<Vec<AdxOutput>> {
        tail_of(&self.history(&Series::new(series)), n)
    }

    // Wilder smoothing depends on the whole history: compute every bar in one pass.
    fn history(&self, series: &Series<'_>) -> Vec<Option<AdxOutput>> {
        let p = self.period;
        // Directional movements, one per bar after the first: DM[j] is bar j + 1.
        // A non-finite high or low gives NaN, which poisons every later value
        // (`>` comparisons alone would turn it into 0).
        let (plus_dm, minus_dm): (Vec<f64>, Vec<f64>) = series
            .windows(2)
            .map(|w| {
                let [prev, cur] = w else {
                    return (f64::NAN, f64::NAN);
                };
                let prices = [prev.high(), prev.low(), cur.high(), cur.low()];
                if prices.iter().any(|v| !v.is_finite()) {
                    return (f64::NAN, f64::NAN);
                }
                let up = cur.high() - prev.high();
                let down = prev.low() - cur.low();
                (
                    if up > down && up > 0.0 { up } else { 0.0 },
                    if down > up && down > 0.0 { down } else { 0.0 },
                )
            })
            .unzip();

        // Drop the first bar's true range so tr[j] lines up with DM[j].
        let tr: Vec<f64> = true_ranges(series).into_iter().skip(1).collect();
        let smooth_tr = wilder_series(&tr, p);
        let smooth_plus = wilder_series(&plus_dm, p);
        let smooth_minus = wilder_series(&minus_dm, p);

        // di[j] and dx[j] are bar j + p.
        let di: Vec<(f64, f64)> = smooth_tr
            .iter()
            .zip(&smooth_plus)
            .zip(&smooth_minus)
            .map(|((&t, &plus), &minus)| {
                if t == 0.0 {
                    (0.0, 0.0)
                } else {
                    (100.0 * plus / t, 100.0 * minus / t)
                }
            })
            .collect();
        let dx: Vec<f64> = di
            .iter()
            .map(|&(plus, minus)| {
                let sum = plus + minus;
                if sum == 0.0 {
                    0.0
                } else {
                    100.0 * (plus - minus).abs() / sum
                }
            })
            .collect();

        // adx[k] is bar k + 2p - 1, which is di[k + p - 1].
        let out = wilder_series(&dx, p)
            .into_iter()
            .zip(di.into_iter().skip(p.saturating_sub(1)))
            .map(|(adx, (plus_di, minus_di))| {
                Some(AdxOutput {
                    adx: finite(adx)?,
                    plus_di: finite(plus_di)?,
                    minus_di: finite(minus_di)?,
                })
            });
        pad(series.len(), out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, hlc};

    /// Highs and lows rise by 1 each bar; close = low + 0.5.
    fn uptrend(n: usize) -> Vec<Bar> {
        let v: Vec<(f64, f64, f64)> = (0..n)
            .map(|i| {
                let f = i as f64;
                (10.0 + f, 9.0 + f, 9.5 + f)
            })
            .collect();
        hlc(&v)
    }

    #[test]
    fn warm_up() {
        // period 3: needs 6 bars.
        assert_eq!(Adx::new(3).value(&uptrend(5)), None);
        assert!(Adx::new(3).value(&uptrend(6)).is_some());
    }

    #[test]
    fn uptrend_is_plus_di() {
        // Bar i >= 1: high - low = 1, |high - prev close| = 1.5, |low - prev close| = 0.5,
        // so TR = 1.5. +DM = 1, -DM = 0. Smoothed values stay constant, so
        // +DI = 100 * 1 / 1.5 = 200 / 3, -DI = 0, DX = 100, ADX = 100.
        let out = Adx::new(3).value(&uptrend(20)).unwrap();
        assert!(out.plus_di > out.minus_di);
        assert!(out.adx > 0.0);
        approx(out.plus_di, 200.0 / 3.0);
        approx(out.minus_di, 0.0);
        approx(out.adx, 100.0);
    }

    #[test]
    fn flat_is_zero() {
        let flat = hlc(&[(10.0, 10.0, 10.0); 6]);
        let out = Adx::new(3).value(&flat).unwrap();
        approx(out.adx, 0.0);
        approx(out.plus_di, 0.0);
        approx(out.minus_di, 0.0);
    }

    #[test]
    fn non_finite_is_none() {
        let mut bars = uptrend(4);
        bars.extend(hlc(&[(f64::NAN, 9.0, 9.5)]));
        assert_eq!(Adx::new(2).value(&bars), None);
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        Adx::new(0);
    }
}
