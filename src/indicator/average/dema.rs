//! Double and triple exponential moving averages.

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{Indicator, Source, defined, ema_series, finite, pad, tail_of};
use crate::indicator::{Series, cached_history};

/// Double exponential moving average: `2 * EMA - EMA(EMA)`.
///
/// Warm-up: `2 * period - 1` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dema<I = Source> {
    period: usize,
    input: I,
}

/// Triple exponential moving average: `3 * EMA - 3 * EMA(EMA) + EMA(EMA(EMA))`.
///
/// Warm-up: `3 * period - 2` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tema<I = Source> {
    period: usize,
    input: I,
}

macro_rules! multi_ema {
    ($name:ident, $default:literal, $doc:literal) => {
        impl $name {
            #[doc = concat!(stringify!($name), " over `period` closes.")]
            ///
            /// # Panics
            ///
            /// Panics if `period` is 0.
            pub fn new(period: usize) -> Self {
                assert!(
                    period > 0,
                    concat!(stringify!($name), " period must be at least 1")
                );
                Self {
                    period,
                    input: Source::Close,
                }
            }
        }

        impl<I> $name<I> {
            /// Reads `input` instead of the close: a [`Source`] or any `f64`
            /// indicator.
            pub fn on<J: Indicator<Output = f64>>(self, input: J) -> $name<J> {
                $name {
                    period: self.period,
                    input,
                }
            }
        }

        impl Default for $name {
            #[doc = $doc]
            fn default() -> Self {
                Self::new($default)
            }
        }

        impl<I: Indicator<Output = f64>> Indicator for $name<I> {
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

            fn history(&self, series: &Series<'_>) -> Vec<Option<f64>> {
                let values = defined(&cached_history(&self.input, series));
                pad(series.len(), self.combine(&values).into_iter().map(finite))
            }
        }
    };
}

multi_ema!(Dema, 20, "DEMA(20) on close.");
multi_ema!(Tema, 20, "TEMA(20) on close.");

/// The last `n` values of `v`: every EMA series ends at the last input, so
/// the shorter one sets the alignment.
fn last(v: &[f64], n: usize) -> &[f64] {
    &v[v.len() - n..]
}

impl<I> Dema<I> {
    fn combine(&self, values: &[f64]) -> Vec<f64> {
        let e1 = ema_series(values, self.period);
        let e2 = ema_series(&e1, self.period);
        let e1 = last(&e1, e2.len());
        e1.iter().zip(&e2).map(|(a, b)| 2.0 * a - b).collect()
    }
}

impl<I> Tema<I> {
    fn combine(&self, values: &[f64]) -> Vec<f64> {
        let e1 = ema_series(values, self.period);
        let e2 = ema_series(&e1, self.period);
        let e3 = ema_series(&e2, self.period);
        let (e1, e2) = (last(&e1, e3.len()), last(&e2, e3.len()));
        e1.iter()
            .zip(e2)
            .zip(&e3)
            .map(|((a, b), c)| 3.0 * a - 3.0 * b + c)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes};

    #[test]
    fn warm_up() {
        let bars = closes(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0]);
        assert_eq!(Dema::new(3).value(&bars[..4]), None);
        assert!(Dema::new(3).value(&bars[..5]).is_some());
        assert_eq!(Tema::new(3).value(&bars[..6]), None);
        assert!(Tema::new(3).value(&bars[..7]).is_some());
    }

    #[test]
    fn linear_series_has_no_lag() {
        // On a straight line, DEMA and TEMA remove the EMA's lag exactly.
        let bars = closes(&(1..=30).map(f64::from).collect::<Vec<_>>());
        approx(Dema::new(3).value(&bars).unwrap(), 30.0);
        approx(Tema::new(3).value(&bars).unwrap(), 30.0);
    }

    #[test]
    fn hand_computed_dema() {
        // period 2 on [1, 2, 4]: EMA seed 1.5, then 1.5 + 2/3 * 2.5 = 19/6.
        // EMA of [1.5, 19/6] seeded with their mean: 7/3. DEMA = 19/3 - 7/3 = 4.
        approx(Dema::new(2).value(&closes(&[1.0, 2.0, 4.0])).unwrap(), 4.0);
    }
}
