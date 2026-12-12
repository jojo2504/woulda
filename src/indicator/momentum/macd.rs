//! Moving average convergence/divergence (MACD).

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{Indicator, Source, tail_of};
use crate::indicator::{Series, cached_history};

/// MACD: fast EMA minus slow EMA, the EMA of that line, and their difference.
///
/// `macd = EMA(fast) - EMA(slow)`, `signal = EMA(macd, signal)`,
/// `histogram = macd - signal`.
///
/// Warm-up: `slow + signal - 1` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Macd<I = Source> {
    fast: usize,
    slow: usize,
    signal: usize,
    input: I,
}

impl Macd {
    /// MACD with the given fast, slow and signal periods, on close.
    ///
    /// # Panics
    ///
    /// Panics if any period is 0, or if `fast` is not less than `slow`.
    pub fn new(fast: usize, slow: usize, signal: usize) -> Self {
        assert!(
            fast > 0 && slow > 0 && signal > 0,
            "Macd periods must be at least 1"
        );
        assert!(
            fast < slow,
            "Macd fast period must be less than slow period"
        );
        Self {
            fast,
            slow,
            signal,
            input: Source::Close,
        }
    }
}

impl<I> Macd<I> {
    /// Reads `input` instead of the close: a [`Source`] or any `f64`
    /// indicator, e.g. `.on(Source::Volume)` or `.on(Rsi::default())`.
    pub fn on<J: Indicator<Output = f64>>(self, input: J) -> Macd<J> {
        Macd {
            fast: self.fast,
            slow: self.slow,
            signal: self.signal,
            input,
        }
    }
}

impl Default for Macd {
    /// MACD(12, 26, 9) on close.
    fn default() -> Self {
        Self::new(12, 26, 9)
    }
}

/// One MACD reading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MacdOutput {
    /// MACD line: fast EMA minus slow EMA.
    pub macd: f64,
    /// Signal line: EMA of the MACD line.
    pub signal: f64,
    /// `macd - signal`.
    pub histogram: f64,
}

impl<I: Indicator<Output = f64>> Indicator for Macd<I> {
    type Output = MacdOutput;

    fn key(&self) -> Option<String> {
        Some(format!(
            "{:?}({})",
            (self.fast, self.slow, self.signal),
            self.input.key()?
        ))
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.input.tickers(out);
    }

    fn value(&self, series: &[Bar]) -> Option<MacdOutput> {
        self.history(&Series::new(series)).pop().flatten()
    }

    fn tail(&self, series: &[Bar], n: usize) -> Option<Vec<MacdOutput>> {
        tail_of(&self.history(&Series::new(series)), n)
    }

    // EMAs depend on the whole history: compute every bar in one fused
    // streaming pass with zero intermediate allocations.
    fn history(&self, series: &Series<'_>) -> Vec<Option<MacdOutput>> {
        let input = cached_history(&self.input, series);
        let total = input.len();
        let start = input.iter().position(Option::is_some).unwrap_or(total);
        let avail = total - start;
        let warmup = self.slow + self.signal - 1;
        if avail < warmup {
            return vec![None; total];
        }
        let mut out = Vec::with_capacity(total);
        out.resize(start + warmup - 1, None);
        let slice = &input[start..];

        let alpha_f = 2.0 / (self.fast as f64 + 1.0);
        let bf = 1.0 - alpha_f;
        let alpha_s = 2.0 / (self.slow as f64 + 1.0);
        let bs = 1.0 - alpha_s;
        let alpha_sig = 2.0 / (self.signal as f64 + 1.0);
        let bsig = 1.0 - alpha_sig;

        // Seed fast EMA over 0..fast, and accumulate slow seed over 0..slow.
        let mut sum_f = 0.0;
        for v in &slice[..self.fast] {
            sum_f += v.unwrap_or(f64::NAN);
        }
        let mut ema_f = sum_f / self.fast as f64;
        let mut sum_s = sum_f;
        for v in &slice[self.fast..self.slow] {
            let x = v.unwrap_or(f64::NAN);
            sum_s += x;
            ema_f = bf * ema_f + alpha_f * x;
        }
        let mut ema_s = sum_s / self.slow as f64;

        // Seed signal EMA over the first `signal` MACD values (indices slow-1 .. slow+signal-1).
        let mut macd = ema_f - ema_s;
        let mut sum_sig = macd;
        for v in &slice[self.slow..warmup] {
            let x = v.unwrap_or(f64::NAN);
            ema_f = bf * ema_f + alpha_f * x;
            ema_s = bs * ema_s + alpha_s * x;
            macd = ema_f - ema_s;
            sum_sig += macd;
        }
        let mut ema_sig = sum_sig / self.signal as f64;
        let emit = |m: f64, s: f64| -> Option<MacdOutput> {
            let hist = m - s;
            if m.is_finite() && s.is_finite() && hist.is_finite() {
                Some(MacdOutput {
                    macd: m,
                    signal: s,
                    histogram: hist,
                })
            } else {
                None
            }
        };
        out.push(emit(macd, ema_sig));

        let bf2 = bf * bf;
        let bf3 = bf2 * bf;
        let bf4 = bf2 * bf2;
        let bs2 = bs * bs;
        let bs3 = bs2 * bs;
        let bs4 = bs2 * bs2;
        let bsig2 = bsig * bsig;
        let bsig3 = bsig2 * bsig;
        let bsig4 = bsig2 * bsig2;

        // 4-step prefix-invariant blocked EMA recurrences for fast, slow, and signal lines.
        let rest = &slice[warmup..];
        let mut chunks = rest.chunks_exact(4);
        for c in &mut chunks {
            let x0 = c[0].unwrap_or(f64::NAN);
            let x1 = c[1].unwrap_or(f64::NAN);
            let x2 = c[2].unwrap_or(f64::NAN);
            let x3 = c[3].unwrap_or(f64::NAN);

            let xf0 = alpha_f * x0;
            let pf1 = bf * xf0 + alpha_f * x1;
            let pf2 = bf * pf1 + alpha_f * x2;
            let pf3 = bf * pf2 + alpha_f * x3;
            let ef0 = bf * ema_f + xf0;
            let ef1 = bf2 * ema_f + pf1;
            let ef2 = bf3 * ema_f + pf2;
            let ef3 = bf4 * ema_f + pf3;
            ema_f = ef3;

            let xs0 = alpha_s * x0;
            let ps1 = bs * xs0 + alpha_s * x1;
            let ps2 = bs * ps1 + alpha_s * x2;
            let ps3 = bs * ps2 + alpha_s * x3;
            let es0 = bs * ema_s + xs0;
            let es1 = bs2 * ema_s + ps1;
            let es2 = bs3 * ema_s + ps2;
            let es3 = bs4 * ema_s + ps3;
            ema_s = es3;

            let m0 = ef0 - es0;
            let m1 = ef1 - es1;
            let m2 = ef2 - es2;
            let m3 = ef3 - es3;

            let xm0 = alpha_sig * m0;
            let pm1 = bsig * xm0 + alpha_sig * m1;
            let pm2 = bsig * pm1 + alpha_sig * m2;
            let pm3 = bsig * pm2 + alpha_sig * m3;
            let sig0 = bsig * ema_sig + xm0;
            let sig1 = bsig2 * ema_sig + pm1;
            let sig2 = bsig3 * ema_sig + pm2;
            let sig3 = bsig4 * ema_sig + pm3;
            ema_sig = sig3;

            out.extend_from_slice(&[
                emit(m0, sig0),
                emit(m1, sig1),
                emit(m2, sig2),
                emit(m3, sig3),
            ]);
        }
        let rem = chunks.remainder();
        match rem.len() {
            0 => {}
            1 => {
                let x0 = rem[0].unwrap_or(f64::NAN);
                let ef0 = bf * ema_f + alpha_f * x0;
                let es0 = bs * ema_s + alpha_s * x0;
                let m0 = ef0 - es0;
                let sig0 = bsig * ema_sig + alpha_sig * m0;
                out.push(emit(m0, sig0));
            }
            2 => {
                let x0 = rem[0].unwrap_or(f64::NAN);
                let x1 = rem[1].unwrap_or(f64::NAN);
                let xf0 = alpha_f * x0;
                let pf1 = bf * xf0 + alpha_f * x1;
                let xs0 = alpha_s * x0;
                let ps1 = bs * xs0 + alpha_s * x1;
                let m0 = (bf * ema_f + xf0) - (bs * ema_s + xs0);
                let m1 = (bf2 * ema_f + pf1) - (bs2 * ema_s + ps1);
                let xm0 = alpha_sig * m0;
                let pm1 = bsig * xm0 + alpha_sig * m1;
                out.extend_from_slice(&[
                    emit(m0, bsig * ema_sig + xm0),
                    emit(m1, bsig2 * ema_sig + pm1),
                ]);
            }
            _ => {
                let x0 = rem[0].unwrap_or(f64::NAN);
                let x1 = rem[1].unwrap_or(f64::NAN);
                let x2 = rem[2].unwrap_or(f64::NAN);
                let xf0 = alpha_f * x0;
                let pf1 = bf * xf0 + alpha_f * x1;
                let pf2 = bf * pf1 + alpha_f * x2;
                let xs0 = alpha_s * x0;
                let ps1 = bs * xs0 + alpha_s * x1;
                let ps2 = bs * ps1 + alpha_s * x2;
                let m0 = (bf * ema_f + xf0) - (bs * ema_s + xs0);
                let m1 = (bf2 * ema_f + pf1) - (bs2 * ema_s + ps1);
                let m2 = (bf3 * ema_f + pf2) - (bs3 * ema_s + ps2);
                let xm0 = alpha_sig * m0;
                let pm1 = bsig * xm0 + alpha_sig * m1;
                let pm2 = bsig * pm1 + alpha_sig * m2;
                out.extend_from_slice(&[
                    emit(m0, bsig * ema_sig + xm0),
                    emit(m1, bsig2 * ema_sig + pm1),
                    emit(m2, bsig3 * ema_sig + pm2),
                ]);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes};

    fn small() -> Macd {
        Macd::new(2, 3, 2)
    }

    // Hand-computed for (fast, slow, signal) = (2, 3, 2) on closes [1, 2, 4, 3].
    // fast EMA (alpha 2/3): seed 1.5 at idx 1, then 19/6 at idx 2, 55/18 at idx 3.
    // slow EMA (alpha 1/2): seed 7/3 at idx 2, then 8/3 at idx 3.
    // macd line at idx 2: 19/6 - 7/3 = 5/6. At idx 3: 55/18 - 8/3 = 7/18.
    // signal: seed = mean(5/6, 7/18) = 11/18.
    // histogram: 7/18 - 11/18 = -2/9.
    #[test]
    fn hand_computed_alignment() {
        let out = small().value(&closes(&[1.0, 2.0, 4.0, 3.0])).unwrap();
        approx(out.macd, 7.0 / 18.0);
        approx(out.signal, 11.0 / 18.0);
        approx(out.histogram, -2.0 / 9.0);
    }

    #[test]
    fn warm_up() {
        // slow + signal - 1 = 4 bars.
        assert_eq!(small().value(&closes(&[1.0, 2.0, 4.0])), None);
        assert!(small().value(&closes(&[1.0, 2.0, 4.0, 3.0])).is_some());
    }

    #[test]
    fn flat_series_is_zero() {
        let out = small().value(&closes(&[5.0; 4])).unwrap();
        approx(out.macd, 0.0);
        approx(out.signal, 0.0);
        approx(out.histogram, 0.0);
    }

    #[test]
    fn non_finite_is_none() {
        assert_eq!(small().value(&closes(&[f64::NAN, 2.0, 4.0, 3.0])), None);
    }

    #[test]
    fn default_params() {
        let m = Macd::default();
        assert_eq!((m.fast, m.slow, m.signal), (12, 26, 9));
    }

    #[test]
    #[should_panic]
    fn fast_not_below_slow_panics() {
        Macd::new(3, 3, 2);
    }

    #[test]
    #[should_panic]
    fn zero_period_panics() {
        Macd::new(0, 3, 2);
    }
}
