//! Model tier policy and read-only authorization. Callers must check the actual
//! model selected for execution; dispatch and save hooks use the same gate.
mod caps;
pub mod config;
pub mod gate;

pub use config::{ModelTierConfig, TierConfigUnreadable, TierLevel};
pub use gate::{evaluate, require, TierRefusal, TierSite};
