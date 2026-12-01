//! Encrypted token ↔ original-value vault.
//!
//! See [`store::VaultStore`] for the public API. `schema` and `key` are
//! internal helpers. Schema v3 preserves v2 ciphertext and derives a separate
//! HKDF encryption key for new rows. Key rotation is a separate work package.

pub mod key;
pub mod schema;
pub mod store;

pub use store::{MappingReceipt, VaultEntry, VaultStats, VaultStore};
