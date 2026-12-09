//! Live-role model tier settings; config publication is serialized with cap writes.
use super::*;
use crate::model_tier::config::{ModelTierConfig, TierLevel};
use serde::Deserialize;
use std::collections::BTreeMap;

pub(super) fn minimum_role(method: &str) -> Option<UserRole> {
    match method {
        "model_tiers.get" => Some(UserRole::Manager),
        "model_tiers.set" => Some(UserRole::Admin),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum Language { Zh, En, Ja }
impl Language {
    fn from_params(params: &Value) -> Self {
        match params.get("locale").and_then(Value::as_str) {
            Some("en" | "en-US") => Self::En,
            Some("ja" | "ja-JP") => Self::Ja,
            _ => Self::Zh,
        }
    }
    fn text(self, zh: &str, en: &str, ja: &str) -> String {
        match self { Self::Zh => zh, Self::En => en, Self::Ja => ja }.to_owned()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum TierRpcError {
    Unreadable, Invalid, Permission, Conflict, Store, CapsUnreadable,
    LevelInUse { users: u64, departments: u64 },
}
impl TierRpcError {
    fn message(&self, lang: Language) -> String {
        match self {
            Self::Unreadable => lang.text("模型等級設定無法讀取，請通知管理員。", "Model tier settings cannot be read. Contact your administrator.", "モデル等級の設定を読み込めません。管理者に連絡してください。"),
            Self::Invalid => lang.text("模型等級設定無效。請使用 1～6 個不同的等級代碼，並將每個模型指定到有效等級。", "Invalid model tiers. Use 1–6 unique level IDs and assign each model to an existing level.", "モデル等級の設定が無効です。重複しない等級 ID を 1～6 個設定し、各モデルを有効な等級に割り当ててください。"),
            Self::Permission => lang.text("你沒有執行這項模型等級操作的權限，請重新登入或聯絡管理員。", "You do not have permission for this model tier operation. Sign in again or contact your administrator.", "このモデル等級操作の権限がありません。再ログインするか、管理者に連絡してください。"),
            Self::Conflict => lang.text("設定已被變更，請重新整理後再儲存。", "Settings have changed. Reload before saving.", "設定が変更されています。再読み込みしてから保存してください。"),
            Self::Store => lang.text("模型等級設定無法儲存，請稍後再試。", "Model tier settings could not be saved. Try again later.", "モデル等級の設定を保存できません。後でもう一度お試しください。"),
            Self::CapsUnreadable => lang.text("無法確認成員與部門的等級上限，這次沒有變更設定。", "Member and department tier limits could not be checked. No settings were changed.", "メンバーと部門の等級上限を確認できません。設定は変更されていません。"),
            Self::LevelInUse { users, departments } => lang.text(
                &format!("無法刪除仍被使用的等級：{users} 位成員、{departments} 個部門的上限仍指向這些等級。"),
                &format!("Cannot delete levels still used by limits for {users} members and {departments} departments."),
                &format!("{users} 人のメンバーと {departments} 部門の上限で使用中の等級は削除できません。")),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetTiers {
    expected_hash: String,
    levels: Vec<TierLevel>,
    assign: BTreeMap<String, String>,
    #[serde(rename = "locale")]
    _locale: Option<String>,
}

fn fresh(home: &Path, ctx: &UserContext, role: UserRole) -> Result<(), TierRpcError> {
    if ctx.member_key_id.is_some() || ctx.must_change_password { return Err(TierRpcError::Permission); }
    let live = crate::review_evidence::audience::fresh_dashboard_context(home, ctx)
        .map_err(|_| TierRpcError::Permission)?;
    if live.must_change_password { return Err(TierRpcError::Permission); }
    acl::require_role(&live, role).map_err(|_| TierRpcError::Permission)
}

fn response(config: &ModelTierConfig, hash: &str, lang: Language) -> Value {
    let levels: Vec<_> = config.levels().iter().map(|level| {
        let label = if config.seeded() {
            match level.id.as_str() {
                "basic" => lang.text("基本", "Basic", "基本"),
                "standard" => lang.text("標準", "Standard", "標準"),
                "advanced" => lang.text("進階", "Advanced", "上級"),
                _ => level.label.clone(),
            }
        } else { level.label.clone() };
        json!({"id":level.id, "label":label})
    }).collect();
    json!({"levels":levels, "assign":config.assignments(), "seeded":config.seeded(), "hash":hash})
}

fn get(home: &Path, lang: Language) -> Result<Value, TierRpcError> {
    let raw = config_commit::read_regular_config(&home.join("config.toml")).map_err(|_| TierRpcError::Unreadable)?;
    let config = ModelTierConfig::from_config_text(home, &raw).map_err(|_| TierRpcError::Unreadable)?;
    Ok(response(&config, &config_commit::content_hash(&raw), lang))
}

/// The caller holds an IMMEDIATE users.db transaction through config publication.
/// A missing cap table is the pre-migration schema, not a failed query.
pub(super) fn check_caps(conn: &rusqlite::Connection, config: &ModelTierConfig) -> Result<(), TierRpcError> {
    use rusqlite::OptionalExtension;
    let kind: Option<String> = conn.query_row(
        "SELECT type FROM sqlite_schema WHERE name='model_tier_caps'",
        [], |row| row.get(0)).optional().map_err(|_| TierRpcError::CapsUnreadable)?;
    match kind.as_deref() {
        None => return Ok(()),
        Some("table") => {}
        _ => return Err(TierRpcError::CapsUnreadable),
    }
    let mut statement = conn.prepare("SELECT scope, level_id FROM model_tier_caps")
        .map_err(|_| TierRpcError::CapsUnreadable)?;
    let rows = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
        .map_err(|_| TierRpcError::CapsUnreadable)?;
    let (mut users, mut departments) = (0, 0);
    for row in rows {
        let (scope, id) = row.map_err(|_| TierRpcError::CapsUnreadable)?;
        if !matches!(scope.as_str(), "user" | "department") { return Err(TierRpcError::CapsUnreadable); }
        if config.level_index(&id).is_none() {
            match scope.as_str() { "user" => users += 1, "department" => departments += 1, _ => unreachable!() }
        }
    }
    if users > 0 || departments > 0 { return Err(TierRpcError::LevelInUse { users, departments }); }
    Ok(())
}

fn set(home: &Path, params: Value, lang: Language, guard: impl Fn() -> Result<(), TierRpcError>) -> Result<Value, TierRpcError> {
    let args: SetTiers = serde_json::from_value(params).map_err(|_| TierRpcError::Invalid)?;
    let config = ModelTierConfig::new(args.levels, args.assign).map_err(|_| TierRpcError::Invalid)?;
    let mut refusal = None;
    let hash = config_commit::commit_model_tiers(home, &args.expected_hash, &config, || {
        guard().map_err(|error| { refusal = Some(error); "model_tier_permission_denied".to_owned() })
    }).map_err(|error| refusal.unwrap_or(error))?;
    Ok(response(&config, &hash, lang))
}

impl MethodHandler {
    pub(crate) async fn handle_model_tiers_rpc(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        let lang = Language::from_params(&params);
        let Some(role) = minimum_role(method) else {
            return WsFrame::error_response("", &TierRpcError::Permission.message(lang));
        };
        let home = self.home_dir.clone();
        let ctx = ctx.clone();
        let write = method == "model_tiers.set";
        let result = tokio::task::spawn_blocking(move || {
            fresh(&home, &ctx, role)?;
            if write { set(&home, params, lang, || fresh(&home, &ctx, UserRole::Admin)) }
            else {
                if !params.as_object().is_some_and(|p| p.keys().all(|k| k == "locale")) {
                    return Err(TierRpcError::Invalid);
                }
                get(&home, lang)
            }
        }).await;
        match result {
            Ok(Ok(value)) => WsFrame::ok_response("", value),
            Ok(Err(error)) => WsFrame::error_response("", &error.message(lang)),
            Err(_) => WsFrame::error_response("", &TierRpcError::Store.message(lang)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"), "# keep\n[general]\nname='test'\n").unwrap();
        let conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
        conn.execute_batch("CREATE TABLE model_tier_caps(scope TEXT, subject TEXT, level_id TEXT);").unwrap();
        home
    }
    fn request(home: &Path) -> Value {
        let mut value = get(home, Language::Zh).unwrap();
        value["expected_hash"] = value["hash"].take();
        value.as_object_mut().unwrap().remove("hash");
        value.as_object_mut().unwrap().remove("seeded");
        value
    }

    #[test]
    fn seeded_flag_until_first_save() {
        let home = home();
        assert_eq!(get(home.path(), Language::Zh).unwrap()["seeded"], true);
        let saved = set(home.path(), request(home.path()), Language::Zh, || Ok(())).unwrap();
        assert_eq!(saved["seeded"], false);
        std::fs::write(home.path().join("models.toml"), "broken [").unwrap();
        assert_eq!(get(home.path(), Language::Zh).unwrap(), saved);
        assert!(std::fs::read_to_string(home.path().join("config.toml")).unwrap().contains("# keep"));
    }

    #[test]
    fn delete_level_in_use_rejected() {
        let home = home();
        let conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
        conn.execute_batch("INSERT INTO model_tier_caps VALUES ('user','u','advanced'),('department','d','advanced');").unwrap();
        let original = std::fs::read(home.path().join("config.toml")).unwrap();
        let mut args = request(home.path());
        args["levels"].as_array_mut().unwrap().pop();
        args["assign"] = json!({});
        assert_eq!(set(home.path(), args, Language::Zh, || Ok(())).unwrap_err(),
            TierRpcError::LevelInUse { users: 1, departments: 1 });
        assert_eq!(std::fs::read(home.path().join("config.toml")).unwrap(), original);
    }

    #[test]
    fn set_rejects_duplicate_ids() {
        let home = home();
        let mut args = request(home.path());
        args["levels"][1]["id"] = json!("basic");
        assert_eq!(set(home.path(), args, Language::Zh, || Ok(())).unwrap_err(), TierRpcError::Invalid);
    }

    #[test]
    fn set_rejects_dangling_assign() {
        let home = home();
        let mut args = request(home.path());
        args["assign"] = json!({"model":"missing"});
        assert_eq!(set(home.path(), args, Language::Zh, || Ok(())).unwrap_err(), TierRpcError::Invalid);
    }

    #[test]
    fn stale_save_and_unreadable_caps_are_refused() {
        let home = home();
        let args = request(home.path());
        std::fs::write(home.path().join("config.toml"), "[general]\nname='changed'\n").unwrap();
        assert_eq!(set(home.path(), args, Language::Zh, || Ok(())).unwrap_err(), TierRpcError::Conflict);
        let args = request(home.path());
        std::fs::write(home.path().join("users.db"), "broken database").unwrap();
        assert_eq!(set(home.path(), args, Language::Zh, || Ok(())).unwrap_err(), TierRpcError::CapsUnreadable);
    }

    #[test]
    fn roles_and_localized_defaults() {
        assert_eq!(minimum_role("model_tiers.get"), Some(UserRole::Manager));
        assert_eq!(minimum_role("model_tiers.set"), Some(UserRole::Admin));
        assert_eq!(minimum_role("model_tiers.unknown"), None);
        let home = home();
        assert_eq!(get(home.path(), Language::En).unwrap()["levels"][2]["label"], "Advanced");
        assert_eq!(get(home.path(), Language::Ja).unwrap()["levels"][2]["label"], "上級");
        let employee = UserContext { role: UserRole::Employee, ..UserContext::admin_fallback() };
        assert_eq!(fresh(home.path(), &employee, UserRole::Manager), Err(TierRpcError::Permission));
        assert_eq!(fresh(home.path(), &employee, UserRole::Admin), Err(TierRpcError::Permission));
    }

    #[test]
    fn final_guard_and_generic_writer_cannot_bypass_tier_checks() {
        let home = home();
        let path = home.path().join("config.toml");
        let original = std::fs::read_to_string(&path).unwrap();
        assert_eq!(set(home.path(), request(home.path()), Language::Zh,
            || Err(TierRpcError::Permission)).unwrap_err(), TierRpcError::Permission);
        let config = ModelTierConfig::read(home.path()).unwrap();
        let mut table: toml::Table = original.parse().unwrap();
        table.insert("model_tiers".into(), config.to_section().unwrap());
        let rendered = toml::to_string(&table).unwrap();
        assert!(config_commit::commit_text_locked(&path, &config_commit::content_hash(&original), &rendered).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }

    #[test]
    fn cap_writes_are_reserved_until_publication() {
        let home = home();
        let conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
        conn.busy_timeout(std::time::Duration::ZERO).unwrap();
        set(home.path(), request(home.path()), Language::Zh, || {
            assert!(conn.execute("INSERT INTO model_tier_caps VALUES ('user','racing','advanced')", []).is_err());
            Ok(())
        }).unwrap();
        conn.execute("INSERT INTO model_tier_caps VALUES ('user','after','advanced')", []).unwrap();
    }

    #[test]
    fn pre_migration_caps_are_empty_but_malformed_caps_are_unreadable() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let home = home();
        let config = ModelTierConfig::read(home.path()).unwrap();
        assert_eq!(check_caps(&conn, &config), Ok(()));
        conn.execute_batch("CREATE VIEW model_tier_caps AS SELECT 'user' AS scope, 'basic' AS level_id;").unwrap();
        assert_eq!(check_caps(&conn, &config), Err(TierRpcError::CapsUnreadable));
        conn.execute_batch("DROP VIEW model_tier_caps; CREATE TABLE model_tier_caps(scope TEXT);").unwrap();
        assert_eq!(check_caps(&conn, &config), Err(TierRpcError::CapsUnreadable));
    }
}
