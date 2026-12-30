//! Host interfaces shared by gateway feature crates.

use std::{future::Future, path::Path};

use zeroize::Zeroizing;

/// Provides an installation policy snapshot for one provider selection pass.
pub trait ProductPolicyPort: Send + Sync {
    /// The predicate answers whether the snapshot allows a provider.
    /// An unreadable policy is an error rather than a permissive snapshot.
    fn load_provider_policy(home: &Path) -> Result<impl Fn(&str) -> bool + Send + Sync, String>;
}

/// Resolves a configuration secret using the host's credential policy.
pub trait ConfigCryptoPort: Sync {
    fn read_encrypted_config_field(
        &self,
        home: &Path,
        section: &str,
        field: &str,
    ) -> impl Future<Output = Option<Zeroizing<String>>> + Send;
}
