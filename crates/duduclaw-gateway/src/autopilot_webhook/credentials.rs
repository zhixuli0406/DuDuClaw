//! Only the pinned operator registration may select a backend. Its full
//! digest, never an action field, determines the credential identity.
use super::*;
use duduclaw_core::keychain::webhook_available;
use duduclaw_security::secret_manager::KeychainSecretAdapter;
use duduclaw_security::secret_ref::Secret;

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Source {
    #[default]
    Keychain,
    ServiceFile,
}

impl Source {
    pub(super) fn available(self, enabled: bool) -> bool {
        match self {
            Self::Keychain => !enabled || webhook_available(),
            Self::ServiceFile => enabled && cfg!(target_os = "linux"),
        }
    }

    pub(super) fn read(self, revision: &str) -> Option<Secret> {
        if !is_digest(revision) || !self.available(true) {
            return None;
        }
        match self {
            Self::Keychain => KeychainSecretAdapter::managed_webhook(revision),
            #[cfg(target_os = "linux")]
            Self::ServiceFile => read_mount(Path::new("/run"), revision),
            #[cfg(not(target_os = "linux"))]
            Self::ServiceFile => None,
        }
    }
}

// Docker/Swarm's secret root. A custom root is only used by unit fixtures.
// Check the adapter policy, but consume only the pinned no-follow descriptor.
#[cfg(any(target_os = "linux", all(test, unix)))]
fn read_mount(root: &Path, revision: &str) -> Option<Secret> {
    use crate::fs_safe::SafeDir;
    use duduclaw_core::keychain::WEBHOOK_SERVICE as SERVICE;
    use duduclaw_security::secret_manager::FileSecretAdapter;
    use std::os::unix::fs::MetadataExt;

    if !is_digest(revision) || !root.is_absolute() {
        return None;
    }
    let uid = nix::unistd::geteuid().as_raw();
    let parent = SafeDir::open_nofollow(root, false).ok()?;
    let dir = parent.child_dir("secrets", false).ok()??;
    for directory in [&parent, &dir] {
        let meta = directory.metadata().ok()?;
        if ![0, uid].contains(&meta.uid()) || meta.mode() & 0o022 != 0 {
            return None;
        }
    }
    let name = format!("{SERVICE}.{revision}");
    let file = dir.open_read_checked(&name, true).ok()??;
    let meta = file.metadata().ok()?;
    if meta.uid() != uid || !matches!(meta.mode() & 0o7777, 0o400 | 0o600) || meta.len() > 2050 {
        return None;
    }
    let path = root.join("secrets").join(name);
    let vetted = FileSecretAdapter::new(root).closed_vetted_path(path.to_str()?).ok()?;
    if vetted != path {
        return None;
    }
    let mut token = String::new();
    file.take(2051).read_to_string(&mut token).ok()?;
    if token.ends_with('\n') {
        token.pop();
        if token.ends_with('\r') {
            token.pop();
        }
    }
    (token.len() <= 2048).then(|| Secret::new(token))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_capability_tracks_compiled_backend() {
        assert!(Source::Keychain.available(false));
        assert_eq!(Source::Keychain.available(true), webhook_available());
        #[cfg(feature = "managed-webhook-keychain")]
        assert!(Source::Keychain.available(true));
        assert!(!Source::ServiceFile.available(false));
        assert_eq!(Source::ServiceFile.available(true), cfg!(target_os = "linux"));
        assert!(Source::Keychain.read("invalid").is_none());
        assert!(serde_json::from_str::<Source>(r#""env""#).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn mounted_credential_is_private_and_bound_to_one_revision() {
        use duduclaw_core::keychain::WEBHOOK_SERVICE as SERVICE;
        use std::fs;
        use std::os::unix::fs::{PermissionsExt, symlink};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let dir = root.join("secrets");
        fs::create_dir(&dir).unwrap();
        let revision = digest(b"fixture");
        let file = dir.join(format!("{SERVICE}.{revision}"));
        let read = || read_mount(&root, &revision);
        assert!(read().is_none());
        fs::write(&file, b"synthetic\n").unwrap();
        for path in [&root, &dir] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        for mode in [0o444, 0o644, 0o640, 0o604] {
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            assert!(read().is_none());
        }
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&file, vec![b'x'; 2051]).unwrap();
        assert!(read().is_none());
        fs::write(&file, b"").unwrap();
        assert!(read().is_none());
        fs::write(&file, b"synthetic\r\n").unwrap();
        assert!(read().is_some());
        fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
        let material = read().unwrap();
        assert!(material.expose() == "synthetic");
        assert!(!format!("{material:?}").contains(material.expose()));
        assert!(read_mount(&root, &digest(b"other")).is_none());
        for path in [&root, &dir] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o770)).unwrap();
            assert!(read().is_none());
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let moved = root.join("moved");
        fs::rename(&dir, &moved).unwrap();
        symlink(&moved, &dir).unwrap();
        assert!(read().is_none());
        fs::remove_file(&dir).unwrap();
        fs::rename(&moved, &dir).unwrap();
        let alias = dir.join("fixture");
        fs::hard_link(&file, &alias).unwrap();
        assert!(read().is_none());
        fs::remove_file(&file).unwrap();
        symlink(&alias, &file).unwrap();
        assert!(read().is_none());
    }
}
