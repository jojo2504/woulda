//! Trend direction and strength: [`Adx`], [`Psar`], [`Supertrend`],
//! [`Ichimoku`], [`Aroon`], [`Vortex`], [`LinReg`].

mod adx;
mod aroon;
mod ichimoku;
mod lin_reg;
mod psar;
mod supertrend;
mod vortex;

pub use adx::{Adx, AdxOutput};
pub use aroon::{Aroon, AroonOutput};
pub use ichimoku::{Ichimoku, IchimokuOutput};
pub use lin_reg::{LinReg, LinRegOutput};
pub use psar::Psar;
pub use supertrend::{Supertrend, SupertrendOutput};
pub use vortex::{Vortex, VortexOutput};
