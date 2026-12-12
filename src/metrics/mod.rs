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
    /// CAGR over maximum drawdown. 0.0 if there was no drawdown.
    #[cfg_attr(feature = "serde", serde(default))]
    pub calmar: f64,
    /// Mean `return_pct` of winning closed trades over the absolute mean
    /// `return_pct` of losing ones. 0.0 without a winner or without a loser.
    #[cfg_attr(feature = "serde", serde(default))]
    pub payoff_ratio: f64,
    /// Mean pnl per closed trade, base currency: `win_rate * average win -
    /// loss rate * average loss`, with break-even trades counted in neither.
    /// 0.0 if there are no closed trades.
    #[cfg_attr(feature = "serde", serde(default))]
    pub expectancy: f64,
    /// System Quality Number (Van Tharp): `sqrt(min(trades, 100))` times
    /// the mean over the sample standard deviation of closed trades'
    /// `return_pct`. The cap at 100 trades keeps it from growing with the
    /// sample alone. 0.0 with fewer than two closed trades or no spread.
    #[cfg_attr(feature = "serde", serde(default))]
    pub sqn: f64,
    /// Longest run of winning closed trades, in exit order. A break-even
    /// trade ends a run.
    #[cfg_attr(feature = "serde", serde(default))]
    pub max_consecutive_wins: usize,
    /// Longest run of losing closed trades, in exit order. A break-even
    /// trade ends a run.
    #[cfg_attr(feature = "serde", serde(default))]
    pub max_consecutive_losses: usize,
    /// Mean depth of the drawdowns, as a fraction in `[0, 1]`: one value per
    /// episode from a peak until equity regains it (or the last point),
    /// the deepest fall of that episode. 0.0 if there was no drawdown.
    #[cfg_attr(feature = "serde", serde(default))]
    pub avg_drawdown: f64,
    /// Mean length in seconds of the same episodes. 0.0 if there was no
    /// drawdown.
    #[cfg_attr(feature = "serde", serde(default))]
    pub avg_drawdown_duration: f64,
    /// Historical value at risk at 95%: the loss of the worst 5% period
    /// return (the `ceil(0.05 n)`-th smallest), as a positive fraction of
    /// equity, per period (bar) of the curve. 0.0 if that return is not a
    /// loss or there are no returns.
    #[cfg_attr(feature = "serde", serde(default))]
    pub var_95: f64,
    /// Conditional value at risk at 95% (expected shortfall): the mean loss
    /// of the same worst 5% of period returns, as a positive fraction.
    /// 0.0 if their mean is not a loss or there are no returns.
    #[cfg_attr(feature = "serde", serde(default))]
    pub cvar_95: f64,
    /// [`var_95`](Self::var_95) at 99%.
    #[cfg_attr(feature = "serde", serde(default))]
    pub var_99: f64,
    /// [`cvar_95`](Self::cvar_95) at 99%.
    #[cfg_attr(feature = "serde", serde(default))]
    pub cvar_99: f64,
    /// Geometric annualised return in excess of the risk-free rate (or
    /// realized per-step cash yield under [`Metrics::compute_excess`]).
    #[cfg_attr(feature = "serde", serde(default))]
    pub excess_cagr: f64,
}

impl Metrics {
    /// Computes the metrics of `result`.
    ///
    /// `risk_free` is the annual risk-free rate as a fraction (0.03 = 3%).
    pub fn compute(result: &BacktestResult, risk_free: f64) -> Self {
        Self::compute_inner(result, Some(risk_free))
    }

    /// Computes the metrics of `result` using each step's realized
    /// [`EquityPoint::cash_return`](crate::result::EquityPoint::cash_return)
    /// as the per-period risk-free rate.
    ///
    /// Sharpe, Sortino, and [`excess_cagr`](Self::excess_cagr) are computed
    /// from excess returns so idle cash earning a time-varying rate yields
    /// `sharpe = 0.0`, `sortino = 0.0`, and `excess_cagr = 0.0`.
    pub fn compute_excess(result: &BacktestResult) -> Self {
        Self::compute_inner(result, None)
    }

    fn compute_inner(result: &BacktestResult, fixed_risk_free: Option<f64>) -> Self {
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
        let need_excess = fixed_risk_free.is_none();
        let mut raw_returns: Vec<f64> = Vec::with_capacity(curve.len().saturating_sub(1));
        let mut excess_returns: Vec<f64> = if need_excess {
            Vec::with_capacity(curve.len().saturating_sub(1))
        } else {
            Vec::new()
        };
        let mut cash_factor = 1.0_f64;
        for pair in curve.windows(2) {
            let (prev, next) = (pair[0], pair[1]);
            if prev.equity > 0.0 {
                let r = next.equity / prev.equity - 1.0;
                raw_returns.push(r);
                if need_excess {
                    let c = next.cash_return;
                    let ex = r - c;
                    let ex = if c != 0.0 && ex.abs() <= 1e-12 * (1.0 + r.abs()) {
                        0.0
                    } else {
                        ex
                    };
                    excess_returns.push(ex);
                    cash_factor *= 1.0 + c;
                }
            }
        }

        let excess_cagr = match fixed_risk_free {
            Some(rf) => {
                if years > 0.0 && start_equity > 0.0 && end_equity > 0.0 && (1.0 + rf) > 0.0 {
                    (1.0 + cagr) / (1.0 + rf) - 1.0
                } else {
                    0.0
                }
            }
            None => {
                if years > 0.0 && start_equity > 0.0 && end_equity > 0.0 && cash_factor > 0.0 {
                    let ratio = (end_equity / start_equity) / cash_factor;
                    if (ratio - 1.0).abs() <= 1e-12 {
                        0.0
                    } else {
                        ratio.powf(1.0 / years) - 1.0
                    }
                } else {
                    0.0
                }
            }
        };

        let stat_returns: &[f64] = if fixed_risk_free.is_some() {
            &raw_returns
        } else {
            &excess_returns
        };
        let n = stat_returns.len() as f64;
        let periods_per_year = if years > 0.0 { n / years } else { 0.0 };

        let mean = if stat_returns.is_empty() {
            0.0
        } else {
            stat_returns.iter().sum::<f64>() / n
        };

        let std_dev = if stat_returns.len() >= 2 {
            let sum_sq: f64 = stat_returns.iter().map(|r| (r - mean).powi(2)).sum();
            (sum_sq / (n - 1.0)).sqrt()
        } else {
            0.0
        };

        let volatility = std_dev * periods_per_year.sqrt();

        // Per-period risk-free rate (0 when already subtracted per step).
        let rf_period = match fixed_risk_free {
            Some(risk_free) if periods_per_year > 0.0 => {
                (1.0 + risk_free).powf(1.0 / periods_per_year) - 1.0
            }
            _ => 0.0,
        };

        let non_degenerate = if fixed_risk_free.is_some() {
            std_dev > 0.0
        } else {
            std_dev > 1e-12
        };

        let sharpe = if stat_returns.len() >= 2 && non_degenerate && periods_per_year > 0.0 {
            (mean - rf_period) / std_dev * periods_per_year.sqrt()
        } else {
            0.0
        };

        let downside = if stat_returns.is_empty() {
            0.0
        } else {
            let sum_sq: f64 = stat_returns
                .iter()
                .map(|r| (r - rf_period).min(0.0).powi(2))
                .sum();
            (sum_sq / n).sqrt()
        };

        let sortino = if downside > 0.0 && non_degenerate && periods_per_year > 0.0 {
            (mean - rf_period) / downside * periods_per_year.sqrt()
        } else {
            0.0
        };

        // Drawdowns and exposure in a single allocation-free pass.
        let mut peak: Option<(f64, i64)> = None;
        let mut drawdown_from: Option<i64> = None;
        let mut max_drawdown = 0.0_f64;
        let mut max_drawdown_duration = 0_i64;
        let mut episode_depth = 0.0_f64;
        let mut episode_count = 0_usize;
        let mut episode_depth_sum = 0.0_f64;
        let mut episode_duration_sum = 0.0_f64;
        let mut exposure_sum = 0.0_f64;
        let mut exposure_count = 0_usize;

        for point in curve {
            if point.equity > 0.0 {
                exposure_sum += point.gross_exposure / point.equity;
                exposure_count += 1;
            }
            let (peak_equity, peak_time) = peak.unwrap_or((point.equity, point.timestamp));
            if point.equity >= peak_equity {
                if let Some(start) = drawdown_from.take() {
                    let duration = point.timestamp.saturating_sub(start);
                    max_drawdown_duration = max_drawdown_duration.max(duration);
                    episode_count += 1;
                    episode_depth_sum += episode_depth;
                    episode_duration_sum += duration as f64;
                    episode_depth = 0.0;
                }
                peak = Some((point.equity, point.timestamp));
            } else {
                peak = Some((peak_equity, peak_time));
                if peak_equity > 0.0 {
                    if drawdown_from.is_none() {
                        drawdown_from = Some(peak_time);
                    }
                    let fall = ((peak_equity - point.equity) / peak_equity).min(1.0);
                    max_drawdown = max_drawdown.max(fall);
                    episode_depth = episode_depth.max(fall);
                }
            }
        }

        if let (Some(start), Some(last)) = (drawdown_from, curve.last()) {
            let duration = last.timestamp.saturating_sub(start);
            max_drawdown_duration = max_drawdown_duration.max(duration);
            episode_count += 1;
            episode_depth_sum += episode_depth;
            episode_duration_sum += duration as f64;
        }

        let (avg_drawdown, avg_drawdown_duration) = if episode_count == 0 {
            (0.0, 0.0)
        } else {
            let k = episode_count as f64;
            (episode_depth_sum / k, episode_duration_sum / k)
        };

        let calmar = if max_drawdown > 0.0 {
            cagr / max_drawdown
        } else {
            0.0
        };

        // O(n) tail risk for 95% and 99% in-place on `raw_returns` (we no longer need it).
        let ((var_95, cvar_95), (var_99, cvar_99)) = tail_risks_95_99(&mut raw_returns);

        let exposure = if exposure_count > 0 {
            exposure_sum / exposure_count as f64
        } else {
            0.0
        };

        // Single pass over closed trades for all scalar stats, plus exit-order streaks.
        let mut trade_count = 0_usize;
        let mut winners = 0_usize;
        let mut gross_profit = 0.0_f64;
        let mut gross_loss = 0.0_f64;
        let mut pnl_sum = 0.0_f64;
        let mut ret_sum = 0.0_f64;
        let mut win_ret_sum = 0.0_f64;
        let mut win_ret_count = 0_usize;
        let mut loss_ret_sum = 0.0_f64;
        let mut loss_ret_count = 0_usize;
        let mut dur_sum = 0.0_f64;
        let mut dur_count = 0_usize;
        let mut by_exit: Vec<(i64, f64)> = Vec::with_capacity(result.trades.len());
        let mut exit_sorted = true;
        let mut prev_exit = i64::MIN;
        for t in &result.trades {
            let Some(exit) = t.exit_time else {
                continue;
            };
            trade_count += 1;
            if exit < prev_exit {
                exit_sorted = false;
            }
            prev_exit = exit;
            by_exit.push((exit, t.pnl));
            pnl_sum += t.pnl;
            if t.pnl > 0.0 {
                winners += 1;
                gross_profit += t.pnl;
            } else if t.pnl < 0.0 {
                gross_loss += t.pnl.abs();
            }
            let r = t.return_pct();
            ret_sum += r;
            if r > 0.0 {
                win_ret_sum += r;
                win_ret_count += 1;
            } else if r < 0.0 {
                loss_ret_sum += r;
                loss_ret_count += 1;
            }
            if let Some(d) = t.duration() {
                dur_sum += d as f64;
                dur_count += 1;
            }
        }
        let count = trade_count as f64;
        let win_rate = if trade_count > 0 {
            winners as f64 / count
        } else {
            0.0
        };
        let profit_factor = if gross_loss > 0.0 {
            gross_profit / gross_loss
        } else {
            0.0
        };
        let avg_trade_return = if trade_count > 0 {
            ret_sum / count
        } else {
            0.0
        };
        let payoff_ratio = if win_ret_count > 0 && loss_ret_count > 0 {
            let avg_win = win_ret_sum / win_ret_count as f64;
            let avg_loss = loss_ret_sum / loss_ret_count as f64;
            if avg_loss < 0.0 {
                avg_win / avg_loss.abs()
            } else {
                0.0
            }
        } else {
            0.0
        };
        let expectancy = if trade_count > 0 {
            pnl_sum / count
        } else {
            0.0
        };
        let sqn = if trade_count >= 2 {
            let mean = avg_trade_return;
            let var = result
                .trades
                .iter()
                .filter(|t| t.exit_time.is_some())
                .map(|t| (t.return_pct() - mean).powi(2))
                .sum::<f64>()
                / (count - 1.0);
            let sd = var.sqrt();
            if sd > 0.0 {
                (count.min(100.0)).sqrt() * mean / sd
            } else {
                0.0
            }
        } else {
            0.0
        };

        // Streaks in exit order; ties keep the trade order.
        if !exit_sorted {
            by_exit.sort_by_key(|(exit, _)| *exit);
        }
        let (mut wins_run, mut losses_run) = (0_usize, 0_usize);
        let (mut max_consecutive_wins, mut max_consecutive_losses) = (0_usize, 0_usize);
        for (_, pnl) in by_exit {
            if pnl > 0.0 {
                wins_run += 1;
                losses_run = 0;
            } else if pnl < 0.0 {
                losses_run += 1;
                wins_run = 0;
            } else {
                wins_run = 0;
                losses_run = 0;
            }
            max_consecutive_wins = max_consecutive_wins.max(wins_run);
            max_consecutive_losses = max_consecutive_losses.max(losses_run);
        }

        let avg_holding = if dur_count == 0 {
            0.0
        } else {
            dur_sum / dur_count as f64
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
            calmar: finite_or_zero(calmar),
            payoff_ratio: finite_or_zero(payoff_ratio),
            expectancy: finite_or_zero(expectancy),
            sqn: finite_or_zero(sqn),
            max_consecutive_wins,
            max_consecutive_losses,
            avg_drawdown: finite_or_zero(avg_drawdown),
            avg_drawdown_duration: finite_or_zero(avg_drawdown_duration),
            var_95: finite_or_zero(var_95),
            cvar_95: finite_or_zero(cvar_95),
            var_99: finite_or_zero(var_99),
            cvar_99: finite_or_zero(cvar_99),
            excess_cagr: finite_or_zero(excess_cagr),
        }
    }
}

/// Historical value at risk and expected shortfall at 95% and 99% in O(n)
/// in-place without cloning or full sorting.
fn tail_risks_95_99(returns: &mut [f64]) -> ((f64, f64), (f64, f64)) {
    if returns.is_empty() {
        return ((0.0, 0.0), (0.0, 0.0));
    }
    let len = returns.len();
    let n = len as f64;
    // The tail share is computed in floating point: (1 - 0.95) * 20 is
    // 1.0000000000000009, which must count as one return, not two.
    let k95 = ((0.05 * n - 1e-9).ceil() as usize).clamp(1, len);
    let k99 = ((0.01 * n - 1e-9).ceil() as usize).clamp(1, k95);

    let (_, &mut v95, _) = returns.select_nth_unstable_by(k95 - 1, f64::total_cmp);
    let var_95 = (-v95).max(0.0);
    let cvar_95 = (-(returns[..k95].iter().sum::<f64>() / k95 as f64)).max(0.0);

    let tail = &mut returns[..k95];
    let (_, &mut v99, _) = tail.select_nth_unstable_by(k99 - 1, f64::total_cmp);
    let var_99 = (-v99).max(0.0);
    let cvar_99 = (-(tail[..k99].iter().sum::<f64>() / k99 as f64)).max(0.0);

    ((var_95, cvar_95), (var_99, cvar_99))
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
        writeln!(
            f,
            "  Avg holding:         {:>11.1} days",
            self.avg_holding / SECONDS_PER_DAY
        )?;
        writeln!(f, "  Calmar:              {:>14.2}", self.calmar)?;
        writeln!(f, "  Payoff ratio:        {:>14.2}", self.payoff_ratio)?;
        writeln!(f, "  Expectancy:          {:>14.2}", self.expectancy)?;
        writeln!(f, "  SQN:                 {:>14.2}", self.sqn)?;
        writeln!(
            f,
            "  Max streak (W / L):  {:>8} / {:<4}",
            self.max_consecutive_wins, self.max_consecutive_losses
        )?;
        writeln!(
            f,
            "  Avg drawdown:        {:>13.2}%",
            self.avg_drawdown * 100.0
        )?;
        writeln!(
            f,
            "  Avg drawdown length: {:>11.1} days",
            self.avg_drawdown_duration / SECONDS_PER_DAY
        )?;
        writeln!(
            f,
            "  VaR / CVaR 95%:      {:>6.2}% / {:.2}%",
            self.var_95 * 100.0,
            self.cvar_95 * 100.0
        )?;
        write!(
            f,
            "  VaR / CVaR 99%:      {:>6.2}% / {:.2}%",
            self.var_99 * 100.0,
            self.cvar_99 * 100.0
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
                    cash_return: 0.0,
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
        assert_eq!(m.calmar, 0.0);
        assert_eq!(m.payoff_ratio, 0.0);
        assert_eq!(m.expectancy, 0.0);
        assert_eq!(m.sqn, 0.0);
        assert_eq!(m.max_consecutive_wins, 0);
        assert_eq!(m.max_consecutive_losses, 0);
        assert_eq!(m.avg_drawdown, 0.0);
        assert_eq!(m.avg_drawdown_duration, 0.0);
        assert_eq!(m.var_95, 0.0);
        assert_eq!(m.cvar_95, 0.0);
        assert_eq!(m.var_99, 0.0);
        assert_eq!(m.cvar_99, 0.0);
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
            cash_return: 0.0,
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

    /// Curve 100, 110, 99, 88, 110, 100 (daily). Two episodes: day 1 to day 4
    /// (depth 22 / 110 = 0.2, 3 days), then day 4 to day 5 (depth 10 / 110 =
    /// 1/11, unrecovered, 1 day).
    #[test]
    fn drawdown_episodes_are_averaged() {
        let m = Metrics::compute(&daily(&[100.0, 110.0, 99.0, 88.0, 110.0, 100.0]), 0.0);

        assert_close(m.max_drawdown, 0.2);
        assert_eq!(m.max_drawdown_duration, 3 * DAY);
        assert_close(m.avg_drawdown, (0.2 + 1.0 / 11.0) / 2.0);
        // (3 + 1) days / 2 episodes.
        assert_close(m.avg_drawdown_duration, 2.0 * DAY as f64);

        // End equity equals start equity, so CAGR is 0 and so is Calmar.
        assert_close(m.cagr, 0.0);
        assert_close(m.calmar, m.cagr / m.max_drawdown);
    }

    #[test]
    fn calmar_is_zero_without_drawdown() {
        // 100, 110, 121: rising, so CAGR is positive but there is no drawdown.
        let m = Metrics::compute(&daily(&[100.0, 110.0, 121.0]), 0.0);
        assert!(m.cagr > 0.0);
        assert_eq!(m.max_drawdown, 0.0);
        assert_eq!(m.calmar, 0.0);
        assert_eq!(m.avg_drawdown, 0.0);
        assert_eq!(m.avg_drawdown_duration, 0.0);
    }

    /// Closed trades in exit order, with return_pct in brackets:
    /// day 1 win 10 / 100 [0.10], day 2 win 4 / 40 [0.10], day 3 loss -5 / 100
    /// [-0.05], day 4 loss -2 / 50 [-0.04], day 5 break-even 0 / 100 [0],
    /// day 6 win 20 / 200 [0.10], day 7 loss -8 / 80 [-0.10].
    /// The vec is shuffled and holds an open trade that must be ignored.
    #[test]
    fn trade_ratios_and_streaks_follow_exit_order() {
        let result = BacktestResult {
            trades: vec![
                trade(0, Some(6 * DAY), 20.0, 200.0),
                trade(0, Some(3 * DAY), -5.0, 100.0),
                trade(0, Some(7 * DAY), -8.0, 80.0),
                trade(0, Some(DAY), 10.0, 100.0),
                trade(0, Some(5 * DAY), 0.0, 100.0),
                trade(0, Some(2 * DAY), 4.0, 40.0),
                trade(0, Some(4 * DAY), -2.0, 50.0),
                trade(0, None, 1000.0, 10.0),
            ],
            ..Default::default()
        };
        let m = Metrics::compute(&result, 0.0);

        assert_eq!(m.trades, 7);
        // Break-even is neither a win nor a loss in the win rate.
        assert_close(m.win_rate, 3.0 / 7.0);
        // Gross profit 10 + 4 + 20 = 34, gross loss 5 + 2 + 8 = 15.
        assert_close(m.profit_factor, 34.0 / 15.0);
        // Average win return 0.10, average loss return (-0.05 - 0.10 - 0.04) / 3
        // = -0.19 / 3: payoff = 0.10 / (0.19 / 3) = 30 / 19.
        assert_close(m.payoff_ratio, 30.0 / 19.0);
        // Net pnl 19 over 7 trades. The open trade's 1000 is not in it.
        assert_close(m.expectancy, 19.0 / 7.0);
        // Returns sum to 0.11, sum of squares 0.0441. Sample variance
        // (0.0441 - 0.11^2 / 7) / 6 = 1483 / 210000, so
        // sqn = sqrt(7) * (0.11 / 7) / sqrt(1483 / 210000)
        //     = 0.11 / sqrt(7 * 1483 / 210000).
        assert_close(m.sqn, 0.11 / (7.0 * 1483.0 / 210_000.0_f64).sqrt());
        // Exit order: W W L L BE W L. The break-even ends the loss run that
        // would otherwise be 3 long, and the vec order would give 1 win run.
        assert_eq!(m.max_consecutive_wins, 2);
        assert_eq!(m.max_consecutive_losses, 2);
    }

    #[test]
    fn payoff_ratio_is_zero_without_losers() {
        let result = BacktestResult {
            trades: vec![
                trade(0, Some(DAY), 5.0, 50.0),
                trade(0, Some(2 * DAY), 3.0, 30.0),
            ],
            ..Default::default()
        };
        let m = Metrics::compute(&result, 0.0);
        assert_eq!(m.payoff_ratio, 0.0);
        // (5 + 3) / 2.
        assert_close(m.expectancy, 4.0);
    }

    #[test]
    fn sqn_is_zero_with_one_trade() {
        let result = BacktestResult {
            trades: vec![trade(0, Some(DAY), 5.0, 50.0)],
            ..Default::default()
        };
        let m = Metrics::compute(&result, 0.0);
        assert_eq!(m.trades, 1);
        assert_eq!(m.sqn, 0.0);
    }

    /// Equity starting at 100, compounded by `returns`, one point per period.
    fn curve_from_returns(returns: &[f64]) -> BacktestResult {
        let mut equity = 100.0;
        let mut values = vec![equity];
        for r in returns {
            equity *= 1.0 + r;
            values.push(equity);
        }
        daily(&values)
    }

    /// 20 period returns. Sorted, the smallest is -0.10 and the second -0.06.
    /// With n = 20: 95% has k = ceil(0.05 * 20) = 1, so VaR = CVaR = 0.10.
    /// 99% has k = ceil(0.2) = 1, so VaR = CVaR = 0.10.
    #[test]
    fn tail_risk_with_twenty_periods() {
        let returns = [
            0.02, -0.03, 0.01, -0.10, 0.04, 0.03, -0.01, 0.05, 0.02, -0.06, 0.01, 0.03, -0.02,
            0.04, 0.02, 0.01, -0.04, 0.03, 0.02, 0.01,
        ];
        let m = Metrics::compute(&curve_from_returns(&returns), 0.0);
        assert_close(m.var_95, 0.10);
        assert_close(m.cvar_95, 0.10);
        assert_close(m.var_99, 0.10);
        assert_close(m.cvar_99, 0.10);
    }

    /// 40 period returns: 0.01 each, except -0.08 and -0.12. Sorted, the two
    /// smallest are -0.12 and -0.08. With n = 40: 95% has k = ceil(0.05 * 40)
    /// = 2, so VaR = 0.08 and CVaR = (0.12 + 0.08) / 2 = 0.10.
    /// 99% has k = ceil(0.4) = 1, so VaR = CVaR = 0.12.
    #[test]
    fn tail_risk_with_forty_periods() {
        let mut returns = vec![0.01; 40];
        returns[7] = -0.08;
        returns[23] = -0.12;
        let m = Metrics::compute(&curve_from_returns(&returns), 0.0);
        assert_close(m.var_95, 0.08);
        assert_close(m.cvar_95, 0.10);
        assert_close(m.var_99, 0.12);
        assert_close(m.cvar_99, 0.12);
    }

    #[test]
    fn tail_risk_is_zero_when_every_return_is_a_gain() {
        let m = Metrics::compute(&curve_from_returns(&[0.01; 20]), 0.0);
        assert_eq!(m.var_95, 0.0);
        assert_eq!(m.cvar_95, 0.0);
        assert_eq!(m.var_99, 0.0);
        assert_eq!(m.cvar_99, 0.0);
    }

    #[test]
    fn display_does_not_panic() {
        let m = Metrics::compute(&daily(&[100.0, 110.0, 99.0, 88.0, 110.0]), 0.03);
        let text = format!("{m}");
        assert!(text.contains("Total return"));
        assert!(text.contains("Max drawdown length"));
        assert!(text.contains("Calmar"));
        assert!(text.contains("VaR / CVaR 95%"));
        let empty = format!("{}", Metrics::compute(&BacktestResult::default(), 0.0));
        assert!(empty.contains("Sharpe"));
    }

    #[test]
    fn tail_risks_95_99_match_sorted_reference_across_sizes() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let u = ((seed >> 11) as f64) / ((1u64 << 53) as f64);
            (u - 0.5) * 0.12
        };
        for len in [1, 2, 5, 19, 20, 40, 100, 333] {
            let rets: Vec<f64> = (0..len).map(|_| next()).collect();
            let res = curve_from_returns(&rets);
            let m = Metrics::compute(&res, 0.0);

            let mut sorted: Vec<f64> = res
                .equity_curve
                .windows(2)
                .map(|w| w[1].equity / w[0].equity - 1.0)
                .collect();
            sorted.sort_by(f64::total_cmp);
            let ref_var_cvar = |alpha: f64| {
                let k = ((alpha * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
                let var = (-sorted[k - 1]).max(0.0);
                let cvar = (-(sorted[..k].iter().sum::<f64>() / k as f64)).max(0.0);
                (var, cvar)
            };
            let (v95, c95) = ref_var_cvar(0.05);
            let (v99, c99) = ref_var_cvar(0.01);
            assert_close(m.var_95, v95);
            assert_close(m.cvar_95, c95);
            assert_close(m.var_99, v99);
            assert_close(m.cvar_99, c99);
        }
    }
}
