//! What each ticker is: shares, a future (feature `futures`) or a perpetual
//! swap (feature `crypto`). Set with
//! [`Config::with_instrument`](crate::backtest::Config::with_instrument).
//!
//! # Cash and margin
//!
//! Buying [`Instrument::Spot`] pays the price in cash, and short selling
//! needs a margin account ([`Config::with_margin`](crate::backtest::Config::with_margin)).
//!
//! Derivatives (futures and perpetuals) never pay their notional: cash only
//! moves by realized profit and loss, fees and funding, and each position
//! needs margin. Their margin is set by the instrument, with or without a
//! margin account. Every position that is not isolated shares one pool
//! (cross margin): the cash, the derivatives' unrealized P&L and, in a
//! margin account, the shares, against the sum of every position's
//! requirement.

use crate::backtest::config::Margin;
#[cfg(feature = "crypto")]
use crate::portfolio::Position;

/// Kind of a ticker.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Instrument {
    /// Shares, ETFs, spot currencies or spot crypto: the default.
    #[default]
    Spot,
    /// A futures contract (feature `futures`).
    #[cfg(feature = "futures")]
    Future(Future),
    /// A perpetual swap (feature `crypto`).
    #[cfg(feature = "crypto")]
    Perpetual(Perpetual),
}

/// Margin of one futures position, per contract or as a fraction of the
/// notional (`quantity * price * multiplier`).
#[cfg(feature = "futures")]
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MarginRate {
    /// Fixed amount per contract, in the instrument's currency, like the
    /// exchange's published margins (e.g. `12_000.0` for one E-mini S&P).
    PerContract(f64),
    /// Fraction of the notional, e.g. `0.05` for 5%.
    Fraction(f64),
}

#[cfg(feature = "futures")]
impl MarginRate {
    /// Requirement for `contracts` (absolute) of notional `notional` (base
    /// currency), with `fx` the instrument currency's rate.
    fn amount(self, contracts: f64, notional: f64, fx: f64) -> f64 {
        match self {
            MarginRate::PerContract(a) => a * contracts * fx,
            MarginRate::Fraction(f) => f * notional,
        }
    }

    fn is_valid(self) -> bool {
        match self {
            MarginRate::PerContract(a) => a.is_finite() && a >= 0.0,
            MarginRate::Fraction(f) => f.is_finite() && (0.0..=1.0).contains(&f),
        }
    }
}

/// A futures contract, traded as a continuous series (rolled by the data
/// source, as Yahoo's `ES=F`): there is no expiry.
///
/// Prices are per unit of the underlying; one contract is `multiplier`
/// units, so its P&L is `quantity * price change * multiplier`. Accounts
/// with futures are cross margined and losses are not capped: equity can
/// go negative after a gap.
#[cfg(feature = "futures")]
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Future {
    /// Units of the underlying per contract, e.g. 50 for the E-mini S&P 500.
    pub multiplier: f64,
    /// Margin to open or add to a position.
    pub initial: MarginRate,
    /// Margin below which the account is liquidated.
    pub maintenance: MarginRate,
}

#[cfg(feature = "futures")]
impl Future {
    /// A contract of `multiplier` units with the given margins.
    ///
    /// # Panics
    ///
    /// Panics if `multiplier` is not positive, a margin is negative (or a
    /// fraction above 1), or `maintenance` is a different kind than
    /// `initial`, or above it.
    pub fn new(multiplier: f64, initial: MarginRate, maintenance: MarginRate) -> Self {
        assert!(
            multiplier.is_finite() && multiplier > 0.0,
            "future multiplier must be positive"
        );
        assert!(
            initial.is_valid() && maintenance.is_valid(),
            "future margins must be >= 0 (fractions at most 1)"
        );
        let ordered = match (initial, maintenance) {
            (MarginRate::PerContract(i), MarginRate::PerContract(m))
            | (MarginRate::Fraction(i), MarginRate::Fraction(m)) => m <= i,
            _ => false,
        };
        assert!(
            ordered,
            "future maintenance must be the same kind as initial, and not above it"
        );
        Self {
            multiplier,
            initial,
            maintenance,
        }
    }
}

/// Cross or isolated margin of a perpetual position.
#[cfg(feature = "crypto")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MarginMode {
    /// The position shares the account's margin pool.
    #[default]
    Cross,
    /// The position has its own margin (`notional / leverage` at entry):
    /// it is liquidated alone and can lose at most that margin.
    Isolated,
}

/// One maintenance tier of a perpetual, like an exchange's leverage
/// brackets. The tier is chosen by the position's notional (base currency).
#[cfg(feature = "crypto")]
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Tier {
    /// Largest notional of this tier (inclusive).
    pub max_notional: f64,
    /// Maintenance margin as a fraction of the notional.
    pub maintenance_rate: f64,
    /// Subtracted from `notional * maintenance_rate`, so the requirement is
    /// continuous across tiers (Binance's "maintenance amount").
    pub maintenance_amount: f64,
    /// Highest leverage allowed in this tier.
    pub max_leverage: f64,
}

/// A perpetual swap: a future without expiry, kept close to the spot price
/// by funding payments.
///
/// - Initial margin: `notional / leverage`, with the leverage capped by the
///   position's tier.
/// - Maintenance: from the tiers.
/// - Funding: every `funding_interval` seconds, longs pay shorts
///   `notional * rate` (negative rates pay the other way). The rate is
///   `funding_rate`, or the series given with `Engine::add_funding`.
/// - Losses stop at the margin: the isolated margin of an isolated
///   position, the account's equity in cross margin. A liquidation that
///   fills past that point (a gap) is covered by the exchange's insurance
///   fund ([`Event::InsuranceFund`](crate::result::Event::InsuranceFund)).
#[cfg(feature = "crypto")]
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Perpetual {
    /// Leverage of new positions.
    pub leverage: f64,
    /// Cross or isolated.
    pub mode: MarginMode,
    /// Maintenance tiers, by increasing `max_notional`. The last tier
    /// covers any larger notional.
    pub tiers: Vec<Tier>,
    /// Units of the underlying per contract (1 for most USDT-margined
    /// perpetuals, whose quantity is in coins).
    pub contract_size: f64,
    /// Funding rate per interval when no series is given (e.g. `0.0001`).
    pub funding_rate: f64,
    /// Seconds between funding payments, on the UTC grid (8 hours by default).
    pub funding_interval: i64,
}

#[cfg(feature = "crypto")]
impl Perpetual {
    /// Cross-margined perpetual at `leverage`, one tier with 0.5%
    /// maintenance and a maximum leverage of 125, no funding, payments
    /// every 8 hours.
    ///
    /// # Panics
    ///
    /// Panics if `leverage` is not at least 1.
    pub fn new(leverage: f64) -> Self {
        assert!(
            leverage.is_finite() && leverage >= 1.0,
            "perpetual leverage must be >= 1"
        );
        Self {
            leverage,
            mode: MarginMode::Cross,
            tiers: vec![Tier {
                max_notional: f64::INFINITY,
                maintenance_rate: 0.005,
                maintenance_amount: 0.0,
                max_leverage: 125.0,
            }],
            contract_size: 1.0,
            funding_rate: 0.0,
            funding_interval: 8 * 3_600,
        }
    }

    /// Uses isolated margin.
    pub fn isolated(mut self) -> Self {
        self.mode = MarginMode::Isolated;
        self
    }

    /// Sets the maintenance tiers.
    ///
    /// # Panics
    ///
    /// Panics if `tiers` is empty, not sorted by `max_notional`, or has a
    /// rate outside `[0, 1)`, a negative amount or a leverage below 1.
    pub fn with_tiers(mut self, tiers: Vec<Tier>) -> Self {
        assert!(!tiers.is_empty(), "perpetual needs at least one tier");
        assert!(
            tiers
                .windows(2)
                .all(|w| w[0].max_notional < w[1].max_notional),
            "tiers must be sorted by max_notional"
        );
        assert!(
            tiers
                .iter()
                .all(|t| (0.0..1.0).contains(&t.maintenance_rate)
                    && t.maintenance_amount >= 0.0
                    && t.max_leverage >= 1.0),
            "tier rates must be in [0, 1), amounts >= 0, leverage >= 1"
        );
        self.tiers = tiers;
        self
    }

    /// Sets the units of the underlying per contract.
    ///
    /// # Panics
    ///
    /// Panics if `size` is not positive.
    pub fn with_contract_size(mut self, size: f64) -> Self {
        assert!(
            size.is_finite() && size > 0.0,
            "contract size must be positive"
        );
        self.contract_size = size;
        self
    }

    /// Sets a constant funding `rate`, paid every `interval_secs` seconds.
    ///
    /// # Panics
    ///
    /// Panics if `rate` is not finite or `interval_secs` is not positive.
    pub fn with_funding(mut self, rate: f64, interval_secs: i64) -> Self {
        assert!(rate.is_finite(), "funding rate must be finite");
        assert!(interval_secs > 0, "funding interval must be positive");
        self.funding_rate = rate;
        self.funding_interval = interval_secs;
        self
    }

    /// Tier of a position of `notional` (base currency).
    fn tier(&self, notional: f64) -> &Tier {
        self.tiers
            .iter()
            .find(|t| notional <= t.max_notional)
            .unwrap_or_else(|| &self.tiers[self.tiers.len() - 1])
    }

    /// Initial margin of a position of `notional`.
    pub(crate) fn initial(&self, notional: f64) -> f64 {
        notional / self.leverage.min(self.tier(notional).max_leverage)
    }

    /// Maintenance margin of a position of `notional`.
    pub(crate) fn maintenance(&self, notional: f64) -> f64 {
        let t = self.tier(notional);
        (notional * t.maintenance_rate - t.maintenance_amount).max(0.0)
    }
}

/// Margin requirements of one position, in the base currency.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct Requirement {
    /// To open or add.
    pub initial: f64,
    /// To keep.
    pub maintenance: f64,
}

impl Instrument {
    /// Units of the underlying per unit of quantity.
    pub(crate) fn multiplier(&self) -> f64 {
        match self {
            Instrument::Spot => 1.0,
            #[cfg(feature = "futures")]
            Instrument::Future(f) => f.multiplier,
            #[cfg(feature = "crypto")]
            Instrument::Perpetual(p) => p.contract_size,
        }
    }

    /// Whether cash only moves by realized P&L (no notional paid).
    pub(crate) fn is_derivative(&self) -> bool {
        !matches!(self, Instrument::Spot)
    }

    /// Initial margin per unit of notional posted to an isolated position,
    /// `None` when the position is cross margined.
    pub(crate) fn isolated_rate(&self, _notional: f64) -> Option<f64> {
        match self {
            #[cfg(feature = "crypto")]
            Instrument::Perpetual(p) if p.mode == MarginMode::Isolated => {
                let n = _notional.max(f64::MIN_POSITIVE);
                Some(p.initial(n) / n)
            }
            _ => None,
        }
    }

    /// Whether the exchange caps losses at the margin (bankruptcy price).
    pub(crate) fn caps_loss(&self) -> bool {
        match self {
            #[cfg(feature = "crypto")]
            Instrument::Perpetual(_) => true,
            _ => false,
        }
    }

    /// Requirements of a position of `quantity` (absolute) and `notional`
    /// (base currency, absolute) at exchange rate `fx`. `None` when the
    /// position is no collateral and needs no margin: shares in a cash
    /// account, paid in full.
    pub(crate) fn requirement(
        &self,
        margin: Option<Margin>,
        _quantity: f64,
        notional: f64,
        _fx: f64,
    ) -> Option<Requirement> {
        match self {
            Instrument::Spot => margin.map(|m| Requirement {
                initial: m.initial * notional,
                maintenance: m.maintenance * notional,
            }),
            #[cfg(feature = "futures")]
            Instrument::Future(f) => Some(Requirement {
                initial: f.initial.amount(_quantity, notional, _fx),
                maintenance: f.maintenance.amount(_quantity, notional, _fx),
            }),
            #[cfg(feature = "crypto")]
            Instrument::Perpetual(p) => Some(Requirement {
                initial: p.initial(notional),
                maintenance: p.maintenance(notional),
            }),
        }
    }

    /// Funding rate per interval and the interval, for perpetuals.
    #[cfg(feature = "crypto")]
    pub(crate) fn funding(&self) -> Option<(f64, i64)> {
        match self {
            Instrument::Perpetual(p) => Some((p.funding_rate, p.funding_interval)),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }
}

/// Funding paid by a position (positive: paid, negative: received).
#[cfg(feature = "crypto")]
pub(crate) fn funding_payment(pos: &Position, rate: f64) -> f64 {
    pos.notional() * rate
}

#[cfg(test)]
mod tests {
    #[cfg(any(feature = "crypto", feature = "futures"))]
    use super::*;

    #[cfg(feature = "crypto")]
    #[test]
    fn perpetual_tiers() {
        let p = Perpetual::new(20.0).with_tiers(vec![
            Tier {
                max_notional: 50_000.0,
                maintenance_rate: 0.004,
                maintenance_amount: 0.0,
                max_leverage: 125.0,
            },
            Tier {
                max_notional: 250_000.0,
                maintenance_rate: 0.005,
                maintenance_amount: 50.0,
                max_leverage: 10.0,
            },
        ]);
        assert!((p.maintenance(10_000.0) - 40.0).abs() < 1e-9);
        // Continuous at the boundary: 50k * 0.5% - 50 = 200 = 50k * 0.4%.
        assert!((p.maintenance(50_001.0) - (250.005 - 50.0)).abs() < 1e-9);
        // Leverage 20, capped at 10 in the second tier.
        assert!((p.initial(10_000.0) - 500.0).abs() < 1e-9);
        assert!((p.initial(100_000.0) - 10_000.0).abs() < 1e-9);
        // Past the last tier: the last tier applies.
        assert!((p.maintenance(1e6) - (5_000.0 - 50.0)).abs() < 1e-9);
    }

    #[cfg(feature = "futures")]
    #[test]
    fn future_margins() {
        let f = Instrument::Future(Future::new(
            50.0,
            MarginRate::PerContract(12_000.0),
            MarginRate::PerContract(11_000.0),
        ));
        let r = f.requirement(None, 2.0, 500_000.0, 1.0).unwrap();
        assert_eq!((r.initial, r.maintenance), (24_000.0, 22_000.0));
        assert_eq!(f.multiplier(), 50.0);
    }

    #[cfg(feature = "futures")]
    #[test]
    #[should_panic]
    fn future_maintenance_above_initial_panics() {
        Future::new(50.0, MarginRate::Fraction(0.05), MarginRate::Fraction(0.06));
    }
}
