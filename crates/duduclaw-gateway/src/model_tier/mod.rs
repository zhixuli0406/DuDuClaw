//! Model tier policy and read-only authorization. Callers must check the actual
//! model selected for execution; dispatch and save hooks use the same gate.
//! `require` returns a `TierPermit`, not a delivery grant: 217-P4 hook points
//! must call `TierPermit::revalidate` immediately before runtime/CLI handoff.
mod caps;
pub mod config;
pub mod gate;

pub use config::{ModelTierConfig, TierConfigUnreadable, TierLevel};
pub use gate::{evaluate, require, TierPermit, TierRefusal, TierSite};
