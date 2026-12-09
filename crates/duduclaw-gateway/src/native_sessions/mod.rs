//! Native conversation resume settings and contracts shared by runtime adapters.
pub mod config;
pub mod types;
pub(crate) mod seal;
pub(crate) mod store;

pub use types::{MismatchReason, NativeResumeDaily, NativeResumeStats, ResumeDecision};
