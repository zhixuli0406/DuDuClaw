//! Fixed owner-confirmation categories and live eligibility only.
//! Decision endpoints, receipts and consumption are wired by later packages.
mod category;
mod eligible;

pub(crate) use category::{category, Category};
pub(crate) use eligible::{eligible, owner_tool_enabled, requester_user, OwnerProof};

#[cfg(test)]
mod tests;
