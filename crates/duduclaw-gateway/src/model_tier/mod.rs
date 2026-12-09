//! Model tier policy data. Dispatch enforcement lives in the subsequent gate package.
pub mod config;

pub use config::{ModelTierConfig, TierConfigUnreadable, TierLevel};
