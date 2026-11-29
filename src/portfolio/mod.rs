//! Cash and positions.

use crate::backtest::config::TickerId;
use crate::backtest::order::Side;

/// Quantities below this are treated as zero, to absorb float rounding.
pub(crate) const DUST: f64 = 1e-9;

/// Holding in one ticker. Quantity is negative for a short position.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Position {
    quantity: f64,
    avg_price: f64,
    last_price: Option<f64>,
    last_update: Option<i64>,
    fx: f64,
}

/// Returned for an unknown ticker.
const FLAT: Position = Position {
    quantity: 0.0,
    avg_price: 0.0,
    last_price: None,
    last_update: None,
    fx: 1.0,
};

impl Position {
    /// Shares held: positive long, negative short, 0 flat.
    pub fn quantity(&self) -> f64 {
        self.quantity
    }

    /// Whether the position is short.
    pub fn is_short(&self) -> bool {
        self.quantity < 0.0
    }

    /// Average entry price of the open position, in the instrument's
    /// currency, fees excluded. `None` when flat.
    pub fn avg_price(&self) -> Option<f64> {
        (self.quantity != 0.0).then_some(self.avg_price)
    }

    /// Last close seen while the position was open (or its opening fill
    /// price), used to value it. Not updated while flat: read the ticker's
    /// bars for its current price.
    pub fn last_price(&self) -> Option<f64> {
        self.last_price
    }

    /// Slot of [`last_price`](Self::last_price). Older than the current
    /// slot when the ticker had no bar since (holiday, halt, delisting).
    pub fn last_update(&self) -> Option<i64> {
        self.last_update
    }

    /// Exchange rate used to value the position (1 in the base currency).
    pub fn fx(&self) -> f64 {
        self.fx
    }

    /// `quantity * last_price * fx` in the base currency: negative for a
    /// short (it is owed).
    pub fn market_value(&self) -> f64 {
        if self.quantity == 0.0 {
            return 0.0;
        }
        self.quantity * self.last_price.unwrap_or(self.avg_price) * self.fx
    }

    /// `|market_value|`.
    pub fn exposure(&self) -> f64 {
        self.market_value().abs()
    }
}

/// Cash (in the base currency) and one position per ticker.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Portfolio {
    cash: f64,
    positions: Vec<Position>,
}

impl Portfolio {
    pub(crate) fn new(cash: f64, tickers: usize) -> Self {
        Self {
            cash,
            positions: vec![FLAT; tickers],
        }
    }

    /// Cash in the base currency. Negative when borrowing on margin.
    pub fn cash(&self) -> f64 {
        self.cash
    }

    /// Position in `ticker`. Flat if the ticker is unknown.
    pub fn position(&self, ticker: TickerId) -> &Position {
        self.positions.get(ticker.0).unwrap_or(&FLAT)
    }

    /// Whether `ticker` has a long or short position.
    pub fn holds(&self, ticker: TickerId) -> bool {
        self.position(ticker).quantity != 0.0
    }

    /// Number of open positions.
    pub fn open_positions(&self) -> usize {
        self.positions.iter().filter(|p| p.quantity != 0.0).count()
    }

    /// Positions, indexed by [`TickerId::index`].
    pub fn positions(&self) -> &[Position] {
        &self.positions
    }

    /// Cash plus every position at its last price.
    pub fn equity(&self) -> f64 {
        self.cash
            + self
                .positions
                .iter()
                .map(Position::market_value)
                .sum::<f64>()
    }

    /// [`equity`](Self::equity) and [`gross_exposure`](Self::gross_exposure)
    /// in one pass.
    pub fn totals(&self) -> (f64, f64) {
        let (mut value, mut gross) = (0.0, 0.0);
        for p in self.positions.iter().filter(|p| p.quantity != 0.0) {
            let v = p.market_value();
            value += v;
            gross += v.abs();
        }
        (self.cash + value, gross)
    }

    /// Sum of every position's [`exposure`](Position::exposure).
    pub fn gross_exposure(&self) -> f64 {
        self.positions.iter().map(Position::exposure).sum()
    }

    /// Gross exposure after a trade of `delta` shares (signed) at `price`
    /// and `fx`, with that ticker valued at the trade price.
    pub(crate) fn gross_after(&self, ticker: TickerId, delta: f64, price: f64, fx: f64) -> f64 {
        let current = self.position(ticker);
        self.gross_exposure() - current.exposure() + ((current.quantity + delta) * price * fx).abs()
    }

    /// Equity after a trade, with that ticker valued at the trade price.
    pub(crate) fn equity_after(
        &self,
        ticker: TickerId,
        delta: f64,
        price: f64,
        fx: f64,
        fee: f64,
    ) -> f64 {
        let current = self.position(ticker);
        let cash = self.cash - delta * price * fx - fee;
        cash + self.equity() - self.cash - current.market_value()
            + (current.quantity + delta) * price * fx
    }

    /// Records a trade. The caller has checked cash, margin and position.
    pub(crate) fn apply_fill(
        &mut self,
        ticker: TickerId,
        side: Side,
        quantity: f64,
        price: f64,
        fx: f64,
        fee: f64,
    ) {
        let Some(pos) = self.positions.get_mut(ticker.0) else {
            return;
        };
        let delta = match side {
            Side::Buy => quantity,
            Side::Sell => -quantity,
        };
        self.cash -= delta * price * fx + fee;
        let before = pos.quantity;
        let after = before + delta;
        if before == 0.0 || before.signum() == delta.signum() {
            // Opening or adding: average the entry price.
            pos.avg_price = (pos.avg_price * before.abs() + price * quantity) / after.abs();
        } else if after.abs() < DUST {
            pos.avg_price = 0.0;
        } else if after.signum() != before.signum() {
            // Flipped: the rest opened at this price.
            pos.avg_price = price;
        }
        pos.quantity = if after.abs() < DUST { 0.0 } else { after };
        pos.fx = fx;
        if before == 0.0 {
            // A new position is valued from its fill price until its next close.
            pos.last_price = Some(price);
        }
    }

    /// Whether `cost` can be paid in cash.
    pub(crate) fn can_pay(&self, cost: f64) -> bool {
        cost <= self.cash + DUST
    }

    /// Takes `amount` (base currency) from cash: interest, borrow fees.
    pub(crate) fn charge(&mut self, amount: f64) {
        self.cash -= amount;
    }

    /// Updates the price used to value `ticker`.
    pub(crate) fn mark(&mut self, ticker: TickerId, price: f64, timestamp: i64) {
        if let Some(pos) = self.positions.get_mut(ticker.0) {
            pos.last_price = Some(price);
            pos.last_update = Some(timestamp);
        }
    }

    /// Applies a split: `ratio` new shares per old share.
    pub(crate) fn split(&mut self, ticker: TickerId, ratio: f64) {
        if let Some(pos) = self.positions.get_mut(ticker.0) {
            pos.quantity *= ratio;
            pos.avg_price /= ratio;
            pos.last_price = pos.last_price.map(|p| p / ratio);
        }
    }

    /// Updates the exchange rate used to value `ticker`.
    pub(crate) fn mark_fx(&mut self, ticker: TickerId, fx: f64) {
        if let Some(pos) = self.positions.get_mut(ticker.0) {
            pos.fx = fx;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: TickerId = TickerId(0);

    #[test]
    fn long_round_trip() {
        let mut p = Portfolio::new(1_000.0, 1);
        p.apply_fill(T, Side::Buy, 10.0, 10.0, 1.0, 1.0);
        p.apply_fill(T, Side::Buy, 10.0, 20.0, 1.0, 1.0);
        assert_eq!(p.position(T).avg_price(), Some(15.0));
        assert_eq!(p.cash(), 1_000.0 - 300.0 - 2.0);
        p.apply_fill(T, Side::Sell, 20.0, 30.0, 1.0, 0.0);
        assert!(!p.holds(T));
        assert_eq!(p.cash(), 1_000.0 - 302.0 + 600.0);
    }

    #[test]
    fn short_and_flip() {
        let mut p = Portfolio::new(1_000.0, 1);
        p.apply_fill(T, Side::Sell, 10.0, 50.0, 1.0, 0.0);
        assert!(p.position(T).is_short());
        assert_eq!(p.cash(), 1_500.0);
        p.mark(T, 40.0, 0);
        // Short gained 10 per share.
        assert_eq!(p.equity(), 1_000.0 + 100.0);
        // Buy 15: covers 10, opens 5 long at 40.
        p.apply_fill(T, Side::Buy, 15.0, 40.0, 1.0, 0.0);
        assert_eq!(p.position(T).quantity(), 5.0);
        assert_eq!(p.position(T).avg_price(), Some(40.0));
    }

    #[test]
    fn foreign_position_is_valued_in_base() {
        let mut p = Portfolio::new(1_000.0, 1);
        p.apply_fill(T, Side::Buy, 10.0, 10.0, 1.1, 0.0);
        assert!((p.cash() - 890.0).abs() < 1e-9);
        p.mark(T, 10.0, 0);
        p.mark_fx(T, 1.2);
        assert!((p.equity() - 1_010.0).abs() < 1e-9);
    }
}
