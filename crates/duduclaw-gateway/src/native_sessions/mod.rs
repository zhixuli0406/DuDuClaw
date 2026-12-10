//! Native conversation resume settings and contracts shared by runtime adapters.
pub mod config;
pub mod types;
pub mod eligibility;
pub(crate) mod chat;
pub(crate) mod stats;
pub(crate) mod seal;
pub(crate) mod store;

pub use types::{MismatchReason, NativeResumeDaily, NativeResumeStats, ResumeDecision};
pub use eligibility::NativeTurnRef;
pub(crate) mod sweep;
