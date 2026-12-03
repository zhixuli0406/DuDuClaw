//! Encrypted token ↔ original-value vault.
//!
//! See [`store::VaultStore`] for the public API. `schema` and `key` are
//! internal helpers. Opening upgrades legacy ciphertext atomically to bind row
//! context with AAD; subsequent legacy writes require administrator recovery.
//! HKDF encryption keys support journaled rotation and crash recovery.

pub mod key;
pub mod schema;
pub mod store;
mod rotation;

pub use store::{MappingReceipt, VaultEntry, VaultStats, VaultStore};
