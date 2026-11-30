//! Linear regression.

use crate::backtest::config::Ticker;
use crate::data::Bar;
use crate::indicator::{Indicator, Source, finite, window_history};
use crate::indicator::{Series, cached_history};

/// Least-squares line through the last `period` values. Like TradingView's
/// `ta.linreg(source, period, 0)` for `value`.
///
/// Warm-up: `period` bars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinReg<I = Source> {
    period: usize,
    input: I,
}

/// One linear regression reading.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinRegOutput {
    /// The line's value at the current bar.
    pub value: f64,
    /// Change of the line per bar.
    pub slope: f64,
}

impl LinReg {
    /// Regression over `period` closes.
    ///
    /// # Panics
    ///
    /// Panics if `period` is less than 2.
    pub fn new(period: usize) -> Self {
        assert!(period >= 2, "LinReg period must be at least 2");
        Self {
            period,
            input: Source::Close,
        }
    }
}

impl<I> LinReg<I> {
    /// Reads `input` instead of the close: a [`Source`] or any `f64`
    /// indicator.
    pub fn on<J: Indicator<Output = f64>>(self, input: J) -> LinReg<J> {
        LinReg {
            period: self.period,
            input,
        }
    }

    /// Fit over one full window of input values, oldest first at `x = 0`.
    fn of_window(&self, window: &[f64]) -> Option<LinRegOutput> {
        let n = window.len() as f64;
        let sum_x = n * (n - 1.0) / 2.0;
        let sum_xx = (n - 1.0) * n * (2.0 * n - 1.0) / 6.0;
        let (mut sum_y, mut sum_xy) = (0.0, 0.0);
        for (x, y) in window.iter().enumerate() {
            sum_y += y;
            sum_xy += x as f64 * y;
        }
        let slope = (n * sum_xy - sum_x * sum_y) / (n * sum_xx - sum_x * sum_x);
        let intercept = (sum_y - slope * sum_x) / n;
        Some(LinRegOutput {
            value: finite(intercept + slope * (n - 1.0))?,
            slope: finite(slope)?,
        })
    }
}

impl Default for LinReg {
    /// LinReg(20) on close.
    fn default() -> Self {
        Self::new(20)
    }
}

impl<I: Indicator<Output = f64>> Indicator for LinReg<I> {
    type Output = LinRegOutput;

    fn key(&self) -> Option<String> {
        Some(format!("{:?}({})", self.period, self.input.key()?))
    }

    fn tickers(&self, out: &mut Vec<Ticker>) {
        self.input.tickers(out);
    }

    fn value(&self, series: &[Bar]) -> Option<LinRegOutput> {
        self.of_window(&self.input.tail(series, self.period)?)
    }

    fn history(&self, series: &Series<'_>) -> Vec<Option<LinRegOutput>> {
        window_history(&cached_history(&self.input, series), self.period, |w| {
            self.of_window(w)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::indicator::test_util::{approx, closes};

    #[test]
    fn warm_up() {
        assert_eq!(LinReg::new(3).value(&closes(&[1.0, 2.0])), None);
        assert!(LinReg::new(3).value(&closes(&[1.0, 2.0, 3.0])).is_some());
    }

    #[test]
    fn straight_line_is_exact() {
        let out = LinReg::new(4)
            .value(&closes(&[3.0, 5.0, 7.0, 9.0]))
            .unwrap();
        approx(out.value, 9.0);
        approx(out.slope, 2.0);
    }

    #[test]
    fn hand_computed() {
        // y = [1, 3, 2] at x = [0, 1, 2]: slope 0.5, intercept 1.5, value 2.5.
        let out = LinReg::new(3).value(&closes(&[1.0, 3.0, 2.0])).unwrap();
        approx(out.slope, 0.5);
        approx(out.value, 2.5);
    }
}
