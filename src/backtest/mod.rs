//! Backtest engine, settings and orders.

pub mod config;
pub mod ctx;
pub mod engine;
pub mod errors;
mod fill;
pub mod instrument;
mod margin;
pub mod order;

pub use config::Config;
pub use ctx::KNOWN_AT_TOLERANCE;
pub use ctx::{Ctx, View};
pub use engine::{Engine, PreparedData};
