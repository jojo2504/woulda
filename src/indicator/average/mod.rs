//! Moving averages: [`Sma`], [`Ema`], [`Wma`], [`Hma`], [`Dema`],
//! [`Tema`], [`Kama`], [`Alma`].

mod alma;
mod dema;
mod ema;
mod hma;
mod kama;
mod sma;
mod wma;

pub use alma::Alma;
pub use dema::{Dema, Tema};
pub use ema::Ema;
pub use hma::Hma;
pub use kama::Kama;
pub use sma::Sma;
pub use wma::Wma;
