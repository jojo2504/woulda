//! ZigZag swing points.

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{Indicator, Source, tail_of};
use crate::indicator::{Series, cached_history};

/// ZigZag: the last confirmed swing high or low. A swing is confirmed once
/// the input reverses by `threshold` (a fraction: `0.05` is 5%) from its
/// extreme, so the value never changes after the fact (no repainting), but
/// it lags the actual turn.
///
/// Warm-up: until the first swing is confirmed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ZigZag<I = Source> {
    threshold: f64,
    input: I,
}

/// The last confirmed swing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Swing {
    /// Input value at the swing point.
    pub price: f64,
    /// Whether it is a swing high (else a swing low).
    pub high: bool,
    /// How many bars ago the swing point was.
    pub bars_ago: usize,
}

impl ZigZag {
    /// ZigZag on close with the given reversal threshold.
    ///
    /// # Panics
    ///
    /// Panics unless `0 < threshold < 1`.
    pub fn new(threshold: f64) -> Self {
        assert!(
            threshold > 0.0 && threshold < 1.0,
            "ZigZag threshold must be in (0, 1)"
        );
        Self {
            threshold,
            input: Source::Close,
        }
    }
}

impl<I> ZigZag<I> {
    /// Reads `input` instead of the close: a [`Source`] or any `f64`
    /// indicator with positive values.
    pub fn on<J: Indicator<Output = f64>>(self, input: J) -> ZigZag<J> {
        ZigZag {
            threshold: self.threshold,
            input,
        }
    }
}

impl Default for ZigZag {
    /// ZigZag(5%) on close.
    fn default() -> Self {
        Self::new(0.05)
    }
}

/// Direction being tracked, with the running extreme `(value, bar)`.
#[derive(Clone, Copy)]
enum Leg {
    /// No swing yet: the highest and lowest values so far.
    Start {
        high: (f64, usize),
        low: (f64, usize),
    },
    /// Rising since the last swing low: the highest value since.
    Up((f64, usize)),
    /// Falling since the last swing high: the lowest value since.
    Down((f64, usize)),
}

impl<I: Indicator<Output = f64>> Indicator for ZigZag<I> {
    type Output = Swing;

    fn key(&self) -> Option<String> {
        Some(format!("{:?}({})", self.threshold, self.input.key()?))
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.input.tickers(out);
    }

    fn value(&self, series: &[Bar]) -> Option<Swing> {
        self.history(&Series::new(series)).pop().flatten()
    }

    fn tail(&self, series: &[Bar], n: usize) -> Option<Vec<Swing>> {
        tail_of(&self.history(&Series::new(series)), n)
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<Swing>> {
        let input = cached_history(&self.input, series);
        let (up, down) = (1.0 + self.threshold, 1.0 - self.threshold);
        let mut leg: Option<Leg> = None;
        // Last confirmed swing: (price, high, bar).
        let mut last: Option<(f64, bool, usize)> = None;
        let mut out = Vec::with_capacity(input.len());
        for (i, v) in input.iter().enumerate() {
            let v = match v {
                Some(v) if v.is_finite() && *v > 0.0 => *v,
                // Before the first value: warm-up. After it: a gap breaks
                // the swings for good.
                _ if leg.is_none() => {
                    out.push(None);
                    continue;
                }
                _ => {
                    out.resize(input.len(), None);
                    break;
                }
            };
            leg = Some(match leg {
                None => Leg::Start {
                    high: (v, i),
                    low: (v, i),
                },
                Some(Leg::Start { high, low }) => {
                    if v <= high.0 * down {
                        last = Some((high.0, true, high.1));
                        Leg::Down((v, i))
                    } else if v >= low.0 * up {
                        last = Some((low.0, false, low.1));
                        Leg::Up((v, i))
                    } else {
                        Leg::Start {
                            high: if v > high.0 { (v, i) } else { high },
                            low: if v < low.0 { (v, i) } else { low },
                        }
                    }
                }
                Some(Leg::Up(high)) => {
                    if v <= high.0 * down {
                        last = Some((high.0, true, high.1));
                        Leg::Down((v, i))
                    } else {
                        Leg::Up(if v > high.0 { (v, i) } else { high })
                    }
                }
                Some(Leg::Down(low)) => {
                    if v >= low.0 * up {
                        last = Some((low.0, false, low.1));
                        Leg::Up((v, i))
                    } else {
                        Leg::Down(if v < low.0 { (v, i) } else { low })
                    }
                }
            });
            out.push(last.map(|(price, high, bar)| Swing {
                price,
                high,
                bars_ago: i - bar,
            }));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::closes;

    #[test]
    fn confirms_swings_after_reversal() {
        let bars = closes(&[100.0, 104.0, 110.0, 108.0, 104.0, 99.0, 105.0]);
        let zz = ZigZag::new(0.05);
        assert_eq!(zz.value(&bars[..2]), None);
        // 110 is more than 5% above 100: the low of 100 is confirmed.
        assert_eq!(
            zz.value(&bars[..4]),
            Some(Swing {
                price: 100.0,
                high: false,
                bars_ago: 3
            })
        );
        // 108 is not 5% below 110; 104 is.
        assert_eq!(
            zz.value(&bars[..5]),
            Some(Swing {
                price: 110.0,
                high: true,
                bars_ago: 2
            })
        );
        // 105 is more than 5% above the low of 99.
        assert_eq!(
            zz.value(&bars),
            Some(Swing {
                price: 99.0,
                high: false,
                bars_ago: 1
            })
        );
    }

    #[test]
    fn first_swing_can_be_a_low() {
        let bars = closes(&[100.0, 98.0, 97.0, 103.0]);
        assert_eq!(
            ZigZag::new(0.05).value(&bars),
            Some(Swing {
                price: 97.0,
                high: false,
                bars_ago: 1
            })
        );
    }
}
