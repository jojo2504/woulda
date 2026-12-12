# Changelog

## 0.5.0

### Breaking Changes
- **4-class deterministic fill ordering**: replaced side-based ordering (`Sell` before `Buy`) with four causal classes (`at_open && reduces`, `at_open && !reduces`, `!at_open && !reduces`, `!at_open && reduces`, submission order within each class). Prevents afternoon intrabar exits from funding opening buys, fixes short-cover-before-short-open rotations on margin, and lets gap-open take-profits beat intrabar stops while preserving stop-before-TP tiebreak when both hit intrabar.
- **Entry-bar bracket exit activation**: bracket exits spawned on bar `t` are now evaluated in a second pass on bar `t` (before intrabar margin checks) using a synthetic bar starting at the entry fill price. Stop-losses run for all entry types; take-profits run only when the entry filled at the bar's open. All bracket exits are marked `reduce_only = true`.
- **Gap-through limit & triggered stop-limit slippage**: marketable gap-through limit fills (`open <= price` for buys, `open >= price` for sells) now apply slippage. Triggered `StopLimit` / `TrailingStopLimit` orders apply slippage to the trigger price and rest as passive limits if the slipped price breaches the limit.
- **Spot-short carry accounting**: `Run::carry` now computes `interest_base = cash - spot_short_market_value`, charging margin debit interest when spot-short sale proceeds mask negative free cash (derivative shorts remain excluded).
- **`Margin::short_rebate`**, **`Order::reduce_only`**, **`UnfilledReason::ReduceOnly`**, **`EquityPoint::cash_return`**, **`Metrics::excess_cagr`**: added fields/variants (all new serialized fields carry `#[serde(default)]`).

### Added
- `Order::with_reduce_only(bool)` and `UnfilledReason::ReduceOnly`: live position clamping at fill time across partial fills and same-bar exits.
- `Config::with_limit_penetration(f64)`: optional required trade-through fraction for passive intrabar limit fills (default `0.0`).
- `Rate` (`Rate::Fixed(f64)` and `Rate::Series { ticker, spread, floor }`), `Config::with_cash_rate(Rate)`, `Config::with_margin_rate(Rate)`, and `Margin::with_short_rebate(f64)`.
- `BacktestResult::excess_returns(&self)` and `Metrics::compute_excess(result)` for per-step risk-free-adjusted Sharpe, Sortino, and excess CAGR.
- `Config::with_intrabar(Interval)` now resolves order and bracket fills chronologically across finer bars inside `Run::fill` (including on cash accounts), falling back to coarse-bar semantics when finer bars are absent or incomplete.
