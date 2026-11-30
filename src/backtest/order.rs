//! Orders, and what happened to them.
//!
//! # Fill model
//!
//! An order submitted on a bar never fills on that bar: rules decide after
//! the bar closed, so the earliest fill is the next bar of the order's
//! ticker. Without a volume limit, fills are for the whole quantity. With
//! [`Config::with_volume_limit`](crate::backtest::Config::with_volume_limit),
//! each bar fills at most that fraction of its volume, and the rest waits
//! (see [`TimeInForce`]).
//!
//! On each bar, prices are checked against `open` first (a gap through the
//! order's price fills at `open`), then against the bar's range:
//!
//! | Kind | Buy fills when | Sell fills when | Price |
//! |---|---|---|---|
//! | `Market` | always | always | `open` |
//! | `Limit` | `low <= price` | `high >= price` | `open` if it is better, else `price` |
//! | `Stop` | `high >= trigger` | `low <= trigger` | `open` if past the trigger, else `trigger` |
//!
//! Slippage (see [`Config::with_slippage`](crate::backtest::Config::with_slippage)
//! and [`Config::with_slippage_pips`](crate::backtest::Config::with_slippage_pips))
//! applies to market and stop fills. When several orders fill on the same
//! slot, sells run before buys, so a sale frees cash for a buy. Within each
//! side, orders run in submission order.

use crate::backtest::config::TickerId;

/// Identifies an order inside one backtest run, in submission order.
pub type OrderId = u64;

/// Direction of an order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Side {
    /// Buy.
    Buy,
    /// Sell. Selling more than is held opens a short position, which needs
    /// a margin account ([`Config::with_margin`](crate::backtest::Config::with_margin)).
    Sell,
}

/// How an order's price is set.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum OrderKind {
    /// Fills at the next bar's open.
    Market,
    /// Fills at `price` or better.
    Limit {
        /// Worst accepted price.
        price: f64,
    },
    /// Becomes a market order once price reaches `trigger`.
    Stop {
        /// Price that triggers the order.
        trigger: f64,
    },
    /// Becomes a limit order at `price` once price reaches `trigger`.
    /// If the trigger bar cannot fill at `price` or better, the order waits
    /// as a limit order.
    StopLimit {
        /// Price that triggers the order.
        trigger: f64,
        /// Worst accepted price once triggered.
        price: f64,
    },
    /// Stop that follows the best price since submission: for a sell, the
    /// stop sits `offset` below the highest high; for a buy, above the
    /// lowest low. It starts from the close of the bar it was submitted on.
    ///
    /// Each bar checks the stop before moving it with that bar's extreme,
    /// so a bar that makes a new high and then drops is not assumed to have
    /// happened in the favourable order.
    TrailingStop {
        /// Distance from the best price.
        offset: Trail,
    },
    /// Trailing stop that becomes a limit order `limit_offset` past the
    /// stop price once triggered (below it for a sell, above for a buy).
    TrailingStopLimit {
        /// Distance from the best price.
        offset: Trail,
        /// Distance from the stop price to the limit price.
        limit_offset: f64,
    },
}

/// Distance used by trailing orders.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Trail {
    /// Fixed distance in price units.
    Amount(f64),
    /// Percentage of the best price seen, e.g. `0.05` means 5%.
    Percent(f64),
}

/// How long an order stays open.
///
/// Partial fills only happen with a volume limit. Without one, `IOC`
/// behaves like `FOK`, and `AON` like `GTC`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TimeInForce {
    /// Expires at the end of the UTC day of its first chance to fill.
    /// With daily bars, that is one bar.
    Day,
    /// (good-till-cancelled): stays open until filled or cancelled.
    #[default]
    GTC,
    /// (good-till-date): expires once a bar starts at or after this
    /// UTC timestamp (seconds).
    GTD(i64),
    /// (immediate-or-cancel): fills what it can on its first chance; the
    /// rest is cancelled.
    IOC,
    /// (fill-or-kill): fills in full on its first chance, or is cancelled.
    FOK,
    /// (all-or-none): waits until one bar can fill it in full.
    AON,
}

/// An entry order with optional exit orders attached.
///
/// Once the entry is done (filled, or partly filled and then expired or
/// cancelled), the exits are placed for the quantity filled, on the
/// opposite side, good-till-cancelled. When one exit fills, the other is
/// cancelled. If both could fill on the same bar, the stop loss wins: the
/// bar's path is unknown, so the worse outcome is assumed.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Bracket {
    /// Entry order.
    pub entry: Order,
    /// Exit at a profit, usually a `Limit`.
    pub take_profit: Option<OrderKind>,
    /// Exit at a loss, usually a `Stop` or `TrailingStop`.
    pub stop_loss: Option<OrderKind>,
}

/// An order to trade one ticker.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Order {
    /// Ticker to trade.
    pub ticker: TickerId,
    /// Buy or sell.
    pub side: Side,
    /// How the price is set.
    pub kind: OrderKind,
    /// How long the order stays open.
    pub time_in_force: TimeInForce,
    /// Number of shares. Fractional quantities are allowed.
    pub quantity: f64,
}

impl Order {
    /// Good-till-cancelled order.
    pub fn new(ticker: TickerId, side: Side, kind: OrderKind, quantity: f64) -> Self {
        Self {
            ticker,
            side,
            kind,
            time_in_force: TimeInForce::default(),
            quantity,
        }
    }

    /// Market order.
    pub fn market(ticker: TickerId, side: Side, quantity: f64) -> Self {
        Self::new(ticker, side, OrderKind::Market, quantity)
    }

    /// Sets how long the order stays open.
    pub fn with_time_in_force(mut self, time_in_force: TimeInForce) -> Self {
        self.time_in_force = time_in_force;
        self
    }

    /// Quantity is positive, prices are positive, offsets are not negative,
    /// and every number is finite.
    pub(crate) fn is_valid(&self) -> bool {
        let price = |p: f64| p.is_finite() && p > 0.0;
        let offset = |o: f64| o.is_finite() && o >= 0.0;
        let trail = |t: Trail| match t {
            Trail::Amount(a) => offset(a),
            Trail::Percent(p) => offset(p) && p < 1.0,
        };
        let kind = match self.kind {
            OrderKind::Market => true,
            OrderKind::Limit { price: p } => price(p),
            OrderKind::Stop { trigger } => price(trigger),
            OrderKind::StopLimit { trigger, price: p } => price(trigger) && price(p),
            OrderKind::TrailingStop { offset: t } => trail(t),
            OrderKind::TrailingStopLimit {
                offset: t,
                limit_offset,
            } => trail(t) && offset(limit_offset),
        };
        kind && price(self.quantity)
    }
}

/// Changes to an open order. `None` fields stay as they are.
///
/// A new `kind` restarts the order's trigger and trailing state. A new
/// `quantity` must stay above what already filled.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Modify {
    /// New price rule.
    pub kind: Option<OrderKind>,
    /// New total quantity.
    pub quantity: Option<f64>,
    /// New time in force.
    pub time_in_force: Option<TimeInForce>,
}

/// An order waiting in the book, as rules see it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OpenOrder {
    /// Id, for [`Ctx::cancel`](crate::backtest::Ctx::cancel) and
    /// [`Ctx::modify`](crate::backtest::Ctx::modify).
    pub id: OrderId,
    /// The order.
    pub order: Order,
    /// Quantity already filled.
    pub filled: f64,
}

/// A trade that happened.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Fill {
    /// Order that filled.
    pub order_id: OrderId,
    /// Ticker traded.
    pub ticker: TickerId,
    /// Buy or sell.
    pub side: Side,
    /// Shares traded.
    pub quantity: f64,
    /// Price per share in the instrument's currency, slippage included.
    pub price: f64,
    /// Price of one unit of the instrument's currency in the base currency
    /// (1 for base-currency instruments).
    pub fx: f64,
    /// Fee paid, in the base currency, FX fee included.
    pub fee: f64,
    /// Slot of the bar it filled on.
    pub timestamp: i64,
}

/// An order that left the book without filling.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Unfilled {
    /// The order.
    pub order_id: OrderId,
    /// What it would have traded.
    pub order: Order,
    /// Quantity filled before it left.
    pub filled: f64,
    /// Slot at which it left the book.
    pub timestamp: i64,
    /// Why it left.
    pub reason: UnfilledReason,
}

/// Why an order left the book without filling completely.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum UnfilledReason {
    /// Bad quantity, price or offset, unknown ticker, or a reference ticker.
    /// Never entered the book.
    Invalid,
    /// Not enough cash for the price, quantity and fee (cash account).
    InsufficientFunds,
    /// Not enough equity for the initial margin (margin account).
    InsufficientMargin,
    /// Selling more than is held, in a cash account.
    InsufficientPosition,
    /// No exchange rate yet for the instrument's currency.
    NoFxRate,
    /// Its time in force ran out.
    Expired,
    /// A rule cancelled it.
    Cancelled,
    /// The other exit of its bracket filled.
    BracketSibling,
    /// Cancelled by a margin call.
    MarginCall,
    /// Its ticker was delisted.
    Delisted,
    /// An entry beyond [`Config::with_max_positions`](crate::backtest::Config::with_max_positions).
    /// Never entered the book.
    MaxPositions,
}
