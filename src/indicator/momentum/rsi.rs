//! Relative strength index.

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{Indicator, Source, finite, tail_of};
use crate::indicator::{Series, cached_history};

/// Relative strength index: `100 - 100 / (1 + avg_gain / avg_loss)`, where
/// `avg_gain` and `avg_loss` are the Wilder-smoothed average gain and loss
/// of the last `period` bar-to-bar changes.
///
/// Output is in `[0, 100]`. If `avg_loss` is 0, the result is 100 when
/// `avg_gain` is positive and 50 when both averages are 0.
///
/// Warm-up: `period + 1` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rsi<I = Source> {
    period: usize,
    input: I,
}

impl Rsi {
    /// RSI over `period` changes, on close.
    ///
    /// # Panics
    ///
    /// Panics if `period` is 0.
    pub fn new(period: usize) -> Self {
        assert!(period > 0, "Rsi period must be at least 1");
        Self {
            period,
            input: Source::Close,
        }
    }
}

impl<I> Rsi<I> {
    /// Reads `input` instead of the close: a [`Source`] or any `f64`
    /// indicator, e.g. `.on(Source::Volume)` or `.on(Rsi::default())`.
    pub fn on<J: Indicator<Output = f64>>(self, input: J) -> Rsi<J> {
        Rsi {
            period: self.period,
            input,
        }
    }
}

impl Default for Rsi {
    /// RSI(14) on close.
    fn default() -> Self {
        Self::new(14)
    }
}

impl<I: Indicator<Output = f64>> Indicator for Rsi<I> {
    type Output = f64;

    fn key(&self) -> Option<String> {
        Some(format!("{:?}({})", self.period, self.input.key()?))
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.input.tickers(out);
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
        let input = cached_history(&self.input, series);
        let total = input.len();
        let p = self.period;
        let start = input.iter().position(Option::is_some).unwrap_or(total);
        let avail = total - start;
        if avail <= p {
            return vec![None; total];
        }
        let mut out = Vec::with_capacity(total);
        out.resize(start + p, None);
        let slice = &input[start..];
        let mut prev = slice[0].unwrap_or(f64::NAN);
        let mut sum_g = 0.0;
        let mut sum_l = 0.0;
        for v in &slice[1..=p] {
            let cur = v.unwrap_or(f64::NAN);
            let d = cur - prev;
            prev = cur;
            if d.is_nan() {
                sum_g = f64::NAN;
                sum_l = f64::NAN;
            } else if d > 0.0 {
                sum_g += d;
            } else if d < 0.0 {
                sum_l -= d;
            }
        }
        let alpha = 1.0 / p as f64;
        let b1 = 1.0 - alpha;
        let b2 = b1 * b1;
        let b3 = b2 * b1;
        let b4 = b2 * b2;
        let mut avg_g = sum_g * alpha;
        let mut avg_l = sum_l * alpha;
        out.push(finite(rsi(avg_g, avg_l)));

        #[inline(always)]
        fn gain_loss(d: f64) -> (f64, f64) {
            if d.is_finite() {
                // Branchless vmaxsd on x86_64: avoids ~50% mispredictions on deltas.
                let g = if d > 0.0 { d } else { 0.0 };
                let l = if d < 0.0 { -d } else { 0.0 };
                (g, l)
            } else {
                (f64::NAN, f64::NAN)
            }
        }

        // 4-step prefix-invariant blocked Wilder recurrence cuts loop-carried FP
        // latency by 4x while keeping `value(&s[..=i]) == history(&s)[i]` bit-exact.
        let rest = &slice[p + 1..];
        let mut chunks = rest.chunks_exact(4);
        for c in &mut chunks {
            let c0 = c[0].unwrap_or(f64::NAN);
            let c1 = c[1].unwrap_or(f64::NAN);
            let c2 = c[2].unwrap_or(f64::NAN);
            let c3 = c[3].unwrap_or(f64::NAN);
            let (g0, l0) = gain_loss(c0 - prev);
            let (g1, l1) = gain_loss(c1 - c0);
            let (g2, l2) = gain_loss(c2 - c1);
            let (g3, l3) = gain_loss(c3 - c2);
            prev = c3;

            let xg0 = alpha * g0;
            let xg1 = alpha * g1;
            let xg2 = alpha * g2;
            let xg3 = alpha * g3;
            let pg1 = b1 * xg0 + xg1;
            let pg2 = b1 * pg1 + xg2;
            let pg3 = b1 * pg2 + xg3;
            let ag0 = b1 * avg_g + xg0;
            let ag1 = b2 * avg_g + pg1;
            let ag2 = b3 * avg_g + pg2;
            let ag3 = b4 * avg_g + pg3;
            avg_g = ag3;

            let xl0 = alpha * l0;
            let xl1 = alpha * l1;
            let xl2 = alpha * l2;
            let xl3 = alpha * l3;
            let pl1 = b1 * xl0 + xl1;
            let pl2 = b1 * pl1 + xl2;
            let pl3 = b1 * pl2 + xl3;
            let al0 = b1 * avg_l + xl0;
            let al1 = b2 * avg_l + pl1;
            let al2 = b3 * avg_l + pl2;
            let al3 = b4 * avg_l + pl3;
            avg_l = al3;

            out.extend_from_slice(&[
                finite(rsi(ag0, al0)),
                finite(rsi(ag1, al1)),
                finite(rsi(ag2, al2)),
                finite(rsi(ag3, al3)),
            ]);
        }
        let rem = chunks.remainder();
        match rem.len() {
            0 => {}
            1 => {
                let c0 = rem[0].unwrap_or(f64::NAN);
                let (g0, l0) = gain_loss(c0 - prev);
                let ag0 = b1 * avg_g + alpha * g0;
                let al0 = b1 * avg_l + alpha * l0;
                out.push(finite(rsi(ag0, al0)));
            }
            2 => {
                let c0 = rem[0].unwrap_or(f64::NAN);
                let c1 = rem[1].unwrap_or(f64::NAN);
                let (g0, l0) = gain_loss(c0 - prev);
                let (g1, l1) = gain_loss(c1 - c0);
                let xg0 = alpha * g0;
                let pg1 = b1 * xg0 + alpha * g1;
                let xl0 = alpha * l0;
                let pl1 = b1 * xl0 + alpha * l1;
                out.extend_from_slice(&[
                    finite(rsi(b1 * avg_g + xg0, b1 * avg_l + xl0)),
                    finite(rsi(b2 * avg_g + pg1, b2 * avg_l + pl1)),
                ]);
            }
            _ => {
                let c0 = rem[0].unwrap_or(f64::NAN);
                let c1 = rem[1].unwrap_or(f64::NAN);
                let c2 = rem[2].unwrap_or(f64::NAN);
                let (g0, l0) = gain_loss(c0 - prev);
                let (g1, l1) = gain_loss(c1 - c0);
                let (g2, l2) = gain_loss(c2 - c1);
                let xg0 = alpha * g0;
                let pg1 = b1 * xg0 + alpha * g1;
                let pg2 = b1 * pg1 + alpha * g2;
                let xl0 = alpha * l0;
                let pl1 = b1 * xl0 + alpha * l1;
                let pl2 = b1 * pl1 + alpha * l2;
                out.extend_from_slice(&[
                    finite(rsi(b1 * avg_g + xg0, b1 * avg_l + xl0)),
                    finite(rsi(b2 * avg_g + pg1, b2 * avg_l + pl1)),
                    finite(rsi(b3 * avg_g + pg2, b3 * avg_l + pl2)),
                ]);
            }
        }
        out
    }
}

/// RSI from the two averages. Non-finite averages give `NaN`.
/// Uses the single-division identity `100 * g / (g + l)` instead of two
/// dependent divisions `100 - 100 / (1 + g / l)`.
#[inline(always)]
fn rsi(avg_gain: f64, avg_loss: f64) -> f64 {
    let sum = avg_gain + avg_loss;
    if !sum.is_finite() {
        f64::NAN
    } else if sum == 0.0 {
        50.0
    } else {
        100.0 * avg_gain / sum
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes};

    #[test]
    fn warm_up() {
        // period 2 needs 3 bars (2 changes).
        assert_eq!(Rsi::new(2).value(&closes(&[1.0, 2.0])), None);
        assert!(Rsi::new(2).value(&closes(&[1.0, 2.0, 3.0])).is_some());
    }

    #[test]
    fn strictly_rising_is_100() {
        approx(
            Rsi::new(3)
                .value(&closes(&[1.0, 2.0, 3.0, 4.0, 5.0]))
                .unwrap(),
            100.0,
        );
    }

    #[test]
    fn flat_is_50() {
        approx(Rsi::new(3).value(&closes(&[5.0; 5])).unwrap(), 50.0);
    }

    #[test]
    fn strictly_falling_is_0() {
        approx(
            Rsi::new(3)
                .value(&closes(&[5.0, 4.0, 3.0, 2.0, 1.0]))
                .unwrap(),
            0.0,
        );
    }

    #[test]
    fn mixed_hand_computed() {
        // Closes 10, 12, 11, 13, 12, period 2 (Wilder alpha = 1/2).
        // Changes +2, -1, +2, -1 -> gains 2, 0, 2, 0; losses 0, 1, 0, 1.
        // Gains: seed mean(2, 0) = 1; then 1 + 0.5*(2-1) = 1.5; then 1.5 + 0.5*(0-1.5) = 0.75.
        // Losses: seed mean(0, 1) = 0.5; then 0.5 + 0.5*(0-0.5) = 0.25; then 0.25 + 0.5*(1-0.25) = 0.625.
        // RS = 0.75 / 0.625 = 1.2, so RSI = 100 - 100 / 2.2 = 600 / 11.
        approx(
            Rsi::new(2)
                .value(&closes(&[10.0, 12.0, 11.0, 13.0, 12.0]))
                .unwrap(),
            600.0 / 11.0,
        );
    }

    #[test]
    fn nan_is_none() {
        assert_eq!(Rsi::new(2).value(&closes(&[1.0, f64::NAN, 2.0, 3.0])), None);
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        Rsi::new(0);
    }
}
