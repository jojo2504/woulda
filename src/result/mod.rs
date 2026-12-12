//! Output of a backtest.

use crate::backtest::config::{Ticker, TickerId};
use crate::backtest::order::{Fill, Order, OrderId, Unfilled};
use crate::data::DataIssue;
use crate::portfolio::Portfolio;

/// State of the account at the close of one slot.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EquityPoint {
    /// Slot, UTC seconds.
    pub timestamp: i64,
    /// Cash plus every position at its last price, in the base currency.
    pub equity: f64,
    /// Cash in the base currency. Negative when borrowing on margin.
    pub cash: f64,
    /// Sum of `|quantity| * price` over all positions, in the base currency.
    /// Divide by `equity` for leverage.
    pub gross_exposure: f64,
    /// Risk-free cash accrual fraction earned over the step ending at this
    /// point (`0.0` on the first point or when `cash_rate` is `0.0`).
    #[cfg_attr(feature = "serde", serde(default))]
    pub cash_return: f64,
}

/// Long or short.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Direction {
    /// Bought first, sold to close.
    Long,
    /// Sold first, bought back to close.
    Short,
}

/// One round trip: from a flat position to flat again. A fill that flips a
/// position from long to short closes one trade and opens the next.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Trade {
    /// Ticker traded.
    pub ticker: TickerId,
    /// Long or short.
    pub direction: Direction,
    /// Slot of the first fill.
    pub entry_time: i64,
    /// Slot of the fill that made the position flat. `None` while open.
    pub exit_time: Option<i64>,
    /// Largest absolute quantity held during the trade.
    pub quantity: f64,
    /// Average entry price, in the instrument's currency.
    pub entry_price: f64,
    /// Average exit price, in the instrument's currency. `None` until
    /// something was closed.
    pub exit_price: Option<f64>,
    /// Profit in the base currency, after fees, borrow costs and FX.
    /// For an open trade, the open part is valued at the last price.
    pub pnl: f64,
    /// Fees paid, in the base currency.
    pub fees: f64,
    /// Cost of the entries in the base currency: `sum(price * quantity * fx)`.
    /// `pnl / cost` is the trade's return.
    pub cost: f64,
}

impl Trade {
    /// `pnl / cost`. 0 if the cost is 0.
    pub fn return_pct(&self) -> f64 {
        if self.cost == 0.0 {
            0.0
        } else {
            self.pnl / self.cost
        }
    }

    /// `exit_time - entry_time` in seconds. `None` while open.
    pub fn duration(&self) -> Option<i64> {
        Some(self.exit_time? - self.entry_time)
    }
}

/// Something the engine did on its own.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Event {
    /// The cross margin pool fell below its maintenance requirement. Every
    /// open order was cancelled and positions were liquidated (each close
    /// is an [`Event::Liquidation`]); no rule ran on this slot.
    MarginCall {
        /// Slot of the check.
        timestamp: i64,
        /// `true` if it hit during the bar: positions with a bar on this
        /// slot closed at once, at their price when the pool reached
        /// maintenance (or at the open, if the bar opened past it).
        /// Positions without a bar close at their next open. `false` if it
        /// hit at the close: positions close at their next open.
        intrabar: bool,
        /// `true` if finer bars ([`Config::with_intrabar`](crate::backtest::Config::with_intrabar))
        /// placed the breach in time; `false` if the worst case was assumed
        /// (every price moving from its open to its worst at once).
        resolved: bool,
        /// Pool equity at the breach.
        equity: f64,
        /// Maintenance requirement at the breach.
        requirement: f64,
    },
    /// A position was closed (in full or in part) by a margin call or, for
    /// an isolated position, by its own liquidation.
    Liquidation {
        /// Slot of the fill.
        timestamp: i64,
        /// Ticker.
        ticker: TickerId,
        /// Quantity closed.
        quantity: f64,
        /// Fill price, slippage included, instrument currency.
        price: f64,
        /// Liquidation penalty charged, base currency (also in the fill's fee).
        penalty: f64,
    },
    /// A liquidation of a perpetual filled past the bankruptcy price: the
    /// loss beyond the margin was covered (paid into cash) by the
    /// exchange's insurance fund.
    InsuranceFund {
        /// Slot of the liquidation.
        timestamp: i64,
        /// Ticker liquidated.
        ticker: TickerId,
        /// Amount covered, base currency.
        amount: f64,
    },
    /// A dividend was paid (positive `amount`) or charged to a short
    /// (negative).
    Dividend {
        /// Ex-date slot.
        timestamp: i64,
        /// Ticker.
        ticker: TickerId,
        /// Cash per share, instrument currency.
        per_share: f64,
        /// Cash received, base currency.
        amount: f64,
    },
    /// Shares were split.
    Split {
        /// Effective slot.
        timestamp: i64,
        /// Ticker.
        ticker: TickerId,
        /// New shares per old share.
        ratio: f64,
    },
    /// A ticker was delisted; its position was closed at `price`.
    Delisted {
        /// Effective slot.
        timestamp: i64,
        /// Ticker.
        ticker: TickerId,
        /// Price per share paid out, instrument currency (`None` if flat
        /// and no price was given).
        price: Option<f64>,
    },
    /// A rule's [`Ctx::modify`](crate::backtest::Ctx::modify) was invalid
    /// (bad price or quantity, or quantity not above what already filled).
    /// The order was left unchanged.
    ModifyRejected {
        /// Slot of the request.
        timestamp: i64,
        /// The order.
        order_id: OrderId,
    },
}

/// A bar dropped under [`DataPolicy::Lenient`](crate::backtest::config::DataPolicy::Lenient).
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DataWarning {
    /// Ticker of the bar.
    #[cfg_attr(feature = "serde", serde(with = "crate::serde_util::interned"))]
    pub ticker: Ticker,
    /// Slot of the bar.
    pub timestamp: i64,
    /// Why it was dropped.
    pub issue: DataIssue,
}

/// Everything a run produced.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BacktestResult {
    /// Account state at the close of every slot from the start date on.
    /// Warm-up slots are not included.
    pub equity_curve: Vec<EquityPoint>,
    /// Trades, in execution order. A partially filled order has one fill
    /// per bar it traded on.
    pub fills: Vec<Fill>,
    /// Orders that left the book without filling completely.
    pub unfilled: Vec<Unfilled>,
    /// Orders still waiting when the data ended.
    pub open_orders: Vec<(OrderId, Order)>,
    /// Round trips, in the order they opened. Open ones have no `exit_time`.
    pub trades: Vec<Trade>,
    /// Margin calls and other engine actions.
    pub events: Vec<Event>,
    /// Bars dropped by the data policy.
    pub data_warnings: Vec<DataWarning>,
    /// Cash and positions at the end.
    pub portfolio: Portfolio,
}

impl BacktestResult {
    /// Simple return of every step of the equity curve:
    /// `returns()[i] = equity[i + 1] / equity[i] - 1`, the return earned
    /// up to `equity_curve[i + 1].timestamp`.
    ///
    /// The vector has `equity_curve.len() - 1` entries (none for a curve of
    /// fewer than two points), so results on the same data line up slot by
    /// slot. A step from a non-positive equity has no defined return and is
    /// `0.0`. Unlike [`Metrics`](crate::metrics::Metrics), which skips those
    /// steps, nothing is dropped.
    pub fn returns(&self) -> Vec<f64> {
        self.equity_curve
            .windows(2)
            .map(|pair| {
                let (prev, next) = (pair[0].equity, pair[1].equity);
                let r = if prev > 0.0 { next / prev - 1.0 } else { 0.0 };
                if r.is_finite() { r } else { 0.0 }
            })
            .collect()
    }

    /// Simple return of every step of the equity curve in excess of the
    /// step's realized risk-free cash accrual (`returns()[i] - equity_curve[i + 1].cash_return`).
    ///
    /// Has the same length and alignment as [`returns`](Self::returns). When
    /// `cash_return` is `0.0`, equals [`returns`](Self::returns). Tiny
    /// floating-point residuals (`<= 1e-12`) from matching a non-zero
    /// `cash_return` are snapped to `0.0` so idle cash yields exact zeros.
    pub fn excess_returns(&self) -> Vec<f64> {
        self.equity_curve
            .windows(2)
            .map(|pair| {
                let (prev, next) = (pair[0].equity, pair[1].equity);
                let r = if prev > 0.0 { next / prev - 1.0 } else { 0.0 };
                if !r.is_finite() {
                    return 0.0;
                }
                let c = pair[1].cash_return;
                let ex = r - c;
                if c != 0.0 && ex.abs() <= 1e-12 * (1.0 + r.abs()) {
                    0.0
                } else if ex.is_finite() {
                    ex
                } else {
                    0.0
                }
            })
            .collect()
    }

    /// Timestamps matching [`returns`](Self::returns): the slot at the end
    /// of each step.
    pub fn return_timestamps(&self) -> Vec<i64> {
        self.equity_curve
            .iter()
            .skip(1)
            .map(|p| p.timestamp)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn curve(values: &[f64]) -> BacktestResult {
        BacktestResult {
            equity_curve: values
                .iter()
                .enumerate()
                .map(|(i, &equity)| EquityPoint {
                    timestamp: i as i64 * 86_400,
                    equity,
                    cash: equity,
                    gross_exposure: 0.0,
                    cash_return: 0.0,
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn returns_are_one_per_step() {
        let r = curve(&[100.0, 110.0, 99.0]);
        let returns = r.returns();
        assert_eq!(returns.len(), 2);
        assert!((returns[0] - 0.1).abs() < 1e-12);
        assert!((returns[1] + 0.1).abs() < 1e-12);
        assert_eq!(r.return_timestamps(), vec![86_400, 172_800]);
    }

    #[test]
    fn short_curves_have_no_returns() {
        assert!(curve(&[]).returns().is_empty());
        assert!(curve(&[100.0]).returns().is_empty());
        assert!(curve(&[100.0]).return_timestamps().is_empty());
    }

    #[test]
    fn steps_from_non_positive_equity_are_zero() {
        let returns = curve(&[100.0, 0.0, 50.0, -10.0, 20.0]).returns();
        assert_eq!(returns.len(), 4);
        assert!((returns[0] + 1.0).abs() < 1e-12);
        assert_eq!(returns[1], 0.0);
        assert_eq!(returns[3], 0.0);
    }
}
