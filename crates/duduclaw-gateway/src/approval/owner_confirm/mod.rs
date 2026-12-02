//! Owner-confirmation eligibility, decisions and durable consumption evidence.
pub(crate) mod audit;
pub(crate) mod card;
pub(crate) mod deliver;
pub(crate) mod press;
pub(crate) mod edit_reply;
mod category;
mod eligible;
pub(in crate::approval) mod edit;
pub(crate) mod ledger;
pub(crate) use ledger::accepts;

pub(crate) use category::{category, category_for_payload, normalize_domain, Category};
pub(crate) use eligible::{eligible, owner_payload_enabled, owner_tool_enabled, requester_user, OwnerProof};

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) mod consumer_test_support;
