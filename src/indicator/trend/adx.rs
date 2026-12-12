//! Average directional index (Wilder), with +DI and -DI.

use crate::data::{Bar, BarData};
use crate::indicator::Series;
use crate::indicator::{Indicator, tail_of};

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

    // Wilder smoothing depends on the whole history: compute every bar in one
    // fused streaming pass with zero intermediate allocations.
    fn history(&self, series: &Series<'_>) -> Vec<Option<AdxOutput>> {
        let len = series.len();
        let p = self.period;
        let warmup = 2 * p;
        if len < warmup {
            return vec![None; len];
        }
        let mut out = Vec::with_capacity(len);
        out.resize(warmup - 1, None);

        let alpha = 1.0 / p as f64;
        let b1 = 1.0 - alpha;

        #[inline(always)]
        fn step_inputs(prev: &Bar, cur: &Bar) -> (f64, f64, f64) {
            let (ph, pl, pc) = (prev.high(), prev.low(), prev.close());
            let (ch, cl) = (cur.high(), cur.low());
            if !(ph.is_finite()
                && pl.is_finite()
                && ch.is_finite()
                && cl.is_finite()
                && pc.is_finite())
            {
                return (f64::NAN, f64::NAN, f64::NAN);
            }
            let tr = (ch - cl).max((ch - pc).abs()).max((cl - pc).abs());
            let up = ch - ph;
            let down = pl - cl;
            // Non-short-circuiting bitwise `&` compiles branchlessly (cmov/blend).
            let plus = if (up > down) & (up > 0.0) { up } else { 0.0 };
            let minus = if (down > up) & (down > 0.0) {
                down
            } else {
                0.0
            };
            (tr, plus, minus)
        }

        #[inline(always)]
        fn di_dx(t: f64, plus: f64, minus: f64) -> (f64, f64, f64) {
            // Decouple DX division from DI division so both divisions execute in parallel.
            let (pdi, mdi) = if t == 0.0 {
                (0.0, 0.0)
            } else {
                let scale = 100.0 / t;
                (plus * scale, minus * scale)
            };
            let dm_sum = plus + minus;
            let dx = if dm_sum == 0.0 {
                0.0
            } else {
                100.0 * (plus - minus).abs() / dm_sum
            };
            (pdi, mdi, dx)
        }

        // Seed smooth_tr, smooth_plus, smooth_minus over bars 1..=p.
        let (mut sum_tr, mut sum_plus, mut sum_minus) = (0.0, 0.0, 0.0);
        let mut prev = &series[0];
        for cur in &series[1..=p] {
            let (tr, plus, minus) = step_inputs(prev, cur);
            sum_tr += tr;
            sum_plus += plus;
            sum_minus += minus;
            prev = cur;
        }
        let mut sm_tr = sum_tr * alpha;
        let mut sm_plus = sum_plus * alpha;
        let mut sm_minus = sum_minus * alpha;

        let (mut pdi, mut mdi, dx0) = di_dx(sm_tr, sm_plus, sm_minus);
        let mut sum_dx = dx0;
        // Accumulate remaining p - 1 DX values over bars p+1 .. 2*p.
        for cur in &series[p + 1..warmup] {
            let (tr, plus, minus) = step_inputs(prev, cur);
            sm_tr = b1 * sm_tr + alpha * tr;
            sm_plus = b1 * sm_plus + alpha * plus;
            sm_minus = b1 * sm_minus + alpha * minus;
            let (p_di, m_di, dx) = di_dx(sm_tr, sm_plus, sm_minus);
            pdi = p_di;
            mdi = m_di;
            sum_dx += dx;
            prev = cur;
        }
        let mut adx = sum_dx * alpha;
        let emit = |a: f64, p_di: f64, m_di: f64| -> Option<AdxOutput> {
            if a.is_finite() && p_di.is_finite() && m_di.is_finite() {
                Some(AdxOutput {
                    adx: a,
                    plus_di: p_di,
                    minus_di: m_di,
                })
            } else {
                None
            }
        };
        out.push(emit(adx, pdi, mdi));

        let b2 = b1 * b1;
        let b3 = b2 * b1;
        let b4 = b2 * b2;

        // 4-step prefix-invariant blocked Wilder recurrences for TR, +DM, -DM, and ADX.
        let rest = &series[warmup..];
        let mut chunks = rest.chunks_exact(4);
        for c in &mut chunks {
            let (tr0, p0, m0) = step_inputs(prev, &c[0]);
            let (tr1, p1, m1) = step_inputs(&c[0], &c[1]);
            let (tr2, p2, m2) = step_inputs(&c[1], &c[2]);
            let (tr3, p3, m3) = step_inputs(&c[2], &c[3]);
            prev = &c[3];

            let xt0 = alpha * tr0;
            let pt1 = b1 * xt0 + alpha * tr1;
            let pt2 = b1 * pt1 + alpha * tr2;
            let pt3 = b1 * pt2 + alpha * tr3;
            let st0 = b1 * sm_tr + xt0;
            let st1 = b2 * sm_tr + pt1;
            let st2 = b3 * sm_tr + pt2;
            let st3 = b4 * sm_tr + pt3;
            sm_tr = st3;

            let xp0 = alpha * p0;
            let pp1 = b1 * xp0 + alpha * p1;
            let pp2 = b1 * pp1 + alpha * p2;
            let pp3 = b1 * pp2 + alpha * p3;
            let sp0 = b1 * sm_plus + xp0;
            let sp1 = b2 * sm_plus + pp1;
            let sp2 = b3 * sm_plus + pp2;
            let sp3 = b4 * sm_plus + pp3;
            sm_plus = sp3;

            let xm0 = alpha * m0;
            let pm1 = b1 * xm0 + alpha * m1;
            let pm2 = b1 * pm1 + alpha * m2;
            let pm3 = b1 * pm2 + alpha * m3;
            let sm0 = b1 * sm_minus + xm0;
            let sm1 = b2 * sm_minus + pm1;
            let sm2 = b3 * sm_minus + pm2;
            let sm3 = b4 * sm_minus + pm3;
            sm_minus = sm3;

            let (pdi0, mdi0, dx0) = di_dx(st0, sp0, sm0);
            let (pdi1, mdi1, dx1) = di_dx(st1, sp1, sm1);
            let (pdi2, mdi2, dx2) = di_dx(st2, sp2, sm2);
            let (pdi3, mdi3, dx3) = di_dx(st3, sp3, sm3);

            let xd0 = alpha * dx0;
            let pd1 = b1 * xd0 + alpha * dx1;
            let pd2 = b1 * pd1 + alpha * dx2;
            let pd3 = b1 * pd2 + alpha * dx3;
            let a0 = b1 * adx + xd0;
            let a1 = b2 * adx + pd1;
            let a2 = b3 * adx + pd2;
            let a3 = b4 * adx + pd3;
            adx = a3;

            out.extend_from_slice(&[
                emit(a0, pdi0, mdi0),
                emit(a1, pdi1, mdi1),
                emit(a2, pdi2, mdi2),
                emit(a3, pdi3, mdi3),
            ]);
        }
        let rem = chunks.remainder();
        match rem.len() {
            0 => {}
            1 => {
                let (tr0, p0, m0) = step_inputs(prev, &rem[0]);
                let st0 = b1 * sm_tr + alpha * tr0;
                let sp0 = b1 * sm_plus + alpha * p0;
                let sm0 = b1 * sm_minus + alpha * m0;
                let (pdi0, mdi0, dx0) = di_dx(st0, sp0, sm0);
                let a0 = b1 * adx + alpha * dx0;
                out.push(emit(a0, pdi0, mdi0));
            }
            2 => {
                let (tr0, p0, m0) = step_inputs(prev, &rem[0]);
                let (tr1, p1, m1) = step_inputs(&rem[0], &rem[1]);
                let xt0 = alpha * tr0;
                let pt1 = b1 * xt0 + alpha * tr1;
                let xp0 = alpha * p0;
                let pp1 = b1 * xp0 + alpha * p1;
                let xm0 = alpha * m0;
                let pm1 = b1 * xm0 + alpha * m1;
                let (pdi0, mdi0, dx0) =
                    di_dx(b1 * sm_tr + xt0, b1 * sm_plus + xp0, b1 * sm_minus + xm0);
                let (pdi1, mdi1, dx1) =
                    di_dx(b2 * sm_tr + pt1, b2 * sm_plus + pp1, b2 * sm_minus + pm1);
                let xd0 = alpha * dx0;
                let pd1 = b1 * xd0 + alpha * dx1;
                out.extend_from_slice(&[
                    emit(b1 * adx + xd0, pdi0, mdi0),
                    emit(b2 * adx + pd1, pdi1, mdi1),
                ]);
            }
            _ => {
                let (tr0, p0, m0) = step_inputs(prev, &rem[0]);
                let (tr1, p1, m1) = step_inputs(&rem[0], &rem[1]);
                let (tr2, p2, m2) = step_inputs(&rem[1], &rem[2]);
                let xt0 = alpha * tr0;
                let pt1 = b1 * xt0 + alpha * tr1;
                let pt2 = b1 * pt1 + alpha * tr2;
                let xp0 = alpha * p0;
                let pp1 = b1 * xp0 + alpha * p1;
                let pp2 = b1 * pp1 + alpha * p2;
                let xm0 = alpha * m0;
                let pm1 = b1 * xm0 + alpha * m1;
                let pm2 = b1 * pm1 + alpha * m2;
                let (pdi0, mdi0, dx0) =
                    di_dx(b1 * sm_tr + xt0, b1 * sm_plus + xp0, b1 * sm_minus + xm0);
                let (pdi1, mdi1, dx1) =
                    di_dx(b2 * sm_tr + pt1, b2 * sm_plus + pp1, b2 * sm_minus + pm1);
                let (pdi2, mdi2, dx2) =
                    di_dx(b3 * sm_tr + pt2, b3 * sm_plus + pp2, b3 * sm_minus + pm2);
                let xd0 = alpha * dx0;
                let pd1 = b1 * xd0 + alpha * dx1;
                let pd2 = b1 * pd1 + alpha * dx2;
                out.extend_from_slice(&[
                    emit(b1 * adx + xd0, pdi0, mdi0),
                    emit(b2 * adx + pd1, pdi1, mdi1),
                    emit(b3 * adx + pd2, pdi2, mdi2),
                ]);
            }
        }
        out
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
