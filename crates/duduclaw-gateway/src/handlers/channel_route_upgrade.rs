//! Read-only inventory of route configuration. Never read conversation content.

use crate::channel_settings::{VALID_CHANNEL_TYPES, keys};
use duduclaw_agent::registry::AgentRegistry;
use duduclaw_core::types::AgentRole;
use rusqlite::Connection;
use serde::Serialize;
use std::{collections::BTreeMap, io, path::Path};

type References = BTreeMap<(&'static str, &'static str, Option<String>, RouteState), u64>;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum RouteState {
    Valid,
    Dangling,
    Unbound,
    Review,
}

#[derive(Serialize)]
struct Row {
    source: &'static str,
    channel: &'static str,
    agent_id: Option<String>,
    state: RouteState,
    count: u64,
    remedy: &'static str,
}

fn channel(raw: &str) -> &'static str {
    VALID_CHANNEL_TYPES
        .iter()
        .copied()
        .find(|name| *name == raw)
        .unwrap_or("unknown")
}

fn config(home: &Path) -> Result<toml::Table, &'static str> {
    match super::config_commit::read_regular_config(&home.join("config.toml")) {
        Ok(text) => text.parse().map_err(|_| "無法讀取主機路由設定。"),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(toml::Table::new()),
        Err(_) => Err("無法讀取主機路由設定。"),
    }
}

fn config_target<'a>(
    section: Option<&'a toml::Table>,
    key: &str,
) -> Result<Option<&'a str>, &'static str> {
    section
        .and_then(|table| table.get(key))
        .map(|v| v.as_str().ok_or("主機的路由目標格式錯誤。"))
        .transpose()
        .map(|target| target.filter(|id| !id.is_empty()))
}

fn table<'a>(config: &'a toml::Table, key: &str) -> Result<Option<&'a toml::Table>, &'static str> {
    config
        .get(key)
        .map(|value| value.as_table().ok_or("主機的路由區段格式錯誤。"))
        .transpose()
}

fn service_references(
    config: &toml::Table,
) -> Result<Vec<(&'static str, &'static str, Option<&str>)>, &'static str> {
    let mut rows = vec![(
        "general_default",
        "host",
        config_target(table(config, "general")?, "default_agent")?,
    )];
    if let Some(odoo) = table(config, "odoo_livechat")? {
        let target = config_target(Some(odoo), "default_agent")?;
        if target.is_some() || odoo.get("enabled").and_then(toml::Value::as_bool) == Some(true) {
            rows.push(("odoo_default", "odoo-livechat", target));
        }
        if let Some(rules) = odoo.get("audience_rules") {
            for rule in rules.as_array().ok_or("Odoo 分眾規則格式錯誤。")? {
                let rule = rule.as_table().ok_or("Odoo 分眾規則格式錯誤。")?;
                rows.push((
                    "odoo_audience",
                    "odoo-livechat",
                    config_target(Some(rule), "agent")?,
                ));
            }
        }
    }
    if let Some(channels) = table(config, "channels")? {
        for &name in VALID_CHANNEL_TYPES {
            // Legacy flat keys and modern connector tables. Report configuration
            // presence only: never decrypt, serialize or prove a credential.
            if channels.contains_key(name)
                || channels.keys().any(|key| {
                    key.strip_prefix(name)
                        .is_some_and(|suffix| suffix.starts_with('_'))
                })
            {
                rows.push(("shared_connector_config", name, None));
            }
        }
    }
    Ok(rows)
}

/// The agent TOML writer calls this inside the same authority lock as gateway
/// config commits. Preserve references for operator repair instead of editing
/// config or redistributing ownership as part of archive.
pub(super) fn check_archive_references(home: &Path, id: &str) -> Result<(), String> {
    for (source, _, target) in service_references(&config(home)?)? {
        if target == Some(id) {
            return Err(match source {
                "general_default" => "請先在一般設定解除或更換預設 AI 員工，再封存。",
                _ => "請先在 Odoo 即時聊天解除或更換分眾／預設 AI 員工，再封存。",
            }
            .into());
        }
    }
    if channel_rows(home)?
        .iter()
        .any(|(_, _, target)| target.as_deref() == Some(id))
    {
        return Err("請先在 Discord 設定解除或更換 AI 員工覆寫與可選清單，再封存。".into());
    }
    let shared = crate::agent_binding::route_target_counts(&home.join("agent_bindings.json"))
        .map_err(|_| "無法確認共用 bot 的綁定設定。")?;
    if shared.iter().any(|(_, _, target, _)| target == id) {
        return Err("請先解除或更換共用 bot 的綁定，再封存。".into());
    }
    if crate::channel_routes::references_agent(home, id)? {
        return Err("請先解除或更換外部通道路由，再封存。".into());
    }
    Ok(())
}

pub(crate) fn offline_inventory(home: &Path) -> Result<serde_json::Value, &'static str> {
    let config = config(home)?;
    let active: std::collections::BTreeSet<String> = duduclaw_core::agent_seats::scan_agent_seats(home)
        .map_err(|_| "無法讀取 AI 員工資料。")?
        .into_iter()
        .filter(|seat| seat.name.as_ref().is_some_and(|name| {
            crate::channel_routes::active_profile(home, name) == Ok(true)
        }))
        .filter_map(|seat| seat.name)
        .collect();
    let state = |id: Option<&str>| match id {
        None => RouteState::Unbound,
        Some(id) if active.contains(id) => RouteState::Valid,
        Some(_) => RouteState::Dangling,
    };
    let mut result = References::new();
    for (source, channel, id) in service_references(&config)? {
        add(&mut result, source, channel, None, if source == "shared_connector_config" {
            RouteState::Review
        } else { state(id) }, 1);
    }
    for (source, channel, id) in channel_rows(home)? {
        add(&mut result, source, channel, None, if id.is_none() { RouteState::Review } else {
            state(id.as_deref())
        }, 1);
    }
    for (source, name, id, count) in crate::agent_binding::route_target_counts(&home.join("agent_bindings.json"))
        .map_err(|_| "無法讀取共用 bot 的綁定設定。")?
    {
        add(&mut result, source, channel(&name), None,
            if state(Some(&id)) == RouteState::Valid { RouteState::Review } else { RouteState::Dangling },
            count);
    }
    if let Some(db) = open_db(home, "users.db")? {
        let transaction = db.unchecked_transaction().map_err(|_| "無法讀取成員綁定。")?;
        add_members(&transaction, state, &mut result)?;
    }
    let mut totals = BTreeMap::new();
    for ((source, channel, _, status), count) in result {
        *totals.entry((source, channel, status)).or_insert(0_u64) += count;
    }
    Ok(serde_json::Value::Array(totals.into_iter().map(|((source, channel, status), count)|
        serde_json::json!({"source": source, "channel": channel, "count": count, "state": status,
            "remedy": remedy(source, status)})).collect()))
}

fn open_db(
    home: &Path,
    name: &str,
) -> Result<Option<crate::approval::PrivateConnection>, &'static str> {
    let path = home.join(name);
    match std::fs::symlink_metadata(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        _ => crate::review_evidence::audience::readonly_db(&path)
            .map(Some)
            .map_err(|_| "無法讀取路由資料庫。"),
    }
}

type ChannelRow = (&'static str, &'static str, Option<String>);

fn channel_rows(home: &Path) -> Result<Vec<ChannelRow>, &'static str> {
    let Some(db) = open_db(home, "sessions.db")? else {
        return Ok(Vec::new());
    };
    let unavailable = "無法讀取通道設定。";
    let present: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='channel_settings')",
        [], |row| row.get(0),
    ).map_err(|_| unavailable)?;
    if !present {
        return Ok(Vec::new());
    }
    let mut stmt = db
        .prepare(
            "SELECT channel_type, scope_id, key, value FROM channel_settings
         WHERE (channel_type='discord' AND key IN ('agent_override', 'discord_agent_choices'))
            OR key IN ('allowed_channels', 'shared_bot_binding')",
        )
        .map_err(|_| unavailable)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(|_| unavailable)?;
    let mut result = Vec::new();
    for row in rows {
        let (name, scope, key, value) = row.map_err(|_| unavailable)?;
        let name = channel(&name);
        match key.as_str() {
            keys::AGENT_OVERRIDE if !value.is_empty() => {
                let source = match scope.as_str() {
                    "global" => "discord_override_global",
                    "dm" => "discord_override_dm",
                    _ => "discord_override_guild",
                };
                result.push((source, name, Some(value)));
            }
            keys::DISCORD_AGENT_CHOICES => {
                let ids: Vec<String> = serde_json::from_str(&value).map_err(|_| unavailable)?;
                result.extend(
                    ids.into_iter()
                        .map(|id| ("discord_choices", name, Some(id))),
                );
            }
            keys::ALLOWED_CHANNELS => result.push(("channel_allowlist", name, None)),
            keys::SHARED_BOT_BINDING => result.push((
                match value.as_str() {
                    "true" => "shared_binding_enabled",
                    "false" => "shared_binding_disabled",
                    _ => "shared_binding_invalid",
                },
                name,
                None,
            )),
            _ => {}
        }
    }
    Ok(result)
}

fn remedy(source: &str, state: RouteState) -> &'static str {
    match (source, state) {
                ("general_default" | "main_role", _) => "使用此通道自己的真人與 AI 綁定。",
                ("odoo_default" | "odoo_audience", _) => "在 Odoo 即時聊天設定明確的訪客服務 AI。",
                ("member_primary" | "member_avatar", _) => "在成員設定確認本人擁有或可操作的 AI。",
                ("channel_identity", _) => "在通道身分管理確認本人和該通道的 AI 綁定。",
                (_, RouteState::Valid) => "確認此路由的真人帳號、使用權限與對話範圍。",
                (_, RouteState::Dangling) => "解除舊引用或選擇可用的 AI 員工。",
                _ => "到通道設定核對範圍並補齊真人與 AI 綁定。",
            }
}

fn target_state(registry: &AgentRegistry, target: Option<&str>) -> RouteState {
    match target {
        None | Some("") => RouteState::Unbound,
        Some(id)
            if registry
                .get(id)
                .is_some_and(|a| a.config.agent.status.is_operational()) =>
        {
            RouteState::Valid
        }
        Some(_) => RouteState::Dangling,
    }
}

fn add(
    rows: &mut References,
    source: &'static str,
    channel: &'static str,
    id: Option<&str>,
    state: RouteState,
    count: u64,
) {
    let id = id
        .filter(|id| duduclaw_core::is_valid_agent_id(id))
        .map(str::to_owned);
    *rows.entry((source, channel, id, state)).or_default() += count;
}

fn add_members(
    db: &Connection,
    state: impl Fn(Option<&str>) -> RouteState,
    result: &mut References,
) -> Result<(), &'static str> {
    let unavailable = "無法讀取成員綁定。";
    for (source, column) in [
        ("member_primary", "primary_agent_id"),
        ("member_avatar", "avatar_agent_id"),
    ] {
        let statement = format!("SELECT u.{column}, EXISTS(SELECT 1 FROM user_agent_bindings b
            WHERE b.user_id=u.id AND b.agent_name=u.{column} AND b.access_level IN ('owner','operator')), count(*)
            FROM users u WHERE status='active' GROUP BY 1, 2");
        let mut query = db.prepare(&statement).map_err(|_| unavailable)?;
        let rows = query
            .query_map([], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, u64>(2)?,
                ))
            })
            .map_err(|_| unavailable)?;
        for row in rows {
            let (id, bound, count) = row.map_err(|_| unavailable)?;
            let status = if id.is_some() && !bound {
                RouteState::Dangling
            } else {
                state(id.as_deref())
            };
            add(result, source, "webchat", id.as_deref(), status, count);
        }
    }
    let mut query = db
        .prepare(
            "SELECT c.channel, c.verified=1 AND coalesce(u.status='active',0), count(*)
         FROM channel_identities c LEFT JOIN users u ON u.id=c.user_id GROUP BY 1, 2",
        )
        .map_err(|_| unavailable)?;
    let rows = query
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, bool>(1)?,
                row.get::<_, u64>(2)?,
            ))
        })
        .map_err(|_| unavailable)?;
    for row in rows {
        let (name, verified, count) = row.map_err(|_| unavailable)?;
        add(
            result,
            "channel_identity",
            channel(&name),
            None,
            if verified {
                RouteState::Review
            } else {
                RouteState::Unbound
            },
            count,
        );
    }
    Ok(())
}

fn preview(home: &Path, registry: &AgentRegistry) -> Result<Vec<Row>, &'static str> {
    let mut result = References::new();
    for (source, name, id) in service_references(&config(home)?)? {
        add(&mut result, source, name, id, target_state(registry, id), 1);
    }
    for (source, name, id) in channel_rows(home)? {
        let state = if id.is_some() {
            target_state(registry, id.as_deref())
        } else {
            RouteState::Review
        };
        add(&mut result, source, name, id.as_deref(), state, 1);
    }
    for (source, name, id, count) in
        crate::agent_binding::route_target_counts(&home.join("agent_bindings.json"))
            .map_err(|_| "無法讀取共用 bot 的綁定設定。")?
    {
        add(
            &mut result,
            source,
            channel(&name),
            Some(&id),
            target_state(registry, Some(&id)),
            count,
        );
    }
    if let Some(db) = open_db(home, "users.db")? {
        let transaction = db
            .unchecked_transaction()
            .map_err(|_| "無法讀取成員綁定。")?;
        add_members(&transaction, |id| target_state(registry, id), &mut result)?;
    }
    for agent in registry.list() {
        let id = agent.config.agent.name.as_str();
        let state = target_state(registry, Some(id));
        if agent.config.agent.role == AgentRole::Main {
            add(&mut result, "main_role", "host", Some(id), state, 1);
        }
        for name in &agent.config.permissions.allowed_channels {
            add(
                &mut result,
                "agent_allowed_channels",
                channel(name),
                Some(id),
                RouteState::Review,
                1,
            );
        }
        let Some(channels) = &agent.config.channels else {
            continue;
        };
        for (name, configured) in [
            ("telegram", channels.telegram.is_some()),
            ("discord", channels.discord.is_some()),
            ("slack", channels.slack.is_some()),
            ("line", channels.line.is_some()),
            ("googlechat", channels.googlechat.is_some()),
            ("whatsapp", channels.whatsapp.is_some()),
            ("feishu", channels.feishu.is_some()),
            ("teams", channels.teams.is_some()),
            ("wecom", channels.wecom.is_some()),
            ("dingtalk", channels.dingtalk.is_some()),
        ] {
            if configured {
                add(
                    &mut result,
                    "employee_connector_config",
                    name,
                    Some(id),
                    RouteState::Review,
                    1,
                );
            }
        }
        if let Some(discord) = &channels.discord {
            for binding in &discord.bindings {
                let source = match binding.kind.as_str() {
                    "channel" => "discord_channel",
                    "thread" => "discord_thread",
                    _ => "discord_binding_unsupported",
                };
                add(
                    &mut result,
                    source,
                    "discord",
                    Some(id),
                    RouteState::Review,
                    1,
                );
            }
        }
    }
    Ok(result
        .into_iter()
        .map(|((source, channel, id, state), count)| Row {
            source,
            channel,
            agent_id: id.filter(|id| registry.get(id).is_some()),
            state,
            count,
            remedy: remedy(source, state),
        })
        .collect())
}

impl super::MethodHandler {
    pub(super) async fn handle_route_upgrade_preview(&self) -> crate::protocol::WsFrame {
        let home = self.home_dir.clone();
        let registry = self.registry.clone().read_owned().await;
        match tokio::task::spawn_blocking(move || preview(&home, &registry)).await {
            Ok(Ok(rows)) => crate::protocol::WsFrame::ok_response(
                "",
                serde_json::json!({
                    "schema_version": 1, "rows": rows,
                }),
            ),
            Ok(Err(message)) => crate::protocol::WsFrame::error_response("", message),
            Err(_) => crate::protocol::WsFrame::error_response("", "無法產生路由升級預覽。"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rm246_preview_is_read_only_and_emits_only_route_metadata() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config.toml");
        let before = r#"
            [general]
            default_agent = "gone"
            [channels]
            telegram_bot_token = "synthetic-secret"
            [odoo_livechat]
            enabled = true
            [[odoo_livechat.audience_rules]]
            name = "synthetic-private-rule-name"
            agent = "visitor-ai"
        "#;
        std::fs::write(&config, before).unwrap();
        std::fs::write(
            home.path().join("agent_bindings.json"),
            r#"{"bindings":{"telegram":{"synthetic-platform-id":"gone"}}}"#,
        )
        .unwrap();
        let registry = AgentRegistry::new(home.path().join("agents"));
        let rows = serde_json::to_value(preview(home.path(), &registry).unwrap()).unwrap();
        let rows = rows.as_array().unwrap();
        for source in ["general_default", "shared_bot_link", "odoo_audience"] {
            assert!(
                rows.iter()
                    .any(|row| row["source"] == source && row["state"] == "dangling")
            );
        }
        assert!(
            rows.iter()
                .any(|row| row["source"] == "odoo_default" && row["state"] == "unbound")
        );
        let encoded = serde_json::to_string(rows).unwrap();
        assert!(!encoded.contains("synthetic-"));
        assert_eq!(std::fs::read_to_string(&config).unwrap(), before);
        assert!(!home.path().join("users.db").exists());
        assert!(!home.path().join("sessions.db").exists());
    }

    #[test]
    fn rm246_archive_refuses_effective_reference_and_invalid_state() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config.toml");
        std::fs::write(&config, "[general]\ndefault_agent='helper'\n").unwrap();
        assert!(check_archive_references(home.path(), "helper").is_err());
        assert!(check_archive_references(home.path(), "other").is_ok());
        std::fs::write(&config, "[odoo_livechat]\ndefault_agent='other'\n").unwrap();
        assert!(check_archive_references(home.path(), "helper").is_ok());
        assert!(check_archive_references(home.path(), "other").is_err());
        std::fs::write(&config, "broken[").unwrap();
        assert!(check_archive_references(home.path(), "helper").is_err());
    }

    #[test]
    fn rm246_archive_checks_shared_bot_references_and_fails_closed() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("agent_bindings.json");
        assert!(check_archive_references(home.path(), "worker").is_ok());
        std::fs::write(&path, r#"{"bindings":{"telegram":{"42":"worker"}}}"#).unwrap();
        assert!(check_archive_references(home.path(), "worker").is_err());
        assert!(check_archive_references(home.path(), "helper").is_ok());
        std::fs::write(&path, r#"{"bindings":{"telegram":{"42":"helper"}}}"#).unwrap();
        assert!(check_archive_references(home.path(), "worker").is_ok());
        assert!(check_archive_references(home.path(), "helper").is_err());
        std::fs::remove_file(&path).unwrap();
        assert!(check_archive_references(home.path(), "helper").is_ok());
        std::fs::write(&path, "{").unwrap();
        assert!(check_archive_references(home.path(), "worker").is_err());
    }

    #[tokio::test]
    async fn rm246_preview_and_archive_use_the_gateway_entry_points() {
        use crate::protocol::WsFrame;
        use duduclaw_auth::acl::UserContext;
        use serde_json::json;

        let home = tempfile::tempdir().unwrap();
        let handler = super::super::MethodHandler::new(home.path().to_path_buf()).await;
        let admin = UserContext::admin_fallback();
        let created = handler
            .handle_agents_create(json!({
                "name": "worker", "display_name": "Worker", "role": "specialist"
            }))
            .await;
        assert!(
            matches!(created, WsFrame::Response { ok: true, .. }),
            "{created:?}"
        );
        let config = home.path().join("config.toml");
        std::fs::write(&config, "[general]\ndefault_agent='worker'\n").unwrap();
        let frame = handler
            .handle("channels.route_upgrade_preview", json!({}), &admin)
            .await;
        assert!(
            matches!(frame, WsFrame::Response { ok: true, .. }),
            "{frame:?}"
        );
        let refused = handler
            .handle_agents_archive(json!({"agent_id": "worker"}))
            .await;
        assert!(
            matches!(refused, WsFrame::Response { ok: false, .. }),
            "{refused:?}"
        );
        let worker_path = home.path().join("agents/worker/agent.toml");
        let before = std::fs::read_to_string(&worker_path).unwrap();
        assert_eq!(
            before.parse::<toml::Table>().unwrap()["agent"]["status"].as_str(),
            Some("active")
        );
        std::fs::write(&config, "[general]\n").unwrap();
        let allowed = handler
            .handle_agents_archive(json!({"agent_id": "worker"}))
            .await;
        assert!(
            matches!(allowed, WsFrame::Response { ok: true, .. }),
            "{allowed:?}"
        );
        let after = std::fs::read_to_string(worker_path).unwrap();
        assert_eq!(
            after.parse::<toml::Table>().unwrap()["agent"]["status"].as_str(),
            Some("archived")
        );
    }
}
