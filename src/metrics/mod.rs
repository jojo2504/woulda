//! Performance metrics computed from a [`BacktestResult`].
//!
//! Every field is finite. Where a formula has no defined value (empty
//! curve, no returns, no losing trades, zero denominator), the field is `0.0`.

use std::fmt;

use crate::result::BacktestResult;

/// Seconds in a year of 365.25 days.
const SECONDS_PER_YEAR: f64 = 31_557_600.0;

/// Seconds in a day.
const SECONDS_PER_DAY: f64 = 86_400.0;

/// Summary statistics of one backtest run.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Metrics {
    /// First equity value of the curve. 0.0 if the curve is empty.
    pub start_equity: f64,
    /// Last equity value of the curve. 0.0 if the curve is empty.
    pub end_equity: f64,
    /// `end_equity / start_equity - 1`. 0.0 if `start_equity` is not positive.
    pub total_return: f64,
    /// Span of the curve in years of 365.25 days.
    pub years: f64,
    /// Compound annual growth rate. 0.0 unless the curve spans a positive
    /// time and both end equities are positive.
    pub cagr: f64,
    /// Period returns per year: `returns / years`. 0.0 if `years` is not
    /// positive.
    pub periods_per_year: f64,
    /// Annualised volatility: sample standard deviation of the period returns
    /// times `sqrt(periods_per_year)`. 0.0 with fewer than two returns.
    pub volatility: f64,
    /// Annualised Sharpe ratio against the risk-free rate. 0.0 if the standard
    /// deviation is 0 or there are fewer than two returns.
    pub sharpe: f64,
    /// Annualised Sortino ratio: mean excess return over downside deviation,
    /// where the downside deviation is taken over all returns. 0.0 if the
    /// downside deviation is 0, or if returns do not vary (like Sharpe):
    /// on a flat curve the ratio would be `-sqrt(periods_per_year)` whatever
    /// the risk-free rate, which carries no information.
    pub sortino: f64,
    /// Largest peak-to-trough fall of equity as a fraction in `[0, 1]`. A
    /// fall below zero equity is capped at 1.0. 0.0 if the curve is empty.
    pub max_drawdown: f64,
    /// Longest time in seconds from a peak until equity got back to that
    /// peak, or to the last point if it never did. 0 if there was no drawdown.
    pub max_drawdown_duration: i64,
    /// Mean of `gross_exposure / equity` over points with positive equity.
    /// 0.0 if there are none.
    pub exposure: f64,
    /// Number of closed trades. Open trades are not counted.
    pub trades: usize,
    /// Share of closed trades with positive pnl. 0.0 if there are no closed
    /// trades.
    pub win_rate: f64,
    /// Sum of positive closed pnl divided by the absolute sum of negative
    /// closed pnl. 0.0 if there are no losing closed trades, because the ratio
    /// has no finite value there. Never infinite.
    pub profit_factor: f64,
    /// Mean of `Trade::return_pct` over closed trades. 0.0 if there are none.
    pub avg_trade_return: f64,
    /// Mean holding time of closed trades in seconds. 0.0 if there are none.
    pub avg_holding: f64,
}

impl Metrics {
    /// Computes the metrics of `result`.
    ///
    /// `risk_free` is the annual risk-free rate as a fraction (0.03 = 3%).
    pub fn compute(result: &BacktestResult, risk_free: f64) -> Self {
        let curve = &result.equity_curve;

        let (start_equity, end_equity, years) = match (curve.first(), curve.last()) {
            (Some(first), Some(last)) => (
                first.equity,
                last.equity,
                last.timestamp.saturating_sub(first.timestamp) as f64 / SECONDS_PER_YEAR,
            ),
            _ => (0.0, 0.0, 0.0),
        };

        let total_return = if start_equity > 0.0 {
            end_equity / start_equity - 1.0
        } else {
            0.0
        };

        let cagr = if years > 0.0 && start_equity > 0.0 && end_equity > 0.0 {
            (end_equity / start_equity).powf(1.0 / years) - 1.0
        } else {
            0.0
        };

        // Period returns. A step from a non-positive equity has no return.
        let returns: Vec<f64> = curve
            .windows(2)
            .filter_map(|pair| match pair {
                [prev, next] if prev.equity > 0.0 => Some(next.equity / prev.equity - 1.0),
                _ => None,
            })
            .collect();

        let n = returns.len() as f64;
        let periods_per_year = if years > 0.0 { n / years } else { 0.0 };

        let mean = if returns.is_empty() {
            0.0
        } else {
            returns.iter().sum::<f64>() / n
        };

        let std_dev = if returns.len() >= 2 {
            let sum_sq: f64 = returns.iter().map(|r| (r - mean).powi(2)).sum();
            (sum_sq / (n - 1.0)).sqrt()
        } else {
            0.0
        };

        let volatility = std_dev * periods_per_year.sqrt();

        // Per-period risk-free rate.
        let rf_period = if periods_per_year > 0.0 {
            (1.0 + risk_free).powf(1.0 / periods_per_year) - 1.0
        } else {
            0.0
        };

        let sharpe = if returns.len() >= 2 && std_dev > 0.0 && periods_per_year > 0.0 {
            (mean - rf_period) / std_dev * periods_per_year.sqrt()
        } else {
            0.0
        };

        let downside = if returns.is_empty() {
            0.0
        } else {
            let sum_sq: f64 = returns
                .iter()
                .map(|r| (r - rf_period).min(0.0).powi(2))
                .sum();
            (sum_sq / n).sqrt()
        };

        let sortino = if downside > 0.0 && std_dev > 0.0 && periods_per_year > 0.0 {
            (mean - rf_period) / downside * periods_per_year.sqrt()
        } else {
            0.0
        };

        // Drawdowns. `peak` is the running maximum as (equity, timestamp).
        // `drawdown_from` is the peak time of the drawdown in progress.
        let mut peak: Option<(f64, i64)> = None;
        let mut drawdown_from: Option<i64> = None;
        let mut max_drawdown = 0.0_f64;
        let mut max_drawdown_duration = 0_i64;

        for point in curve {
            let (peak_equity, peak_time) = peak.unwrap_or((point.equity, point.timestamp));
            if point.equity >= peak_equity {
                if let Some(start) = drawdown_from.take() {
                    max_drawdown_duration =
                        max_drawdown_duration.max(point.timestamp.saturating_sub(start));
                }
                peak = Some((point.equity, point.timestamp));
            } else {
                peak = Some((peak_equity, peak_time));
                if peak_equity > 0.0 {
                    if drawdown_from.is_none() {
                        drawdown_from = Some(peak_time);
                    }
                    let fall = (peak_equity - point.equity) / peak_equity;
                    max_drawdown = max_drawdown.max(fall.min(1.0));
                }
            }
        }

        if let (Some(start), Some(last)) = (drawdown_from, curve.last()) {
            max_drawdown_duration = max_drawdown_duration.max(last.timestamp.saturating_sub(start));
        }

        let (exposure_sum, exposure_count) = curve
            .iter()
            .filter(|p| p.equity > 0.0)
            .fold((0.0_f64, 0_usize), |(sum, count), p| {
                (sum + p.gross_exposure / p.equity, count + 1)
            });
        let exposure = if exposure_count > 0 {
            exposure_sum / exposure_count as f64
        } else {
            0.0
        };

        let closed: Vec<_> = result
            .trades
            .iter()
            .filter(|t| t.exit_time.is_some())
            .collect();
        let trade_count = closed.len();
        let count = trade_count as f64;

        let winners = closed.iter().filter(|t| t.pnl > 0.0).count();
        let win_rate = if trade_count > 0 {
            winners as f64 / count
        } else {
            0.0
        };

        let gross_profit: f64 = closed.iter().map(|t| t.pnl).filter(|p| *p > 0.0).sum();
        let gross_loss: f64 = closed
            .iter()
            .map(|t| t.pnl)
            .filter(|p| *p < 0.0)
            .map(f64::abs)
            .sum();
        let profit_factor = if gross_loss > 0.0 {
            gross_profit / gross_loss
        } else {
            0.0
        };

        let avg_trade_return = if trade_count > 0 {
            closed.iter().map(|t| t.return_pct()).sum::<f64>() / count
        } else {
            0.0
        };

        let durations: Vec<f64> = closed
            .iter()
            .filter_map(|t| t.duration())
            .map(|d| d as f64)
            .collect();
        let avg_holding = if durations.is_empty() {
            0.0
        } else {
            durations.iter().sum::<f64>() / durations.len() as f64
        };

        Self {
            start_equity: finite_or_zero(start_equity),
            end_equity: finite_or_zero(end_equity),
            total_return: finite_or_zero(total_return),
            years: finite_or_zero(years),
            cagr: finite_or_zero(cagr),
            periods_per_year: finite_or_zero(periods_per_year),
            volatility: finite_or_zero(volatility),
            sharpe: finite_or_zero(sharpe),
            sortino: finite_or_zero(sortino),
            max_drawdown: finite_or_zero(max_drawdown),
            max_drawdown_duration,
            exposure: finite_or_zero(exposure),
            trades: trade_count,
            win_rate: finite_or_zero(win_rate),
            profit_factor: finite_or_zero(profit_factor),
            avg_trade_return: finite_or_zero(avg_trade_return),
            avg_holding: finite_or_zero(avg_holding),
        }
    }
}

/// Replaces a NaN or infinite value with 0.0.
fn finite_or_zero(x: f64) -> f64 {
    if x.is_finite() { x } else { 0.0 }
}

impl fmt::Display for Metrics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "Backtest metrics")?;
        writeln!(f, "  Start equity:        {:>14.2}", self.start_equity)?;
        writeln!(f, "  End equity:          {:>14.2}", self.end_equity)?;
        writeln!(
            f,
            "  Total return:        {:>13.2}%",
            self.total_return * 100.0
        )?;
        writeln!(f, "  CAGR:                {:>13.2}%", self.cagr * 100.0)?;
        writeln!(f, "  Years:               {:>14.2}", self.years)?;
        writeln!(
            f,
            "  Volatility:          {:>13.2}%",
            self.volatility * 100.0
        )?;
        writeln!(f, "  Sharpe:              {:>14.2}", self.sharpe)?;
        writeln!(f, "  Sortino:             {:>14.2}", self.sortino)?;
        writeln!(
            f,
            "  Max drawdown:        {:>13.2}%",
            self.max_drawdown * 100.0
        )?;
        writeln!(
            f,
            "  Max drawdown length: {:>11.1} days",
            self.max_drawdown_duration as f64 / SECONDS_PER_DAY
        )?;
        writeln!(f, "  Exposure:            {:>13.2}%", self.exposure * 100.0)?;
        writeln!(f, "  Closed trades:       {:>14}", self.trades)?;
        writeln!(f, "  Win rate:            {:>13.2}%", self.win_rate * 100.0)?;
        writeln!(f, "  Profit factor:       {:>14.2}", self.profit_factor)?;
        writeln!(
            f,
            "  Avg trade return:    {:>13.2}%",
            self.avg_trade_return * 100.0
        )?;
        write!(
            f,
            "  Avg holding:         {:>11.1} days",
            self.avg_holding / SECONDS_PER_DAY
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backtest::config::TickerId;
    use crate::result::{BacktestResult, Direction, EquityPoint, Trade};

    const TOL: f64 = 1e-9;
    const DAY: i64 = 86_400;

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < TOL,
            "expected {expected}, got {actual}"
        );
    }

    /// Result with one point per value, one day apart, starting at timestamp 0.
    fn daily(values: &[f64]) -> BacktestResult {
        BacktestResult {
            equity_curve: values
                .iter()
                .enumerate()
                .map(|(i, &equity)| EquityPoint {
                    timestamp: i as i64 * DAY,
                    equity,
                    cash: 0.0,
                    gross_exposure: 0.0,
                })
                .collect(),
            ..Default::default()
        }
    }

    fn trade(entry: i64, exit: Option<i64>, pnl: f64, cost: f64) -> Trade {
        Trade {
            ticker: TickerId(0),
            direction: Direction::Long,
            entry_time: entry,
            exit_time: exit,
            quantity: 1.0,
            entry_price: 1.0,
            exit_price: exit.map(|_| 1.0),
            pnl,
            fees: 0.0,
            cost,
        }
    }

    #[test]
    fn empty_result_is_all_zero() {
        let m = Metrics::compute(&BacktestResult::default(), 0.03);
        assert_eq!(m.start_equity, 0.0);
        assert_eq!(m.end_equity, 0.0);
        assert_eq!(m.total_return, 0.0);
        assert_eq!(m.years, 0.0);
        assert_eq!(m.cagr, 0.0);
        assert_eq!(m.periods_per_year, 0.0);
        assert_eq!(m.volatility, 0.0);
        assert_eq!(m.sharpe, 0.0);
        assert_eq!(m.sortino, 0.0);
        assert_eq!(m.max_drawdown, 0.0);
        assert_eq!(m.max_drawdown_duration, 0);
        assert_eq!(m.exposure, 0.0);
        assert_eq!(m.trades, 0);
        assert_eq!(m.win_rate, 0.0);
        assert_eq!(m.profit_factor, 0.0);
        assert_eq!(m.avg_trade_return, 0.0);
        assert_eq!(m.avg_holding, 0.0);
    }

    #[test]
    fn single_point_has_no_return_and_no_panic() {
        let m = Metrics::compute(&daily(&[100.0]), 0.03);
        assert_eq!(m.start_equity, 100.0);
        assert_eq!(m.end_equity, 100.0);
        assert_eq!(m.total_return, 0.0);
        assert_eq!(m.years, 0.0);
        assert_eq!(m.cagr, 0.0);
        assert_eq!(m.periods_per_year, 0.0);
        assert_eq!(m.volatility, 0.0);
        assert_eq!(m.sharpe, 0.0);
    }

    #[test]
    fn flat_curve_has_zero_risk_and_drawdown() {
        let m = Metrics::compute(&daily(&[100.0; 4]), 0.03);
        assert_close(m.total_return, 0.0);
        assert_close(m.cagr, 0.0);
        assert_close(m.periods_per_year, 365.25);
        assert_eq!(m.volatility, 0.0);
        assert_eq!(m.sharpe, 0.0);
        // Returns do not vary: Sortino is 0, like Sharpe, even though every
        // return is below the risk-free rate.
        assert_eq!(m.sortino, 0.0);
        assert_eq!(m.max_drawdown, 0.0);
        assert_eq!(m.max_drawdown_duration, 0);

        let m0 = Metrics::compute(&daily(&[100.0; 4]), 0.0);
        assert_eq!(m0.sortino, 0.0);
    }

    /// Curve 100, 110, 99, 88, 110 (daily). Returns are 0.1, -0.1, -1/9, 0.25.
    #[test]
    fn recovered_drawdown_curve() {
        let m = Metrics::compute(&daily(&[100.0, 110.0, 99.0, 88.0, 110.0]), 0.0);

        let years = 4.0 * DAY as f64 / SECONDS_PER_YEAR;
        assert_close(m.years, years);
        assert_close(m.total_return, 0.1);
        assert_close(m.cagr, 1.1_f64.powf(1.0 / years) - 1.0);
        assert_close(m.periods_per_year, 4.0 / years);

        // Peak 110 falls to 88: (110 - 88) / 110.
        assert_close(m.max_drawdown, 0.2);
        // Peak at day 1, recovered at day 4: 3 days.
        assert_eq!(m.max_drawdown_duration, 3 * DAY);

        // Sum of returns 5/36, mean 5/144, sum of squares 3073/32400,
        // sample variance = (3073/32400 - 4 * (5/144)^2) / 3 = 3889/129600.
        assert_close(m.volatility, (3889.0 / 129_600.0 * 365.25_f64).sqrt());
        let sharpe_expected = (5.0 / 144.0) / (3889.0 / 129_600.0_f64).sqrt() * 365.25_f64.sqrt();
        assert_close(m.sharpe, sharpe_expected);
    }

    #[test]
    fn unrecovered_drawdown_runs_to_last_point() {
        // Peak at day 1 (110), never recovered; last point at day 3.
        let m = Metrics::compute(&daily(&[100.0, 110.0, 99.0, 88.0]), 0.0);
        assert_eq!(m.max_drawdown_duration, 2 * DAY);
        assert_close(m.max_drawdown, 0.2);
    }

    #[test]
    fn longest_drawdown_is_kept_across_episodes() {
        // First drawdown: day 1 to day 3 (recovered to 110), 2 days.
        // Second drawdown: from day 3 peak, unrecovered at day 4, 1 day.
        let m = Metrics::compute(&daily(&[100.0, 110.0, 99.0, 110.0, 100.0]), 0.0);
        assert_eq!(m.max_drawdown_duration, 2 * DAY);
        assert_close(m.max_drawdown, 0.1);
    }

    #[test]
    fn trade_statistics_ignore_open_trades() {
        let trades = vec![
            trade(0, Some(DAY), 10.0, 100.0),    // return 0.10, 1 day
            trade(0, Some(3 * DAY), -4.0, 50.0), // return -0.08, 3 days
            trade(0, Some(2 * DAY), 6.0, 40.0),  // return 0.15, 2 days
            trade(0, None, 100.0, 10.0),         // open: ignored
        ];
        let result = BacktestResult {
            trades,
            ..Default::default()
        };
        let m = Metrics::compute(&result, 0.0);

        assert_eq!(m.trades, 3);
        assert_close(m.win_rate, 2.0 / 3.0);
        // (10 + 6) / |-4|. The open trade's +100 is not in it.
        assert_close(m.profit_factor, 4.0);
        assert_close(m.avg_trade_return, 0.17 / 3.0);
        // (1 + 3 + 2) / 3 days.
        assert_close(m.avg_holding, 2.0 * DAY as f64);
    }

    #[test]
    fn profit_factor_is_zero_without_losing_trades() {
        let result = BacktestResult {
            trades: vec![trade(0, Some(DAY), 5.0, 50.0)],
            ..Default::default()
        };
        let m = Metrics::compute(&result, 0.0);
        assert_eq!(m.profit_factor, 0.0);
        assert_close(m.win_rate, 1.0);
    }

    #[test]
    fn only_open_trades_gives_zero_trade_stats() {
        let result = BacktestResult {
            trades: vec![trade(0, None, 5.0, 50.0)],
            ..Default::default()
        };
        let m = Metrics::compute(&result, 0.0);
        assert_eq!(m.trades, 0);
        assert_eq!(m.win_rate, 0.0);
        assert_eq!(m.avg_trade_return, 0.0);
        assert_eq!(m.avg_holding, 0.0);
    }

    #[test]
    fn exposure_skips_non_positive_equity() {
        let point = |timestamp, equity, gross_exposure| EquityPoint {
            timestamp,
            equity,
            cash: 0.0,
            gross_exposure,
        };
        let result = BacktestResult {
            equity_curve: vec![
                point(0, 100.0, 50.0),     // 0.5
                point(DAY, 200.0, 100.0),  // 0.5
                point(2 * DAY, 0.0, 10.0), // skipped
                point(3 * DAY, -5.0, 5.0), // skipped
            ],
            ..Default::default()
        };
        let m = Metrics::compute(&result, 0.0);
        assert_close(m.exposure, 0.5);
        // Equity fell from 200 to 0 and then to -5: capped at a full loss.
        assert_close(m.max_drawdown, 1.0);
    }

    #[test]
    fn display_does_not_panic() {
        let m = Metrics::compute(&daily(&[100.0, 110.0, 99.0, 88.0, 110.0]), 0.03);
        let text = format!("{m}");
        assert!(text.contains("Total return"));
        assert!(text.contains("Max drawdown length"));
        let empty = format!("{}", Metrics::compute(&BacktestResult::default(), 0.0));
        assert!(empty.contains("Sharpe"));
    }
}
