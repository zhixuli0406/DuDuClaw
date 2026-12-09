//! Host-owned model authorization carried to the native execution boundary.
//! Policy stays in the gateway; the execution crate only invokes its callback.
pub use duduclaw_execution::model_handoff::{Check, capture, revalidate, restore, scope};
