//! `[channels] record_outbound_notices` is a recording preference, not an
//! authorization gate. Missing or unreadable configuration keeps recording on.

use std::path::Path;

/// Read the current preference so raw config edits apply on the next notice.
/// Only a valid boolean `false` disables recording.
pub fn record_outbound_notices(home: &Path) -> bool {
    std::fs::read_to_string(home.join("config.toml")).ok()
        .and_then(|raw| toml::from_str::<toml::Value>(&raw).ok())
        .and_then(|root| root.get("channels")?
            .get("record_outbound_notices")?.as_bool())
        .unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_config_keeps_recording_enabled() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(record_outbound_notices(tmp.path()));
        // A directory at the config path reliably fails reads, even as root.
        std::fs::create_dir(tmp.path().join("config.toml")).unwrap();
        assert!(record_outbound_notices(tmp.path()));
    }

    #[test]
    fn only_explicit_boolean_false_disables_recording() {
        let tmp = tempfile::tempdir().unwrap();
        for (raw, expected) in [
            ("", true),
            ("[channels]", true),
            ("[channels]\nrecord_outbound_notices = true", true),
            ("[channels]\nrecord_outbound_notices = false", false),
            ("[channels]\nrecord_outbound_notices = \"false\"", true),
            ("[channels]\nrecord_outbound_notices = 0", true),
            ("channels = false", true),
            ("[channels]\nrecord_outbound_notices = false\ninvalid = [", true),
        ] {
            std::fs::write(tmp.path().join("config.toml"), raw).unwrap();
            assert_eq!(record_outbound_notices(tmp.path()), expected, "{raw}");
        }
        std::fs::write(tmp.path().join("config.toml"), [0xff]).unwrap();
        assert!(record_outbound_notices(tmp.path()));
    }
}
