//! Margin pools, and when they run out along a price path.
//!
//! A position is in the cross pool when it is collateral (shares in a
//! margin account, or a derivative) and not isolated. The pool's equity is
//! the cash plus those positions' [`market_value`](Position::market_value);
//! its requirement is the sum of theirs. An isolated position is a pool of
//! its own: its isolated margin plus its unrealized P&L, against its
//! maintenance.

use crate::backtest::config::Config;
use crate::backtest::instrument::Requirement;
use crate::portfolio::{Portfolio, Position, Terms};

/// Equity and requirements of a pool, base currency.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct Totals {
    pub equity: f64,
    pub initial: f64,
    pub maintenance: f64,
}

impl Totals {
    /// Equity above maintenance: the pool is liquidated below 0.
    pub fn surplus(&self) -> f64 {
        self.equity - self.maintenance
    }

    pub fn add(&mut self, other: Totals) {
        self.equity += other.equity;
        self.initial += other.initial;
        self.maintenance += other.maintenance;
    }

    fn sub(&mut self, other: Totals) {
        self.equity -= other.equity;
        self.initial -= other.initial;
        self.maintenance -= other.maintenance;
    }
}

/// How fills of ticker `k` move cash, for a trade of `notional`.
pub(crate) fn terms(cfg: &Config, k: usize, notional: f64) -> Terms {
    let inst = &cfg.instrument[k];
    Terms {
        multiplier: inst.multiplier(),
        derivative: inst.is_derivative(),
        isolated_rate: inst.isolated_rate(notional),
    }
}

/// Requirements of position `k`, valued at its last price. `None` when it
/// is no collateral.
fn requirement(cfg: &Config, k: usize, pos: &Position) -> Option<Requirement> {
    cfg.instrument[k].requirement(cfg.margin, pos.quantity().abs(), pos.exposure(), pos.fx())
}

/// Whether ticker `k`'s positions are isolated.
pub(crate) fn is_isolated(cfg: &Config, k: usize) -> bool {
    cfg.instrument[k].isolated_rate(1.0).is_some()
}

/// What position `k` adds to the cross pool (zero when it is not in it).
pub(crate) fn cross_part(cfg: &Config, k: usize, pos: &Position) -> Totals {
    if pos.quantity() == 0.0 || is_isolated(cfg, k) {
        return Totals::default();
    }
    match requirement(cfg, k, pos) {
        Some(r) => Totals {
            equity: pos.market_value(),
            initial: r.initial,
            maintenance: r.maintenance,
        },
        None => Totals::default(),
    }
}

/// The pool of an isolated position.
pub(crate) fn isolated_pool(cfg: &Config, k: usize, pos: &Position) -> Totals {
    let r = requirement(cfg, k, pos).unwrap_or_default();
    Totals {
        equity: pos.market_value(),
        initial: r.initial,
        maintenance: r.maintenance,
    }
}

/// The cross pool of a portfolio.
pub(crate) fn cross(cfg: &Config, portfolio: &Portfolio) -> Totals {
    let mut t = Totals {
        equity: portfolio.cash(),
        ..Totals::default()
    };
    for (k, pos) in portfolio.positions().iter().enumerate() {
        t.add(cross_part(cfg, k, pos));
    }
    t
}

/// The cross pool with position `k` and the cash replaced.
pub(crate) fn cross_with(
    cfg: &Config,
    portfolio: &Portfolio,
    before: Totals,
    k: usize,
    pos: &Position,
    cash: f64,
) -> Totals {
    let mut t = before;
    t.sub(cross_part(
        cfg,
        k,
        portfolio.position(crate::backtest::config::TickerId(k)),
    ));
    t.add(cross_part(cfg, k, pos));
    t.equity += cash - portfolio.cash();
    t
}

/// Whether any ticker can be liquidated: a margin account, or derivatives.
pub(crate) fn has_margin(cfg: &Config) -> bool {
    cfg.margin.is_some() || cfg.instrument.iter().any(|i| i.is_derivative())
}

/// Smallest `s` in `[0, 1]` where `surplus(s) < 0`, for a surplus that
/// decreases along the path. `None` if it stays at or above 0.
pub(crate) fn first_breach(surplus: impl Fn(f64) -> f64) -> Option<f64> {
    if surplus(0.0) < 0.0 {
        return Some(0.0);
    }
    if surplus(1.0) >= 0.0 {
        return None;
    }
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..64 {
        let mid = (lo + hi) / 2.0;
        if surplus(mid) < 0.0 {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    Some(hi)
}

/// Price of ticker `k` at which its pool reaches maintenance, every other
/// price staying at its last value. `None` when flat, not on margin, or
/// never liquidated (a long whose pool survives a price of 0).
pub(crate) fn liquidation_price(cfg: &Config, portfolio: &Portfolio, k: usize) -> Option<f64> {
    let pos = *portfolio.positions().get(k)?;
    let q = pos.quantity();
    if q == 0.0 || requirement(cfg, k, &pos).is_none() {
        return None;
    }
    let mark = pos.last_price().or(pos.avg_price())?;
    let surplus = |price: f64| -> f64 {
        let moved = pos.at(price);
        if is_isolated(cfg, k) {
            isolated_pool(cfg, k, &moved).surplus()
        } else {
            let mut t = cross(cfg, portfolio);
            t.sub(cross_part(cfg, k, &pos));
            t.add(cross_part(cfg, k, &moved));
            t.surplus()
        }
    };
    if surplus(mark) < 0.0 {
        return Some(mark);
    }
    // Bracket the root: below the mark for a long, above for a short.
    let (mut safe, mut gone) = if q > 0.0 {
        if surplus(0.0) >= 0.0 {
            return None;
        }
        (mark, 0.0)
    } else {
        let mut hi = mark * 2.0;
        let mut tries = 0;
        while surplus(hi) >= 0.0 {
            hi *= 2.0;
            tries += 1;
            if tries > 200 {
                return None;
            }
        }
        (mark, hi)
    };
    for _ in 0..100 {
        let mid = (safe + gone) / 2.0;
        if surplus(mid) < 0.0 {
            gone = mid;
        } else {
            safe = mid;
        }
    }
    Some((safe + gone) / 2.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backtest::config::{DateRange, Fee, FeeKind, Margin, TickerId};
    use crate::backtest::order::Side;
    use crate::data::Interval;
    use time::OffsetDateTime;

    fn config() -> Config {
        let t = |s| OffsetDateTime::from_unix_timestamp(s).unwrap();
        Config::new(
            vec!["A", "B"],
            Fee(FeeKind::Constant(0.0)),
            DateRange::new(t(0), t(1_000_000)).unwrap(),
            Interval::D1,
        )
        .with_margin(Margin::reg_t())
    }

    #[test]
    fn single_long_matches_closed_form() {
        // 1000 cash, 200 shares at 10 (2x): cash -1000.
        // Equity q p - 1000 = 0.25 q p  =>  p = 1000 / (0.75 * 200) = 6.667.
        let cfg = config();
        let mut p = Portfolio::new(1_000.0, 2);
        p.apply_fill(TickerId(0), Side::Buy, 200.0, 10.0, 1.0, 0.0, Terms::SPOT);
        let liq = liquidation_price(&cfg, &p, 0).unwrap();
        assert!((liq - 1_000.0 / 150.0).abs() < 1e-9, "{liq}");
    }

    #[test]
    fn single_short_matches_closed_form() {
        // 1000 cash, short 100 at 10: cash 2000.
        // 2000 - 100 p = 0.25 * 100 p  =>  p = 2000 / 125 = 16.
        let cfg = config();
        let mut p = Portfolio::new(1_000.0, 2);
        p.apply_fill(TickerId(0), Side::Sell, 100.0, 10.0, 1.0, 0.0, Terms::SPOT);
        let liq = liquidation_price(&cfg, &p, 0).unwrap();
        assert!((liq - 16.0).abs() < 1e-9, "{liq}");
    }

    #[test]
    fn cross_counts_other_positions() {
        // Buying B on margin makes A liquidable.
        let cfg = config();
        let mut p = Portfolio::new(1_000.0, 2);
        p.apply_fill(TickerId(0), Side::Buy, 100.0, 10.0, 1.0, 0.0, Terms::SPOT);
        // Paid in full by the cash: never liquidated.
        assert_eq!(liquidation_price(&cfg, &p, 0), None);
        p.apply_fill(TickerId(1), Side::Buy, 10.0, 10.0, 1.0, 0.0, Terms::SPOT);
        let with_b = liquidation_price(&cfg, &p, 0).unwrap();
        // Closed form with B at 10: cash -100, equity 100 p + 100 - 100.
        // 100 p = 0.25 (100 p + 100)  =>  p = 25 / 75.
        assert!((with_b - 25.0 / 75.0).abs() < 1e-9, "{with_b}");
    }

    #[test]
    fn breach_on_a_path() {
        // Surplus 1 - 2s: crosses 0 at 0.5.
        let s = first_breach(|s| 1.0 - 2.0 * s).unwrap();
        assert!((s - 0.5).abs() < 1e-12);
        assert_eq!(first_breach(|s| -1.0 - s), Some(0.0));
        assert_eq!(first_breach(|s| 1.0 - 0.5 * s), None);
    }
}
