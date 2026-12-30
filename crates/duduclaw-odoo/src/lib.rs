pub mod access_policy;
pub mod module_policy;
pub mod agent_config;
pub mod config;
pub mod connector;
mod connection_cache;
pub mod edition;
pub mod events;
/// Odoo website Live Chat bridge (DuDuClaw answers as an operator).
pub mod livechat;
pub mod models;
pub mod rpc;
/// SSRF / scheme validation for Odoo server URLs (shared by gateway + runtime).
pub mod url_guard;
/// X1 方案 4 — Odoo Helpdesk / Project as a decision-twin support queue.
pub mod support_export;

pub use agent_config::{AgentOdooConfig, OdooConfigResolver, ODOO_UNREADABLE};
pub use config::OdooConfig;
pub use connector::{
    check_blocklist, is_introspection_noise, AccessKind, BlockDenial, OdooConnector, OdooStatus,
    SchemaField, SchemaModel, SchemaReport, PARTNER_SEARCH_FIELDS,
};
pub use edition::{Edition, EditionGate};
pub use events::{OdooEvent, PollTracker};

/// Versioned, bounded metadata snapshots and automatic scan scheduling.
pub mod schema;
/// Bounded account-rights metadata probes.
pub mod permissions;
