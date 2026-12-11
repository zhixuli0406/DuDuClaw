//! Per-send Telegram table setting; shared by all employee bots.

use std::path::Path;
use std::sync::Once;

pub use crate::markdown_render::TableStyle;

static WARNED: Once = Once::new();

fn fallback() -> TableStyle {
    WARNED.call_once(|| {
        tracing::warn!("[channels] telegram_table_format unavailable or invalid; using list");
    });
    TableStyle::List
}

/// Read fresh on every send, without caching the company-wide setting.
/// Missing keys use List; unreadable, malformed or unknown values also use List.
pub fn read(home: &Path) -> TableStyle {
    let Ok(text) = std::fs::read_to_string(home.join("config.toml")) else {
        return fallback();
    };
    let Ok(config) = toml::from_str::<toml::Value>(&text) else {
        return fallback();
    };
    let Some(channels) = config.get("channels") else {
        return TableStyle::List;
    };
    if !channels.is_table() {
        return fallback();
    }
    match channels.get("telegram_table_format") {
        None => TableStyle::List,
        Some(value) => match value.as_str() {
            Some("list") => TableStyle::List,
            Some("rich") => TableStyle::Rich,
            Some("pre") => TableStyle::Pre,
            _ => fallback(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_list() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(read(home.path()), TableStyle::List);
        for config in ["", "[channels]\n", "[channels]\ntelegram_table_format = 'list'\n"] {
            std::fs::write(home.path().join("config.toml"), config).unwrap();
            assert_eq!(read(home.path()), TableStyle::List);
        }
    }

    #[test]
    fn unknown_value_list() {
        let home = tempfile::tempdir().unwrap();
        for config in [
            "[channels]\ntelegram_table_format = 'unknown'\n",
            "[channels]\ntelegram_table_format = 1\n",
            "channels = false\n",
            "invalid [toml",
        ] {
            std::fs::write(home.path().join("config.toml"), config).unwrap();
            assert_eq!(read(home.path()), TableStyle::List);
        }
    }

    #[test]
    fn reads_selected_format_each_time() {
        let home = tempfile::tempdir().unwrap();
        for (value, expected) in [("rich", TableStyle::Rich), ("pre", TableStyle::Pre), ("list", TableStyle::List)] {
            std::fs::write(home.path().join("config.toml"), format!("[channels]\ntelegram_table_format = '{value}'\n")).unwrap();
            assert_eq!(read(home.path()), expected);
        }
    }
}
