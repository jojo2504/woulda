//! Output of a backtest.

use crate::backtest::config::{Ticker, TickerId};
use crate::backtest::order::{Fill, Order, OrderId, Unfilled};
use crate::data::DataIssue;
use crate::portfolio::Portfolio;

/// State of the account at the close of one slot.
#[derive(Debug, Clone, Copy, PartialEq)]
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
}

/// Long or short.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Bought first, sold to close.
    Long,
    /// Sold first, bought back to close.
    Short,
}

/// One round trip: from a flat position to flat again. A fill that flips a
/// position from long to short closes one trade and opens the next.
#[derive(Debug, Clone, Copy, PartialEq)]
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
pub enum Event {
    /// Equity fell below the maintenance margin. Every position was sent a
    /// market order to close it on its next bar, and every open order was
    /// cancelled.
    MarginCall {
        /// Slot of the check.
        timestamp: i64,
        /// `true` if it hit during the bar: positions with a bar on this
        /// slot were closed at once, at the bar's worst price for them
        /// (low for longs, high for shorts). `false` if it hit at the close:
        /// they close at the next open.
        intrabar: bool,
        /// Equity at that close.
        equity: f64,
        /// Maintenance requirement at that close.
        requirement: f64,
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
pub struct DataWarning {
    /// Ticker of the bar.
    pub ticker: Ticker,
    /// Slot of the bar.
    pub timestamp: i64,
    /// Why it was dropped.
    pub issue: DataIssue,
}

/// Everything a run produced.
#[derive(Debug, Clone, Default, PartialEq)]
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
