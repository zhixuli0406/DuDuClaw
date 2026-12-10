//! Live-role model tier settings; config publication is serialized with cap writes.
use super::*;
use crate::model_tier::config::{ModelTierConfig, TierLevel};
use serde::Deserialize;
use std::collections::BTreeMap;
use duduclaw_auth::model_tier_caps::{self as caps, CapError, CapScope};

pub(super) fn minimum_role(method: &str) -> Option<UserRole> {
    match method {
        "model_tiers.get" => Some(UserRole::Manager),
        "model_tiers.set" | "model_tiers.caps.list" | "model_tiers.caps.set" | "model_tiers.authority.reset" => Some(UserRole::Admin),
        "me.model_cap" => Some(UserRole::Employee),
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
    Unreadable, Invalid, Permission, Conflict, Store, CapsUnreadable, InvalidCap, AuthorityRecoveryRequired,
    LevelInUse { users: u64, departments: u64 },
}
impl TierRpcError {
    fn message(&self, lang: Language) -> String {
        match self {
            Self::AuthorityRecoveryRequired => lang.text("模型等級授權狀態需要復原。請管理員執行 model_tiers.authority.reset。", "Model tier authority needs recovery. Ask an administrator to run model_tiers.authority.reset.", "モデル等級の権限状態を復旧する必要があります。管理者が model_tiers.authority.reset を実行してください。"),
            Self::Unreadable => lang.text("模型等級設定無法讀取，請通知管理員。", "Model tier settings cannot be read. Contact your administrator.", "モデル等級の設定を読み込めません。管理者に連絡してください。"),
            Self::Invalid => lang.text("模型等級設定無效。請使用 1～6 個不同的等級代碼，並將每個模型指定到有效等級。", "Invalid model tiers. Use 1–6 unique level IDs and assign each model to an existing level.", "モデル等級の設定が無効です。重複しない等級 ID を 1～6 個設定し、各モデルを有効な等級に割り当ててください。"),
            Self::InvalidCap => lang.text("模型上限無效，請選擇有效的成員、部門與模型等級。", "Invalid model limit. Select an existing member, department and model tier.", "モデル上限が無効です。有効なメンバー、部門、モデル等級を選択してください。"),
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
    if ctx.member_key_id.is_some() || ctx.origin == duduclaw_auth::acl::ContextOrigin::MemberKey || ctx.must_change_password { return Err(TierRpcError::Permission); }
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
/// After M88-U1 a missing cap table is unreadable authorization state.
pub(super) fn check_caps(conn: &rusqlite::Connection, config: &ModelTierConfig) -> Result<(), TierRpcError> {
    use rusqlite::OptionalExtension;
    let kind: Option<String> = conn.query_row(
        "SELECT type FROM sqlite_schema WHERE name='model_tier_caps'",
        [], |row| row.get(0)).optional().map_err(|_| TierRpcError::CapsUnreadable)?;
    match kind.as_deref() {
        None => return Err(TierRpcError::CapsUnreadable),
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

fn cap_error(error: CapError) -> TierRpcError {
    match error {
        CapError::Permission => TierRpcError::Permission,
        CapError::Invalid | CapError::UnknownLevel => TierRpcError::InvalidCap,
        CapError::Unreadable => TierRpcError::CapsUnreadable,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetCap {
    scope: CapScope,
    subject: String,
    level_id: Option<String>,
    #[serde(rename = "locale")]
    _locale: Option<String>,
}

// Department removal holds the same users.db reservation. Validate existence
// here (not before acquiring it), so a completed removal cannot leave a new cap.
fn department_exists(home: &Path, conn: &rusqlite::Connection, name: &str) -> Result<bool, CapError> {
    let in_users: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE department=?1)",
        [name], |row| row.get(0)).map_err(|_| CapError::Unreadable)?;
    if in_users { return Ok(true); }
    for root in [crate::departments::wiki_departments_root(home), crate::departments::skills_departments_root(home)] {
        match std::fs::symlink_metadata(root.join(name)) {
            Ok(meta) if meta.is_dir() && !duduclaw_memory::wiki_path::is_link_metadata(&meta) => return Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            _ => return Err(CapError::Unreadable),
        }
    }
    let org = duduclaw_core::org_store::load_for_write(home).map_err(|_| CapError::Unreadable)?;
    Ok(org.iter().any(|(_, entry)| entry.department == name))
}

fn set_cap(home: &Path, params: Value, ctx: &UserContext) -> Result<Value, TierRpcError> {
    // Omission must not silently clear a cap; only an explicit JSON null does.
    if params.get("level_id").is_none() { return Err(TierRpcError::InvalidCap); }
    let args: SetCap = serde_json::from_value(params).map_err(|_| TierRpcError::InvalidCap)?;
    let conn = config_commit::reserve_model_tier_caps(home)?;
    caps::write_model_tier_cap_in_transaction(&conn, ctx, args.scope, &args.subject, args.level_id.as_deref(), || {
        if let Some(id) = args.level_id.as_deref() {
            let raw = config_commit::read_regular_config(&home.join("config.toml")).map_err(|_| CapError::Unreadable)?;
            let config = ModelTierConfig::from_config_text(home, &raw).map_err(|_| CapError::Unreadable)?;
            if config.level_index(id).is_none() { return Err(CapError::UnknownLevel); }
            if args.scope == CapScope::Department && !department_exists(home, &conn, &args.subject)? {
                return Err(CapError::Invalid);
            }
        }
        Ok(())
    }).map_err(cap_error)?;
    conn.execute_batch("COMMIT").map_err(|_| TierRpcError::Store)?;
    Ok(json!({"success":true}))
}

fn read_caps(home: &Path, ctx: &UserContext, personal: bool, lang: Language) -> Result<Value, TierRpcError> {
    let conn = crate::review_evidence::audience::readonly_db(&home.join("users.db"))
        .map_err(|_| TierRpcError::CapsUnreadable)?;
    conn.execute_batch("BEGIN").map_err(|_| TierRpcError::CapsUnreadable)?;
    caps::require_cap_role(&conn, ctx, if personal { UserRole::Employee } else { UserRole::Admin }).map_err(cap_error)?;
    if !personal {
        return Ok(json!({"caps":caps::list_model_tier_caps(&conn).map_err(cap_error)?}));
    }
    caps::require_caps_table(&conn).map_err(cap_error)?;
    let member = if ctx.user_id == "system" {
        caps::MemberModelCaps { user_cap: None, department_cap: None }
    } else { caps::member_model_caps(&conn, &ctx.user_id).map_err(cap_error)? };
    let raw = config_commit::read_regular_config(&home.join("config.toml")).map_err(|_| TierRpcError::Unreadable)?;
    let config = ModelTierConfig::from_config_text(home, &raw).map_err(|_| TierRpcError::Unreadable)?;
    let effective_cap = member.effective_cap(|id| config.level_index(id)).map_err(cap_error)?;
    let value = response(&config, &config_commit::content_hash(&raw), lang);
    Ok(json!({"effective_cap":effective_cap, "levels":value["levels"], "seeded":config.seeded()}))
}

// Same presence-based markers as CLI ai_session_guard; gateway must not
// import duduclaw-cli. Dashboard provenance is the server-side boundary even
// when an employee removes its child-process environment variables.
const RESET_AI_MARKERS: &[&str] = &[
    duduclaw_core::ENV_AGENT_ID, duduclaw_core::ENV_AGENT_TOKEN, duduclaw_core::ENV_HOOK_TOKEN,
    duduclaw_core::ENV_TRUST_TURN_ID, duduclaw_core::ENV_TRUST_SESSION_ID,
    duduclaw_core::ENV_TURN_USER_MESSAGE_SEQ, duduclaw_core::ENV_TURN_USER_MESSAGE_AT,
    duduclaw_core::ENV_DISPATCH_SESSION, duduclaw_core::ENV_DISPATCH_RUN_ID,
    duduclaw_core::ENV_UPSTREAM_UNKNOWN, duduclaw_core::ENV_DELEGATION_SENDER,
    duduclaw_core::ENV_DELEGATION_ORIGIN, duduclaw_core::ENV_DELEGATION_DEPTH,
    duduclaw_core::ENV_HOP_DEPTH, duduclaw_core::ENV_REPLY_CHANNEL,
    duduclaw_core::ENV_REPLY_SENDER, duduclaw_core::ENV_ORIGIN_SESSION,
    duduclaw_core::ENV_TASK_ID, duduclaw_core::ENV_LANE, duduclaw_core::ENV_ON_BEHALF_OF,
    crate::on_behalf_of::context::ENV_CONTEXT, "DUDUCLAW_MCP_API_KEY", "DUDUCLAW_DATA_FILE_GUARD",
];

fn reset_actor(ctx: &UserContext, is_set: impl Fn(&str) -> bool) -> Result<(), TierRpcError> {
    if ctx.origin != duduclaw_auth::acl::ContextOrigin::DashboardSession || !ctx.is_admin()
        || ctx.user_id == "system" || ctx.member_key_id.is_some() || ctx.must_change_password
        || RESET_AI_MARKERS.iter().any(|key| is_set(key)) {
        return Err(TierRpcError::Permission);
    }
    Ok(())
}

fn reset_authority(home: &Path, ctx: &UserContext) -> Result<Value, TierRpcError> {
    reset_actor(ctx, |key| std::env::var_os(key).is_some())?;
    // Same lock order as tier publication. A reset must never clear its odd
    // fence while the publisher is between the two DB reservations.
    let _authority = duduclaw_core::authority_coordinator::AuthorityCoordinator::new(home).write()
        .map_err(|_| TierRpcError::Store)?;
    duduclaw_core::with_file_lock(&home.join("config.toml"), || Ok((|| {
        let mut conn = config_commit::reserve_model_tier_caps(home)?;
        let epoch = duduclaw_auth::model_tier_epoch::reset_in_transaction(&mut conn, ctx).map_err(cap_error)?;
        conn.execute_batch("COMMIT").map_err(|_| TierRpcError::Store)?;
        Ok(json!({"success":true, "incarnation":epoch.incarnation, "counter":epoch.counter}))
    })())).map_err(|_| TierRpcError::Store)?
}

fn execute(home: &Path, method: &str, params: Value, ctx: &UserContext) -> Result<Value, TierRpcError> {
    let role = minimum_role(method).ok_or(TierRpcError::Permission)?;
    fresh(home, ctx, role)?;
    let lang = Language::from_params(&params);
    match method {
        "model_tiers.set" => set(home, params, lang, || fresh(home, ctx, UserRole::Admin)),
        "model_tiers.caps.set" => set_cap(home, params, ctx),
        _ => {
            if !params.as_object().is_some_and(|p| p.keys().all(|k| k == "locale")) {
                return Err(TierRpcError::Invalid);
            }
            match method {
                "model_tiers.get" => get(home, lang),
                "model_tiers.authority.reset" => reset_authority(home, ctx),
                "model_tiers.caps.list" => read_caps(home, ctx, false, lang),
                "me.model_cap" => read_caps(home, ctx, true, lang),
                _ => Err(TierRpcError::Permission),
            }
        }
    }
}

impl MethodHandler {
    pub(crate) async fn handle_model_tiers_rpc(&self, method: &str, params: Value, ctx: &UserContext) -> WsFrame {
        let lang = Language::from_params(&params);
        let home = self.home_dir.clone();
        let ctx = ctx.clone();
        let method = method.to_owned();
        let result = tokio::task::spawn_blocking(move || execute(&home, &method, params, &ctx)).await;
        match result {
            Ok(Ok(value)) => WsFrame::ok_response("", value),
            Ok(Err(TierRpcError::AuthorityRecoveryRequired)) => WsFrame::Response {
                id: "".into(), ok: false, payload: None,
                error: Some(json!({"code":duduclaw_auth::model_tier_epoch::RECOVERY_CODE,
                    "message":TierRpcError::AuthorityRecoveryRequired.message(lang),
                    "recovery_action":duduclaw_auth::model_tier_epoch::RESET_ACTION})),
            },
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
        conn.execute_batch("CREATE TABLE model_tier_caps(scope TEXT, subject TEXT, level_id TEXT);
            CREATE TABLE auth_meta(key TEXT PRIMARY KEY, value INTEGER NOT NULL);
            INSERT INTO auth_meta VALUES('model_tier_authority_epoch',0);
            INSERT INTO auth_meta VALUES('isolation_policy_epoch',1);
            CREATE TABLE model_tier_authority(singleton INTEGER PRIMARY KEY, incarnation TEXT NOT NULL);
            INSERT INTO model_tier_authority VALUES(1,'0123456789abcdef0123456789abcdef');
            CREATE TABLE mfa_policy_state (id INTEGER PRIMARY KEY CHECK(id=1), enforced INTEGER NOT NULL, enforced_at INTEGER);
            INSERT INTO mfa_policy_state(id, enforced, enforced_at) VALUES (1, 0, NULL);").unwrap();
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
        let conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
        let epoch = duduclaw_auth::model_tier_epoch::read(&conn).unwrap();
        assert_eq!(get(home.path(), Language::Zh).unwrap()["seeded"], true);
        let saved = set(home.path(), request(home.path()), Language::Zh, || Ok(())).unwrap();
        assert!(duduclaw_auth::model_tier_epoch::read(&conn).unwrap().counter > epoch.counter);
        assert_eq!(saved["seeded"], false);
        let isolation_epoch: i64 = conn.query_row(
            "SELECT value FROM auth_meta WHERE key='isolation_policy_epoch'", [], |r| r.get(0)).unwrap();
        assert!(isolation_epoch > 1, "publication must durably invalidate isolation authority");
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
    fn tier_publication_invalidates_permit_and_generic_edit_is_refused() {
        let (home, _db, _admin, _manager, _member) = caps_home();
        let permit = crate::model_tier::require(home.path(), Some("agent"), "local:test",
            crate::model_tier::TierSite::Primary).unwrap();
        set(home.path(), request(home.path()), Language::Zh, || Ok(())).unwrap();
        assert_eq!(permit.revalidate(), Err(crate::model_tier::TierRefusal::CapsUnreadable));
        let raw = std::fs::read_to_string(home.path().join("config.toml")).unwrap();
        assert!(config_commit::commit_text_locked(&home.path().join("config.toml"),
            &config_commit::content_hash(&raw), "").is_err());
    }

    #[test]
    fn failed_tier_publication_stays_fenced_until_admin_reset() {
        let (home, _db, admin, _manager, _member) = caps_home();
        let conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
        let epoch = duduclaw_auth::model_tier_epoch::read(&conn).unwrap();
        let original = std::fs::read(home.path().join("config.toml")).unwrap();
        let calls = std::cell::Cell::new(0);
        assert_eq!(set(home.path(), request(home.path()), Language::Zh, || {
            calls.set(calls.get() + 1);
            if calls.get() == 2 { Err(TierRpcError::Permission) } else { Ok(()) }
        }).unwrap_err(), TierRpcError::Permission);
        assert_eq!(std::fs::read(home.path().join("config.toml")).unwrap(), original);
        assert!(duduclaw_auth::model_tier_epoch::read(&conn).is_err());
        assert_eq!(set(home.path(), request(home.path()), Language::Zh, || Ok(())), Err(TierRpcError::AuthorityRecoveryRequired));
        execute(home.path(), "model_tiers.authority.reset", json!({}), &admin).unwrap();
        let restored = duduclaw_auth::model_tier_epoch::read(&conn).unwrap();
        assert_ne!(restored.incarnation, epoch.incarnation);
        assert_eq!(restored.counter, 0);
        set(home.path(), request(home.path()), Language::Zh, || Ok(())).unwrap();
    }

    #[test]
    fn unreadable_epoch_refuses_tier_publication() {
        let home = home();
        let args = request(home.path());
        let original = std::fs::read(home.path().join("config.toml")).unwrap();
        let conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
        conn.execute("DELETE FROM auth_meta WHERE key='model_tier_authority_epoch'", []).unwrap();
        assert_eq!(set(home.path(), args, Language::Zh, || Ok(())).unwrap_err(), TierRpcError::AuthorityRecoveryRequired);
        assert_eq!(std::fs::read(home.path().join("config.toml")).unwrap(), original);
    }

    #[test]
    fn missing_and_malformed_caps_are_unreadable() {
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        let home = home();
        let config = ModelTierConfig::read(home.path()).unwrap();
        assert_eq!(check_caps(&conn, &config), Err(TierRpcError::CapsUnreadable));
        conn.execute_batch("CREATE VIEW model_tier_caps AS SELECT 'user' AS scope, 'basic' AS level_id;").unwrap();
        assert_eq!(check_caps(&conn, &config), Err(TierRpcError::CapsUnreadable));
        conn.execute_batch("DROP VIEW model_tier_caps; CREATE TABLE model_tier_caps(scope TEXT);").unwrap();
        assert_eq!(check_caps(&conn, &config), Err(TierRpcError::CapsUnreadable));
    }

    fn caps_home() -> (crate::fs_safe::GatewayTestHome, duduclaw_auth::UserDb, UserContext, UserContext, UserContext) {
        let home = crate::fs_safe::gateway_private_test_home();
        std::fs::write(home.path().join("config.toml"), "[general]\nname='test'\n").unwrap();
        let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let mut contexts = Vec::new();
        for (name, role) in [("admin", UserRole::Admin), ("manager", UserRole::Manager), ("member", UserRole::Employee)] {
            let user = db.create_user(&format!("{name}@test.invalid"), name, "test-password-123", role).unwrap();
            let mut ctx = db.live_user_context(&user.id).unwrap().unwrap();
            ctx.origin = duduclaw_auth::acl::ContextOrigin::DashboardSession;
            contexts.push(ctx);
        }
        let member = contexts.pop().unwrap();
        let manager = contexts.pop().unwrap();
        let admin = contexts.pop().unwrap();
        (home, db, admin, manager, member)
    }

    fn cap_request(subject: &str, level: Value) -> Value {
        json!({"scope":"user", "subject":subject, "level_id":level})
    }

    #[test]
    fn member_key_cannot_read_me_model_cap() {
        let (home, _db, _admin, _manager, mut member) = caps_home();
        assert_eq!(minimum_role("me.model_cap"), Some(UserRole::Employee));
        assert_eq!(super::super::member_contract::member_key_method("me.model_cap"), None);
        member.member_key_id = Some("key".into());
        assert_eq!(execute(home.path(), "me.model_cap", json!({}), &member), Err(TierRpcError::Permission));
        member.member_key_id = None;
        member.origin = duduclaw_auth::acl::ContextOrigin::MemberKey;
        assert_eq!(execute(home.path(), "me.model_cap", json!({}), &member), Err(TierRpcError::Permission));
    }

    #[test]
    fn non_admin_caps_set_rejected() {
        let (home, db, admin, manager, member) = caps_home();
        let args = cap_request(&member.user_id, json!("basic"));
        let generation = db.acl_generation().unwrap();
        for ctx in [&manager, &member] {
            assert_eq!(execute(home.path(), "model_tiers.caps.set", args.clone(), ctx), Err(TierRpcError::Permission));
            assert_eq!(execute(home.path(), "model_tiers.caps.list", json!({}), ctx), Err(TierRpcError::Permission));
        }
        assert_eq!(db.acl_generation().unwrap(), generation);
        execute(home.path(), "model_tiers.caps.set", args, &admin).unwrap();
        assert_eq!(db.list_model_tier_caps().unwrap()[0].level_id, "basic");
        assert_eq!(db.acl_generation().unwrap(), generation + 1);
    }

    #[test]
    fn caps_rpc_reports_stricter_ceiling_and_admin_exemption() {
        let (home, db, admin, _manager, member) = caps_home();
        db.set_department(&member.user_id, Some("sales")).unwrap();
        db.set_department(&admin.user_id, Some("sales")).unwrap();
        execute(home.path(), "model_tiers.caps.set", cap_request(&member.user_id, json!("advanced")), &admin).unwrap();
        execute(home.path(), "model_tiers.caps.set", json!({"scope":"department", "subject":"sales", "level_id":"basic"}), &admin).unwrap();
        let value = execute(home.path(), "me.model_cap", json!({"locale":"en"}), &member).unwrap();
        assert_eq!(value["effective_cap"], "basic");
        assert_eq!(value["levels"][0]["label"], "Basic");
        assert!(value.get("caps").is_none());
        assert!(execute(home.path(), "me.model_cap", json!({}), &admin).unwrap()["effective_cap"].is_null());
        assert_eq!(execute(home.path(), "model_tiers.caps.list", json!({}), &admin).unwrap()["caps"].as_array().unwrap().len(), 2);
        assert_eq!(execute(home.path(), "me.model_cap", json!({"user_id":admin.user_id}), &member), Err(TierRpcError::Invalid));
    }

    #[test]
    fn caps_set_validates_subject_level_and_explicit_null() {
        let (home, db, admin, _manager, member) = caps_home();
        for args in [cap_request(&member.user_id, json!("unknown")), cap_request("unknown-user", json!("basic")),
            json!({"scope":"unknown", "subject":member.user_id, "level_id":"basic"}),
            json!({"scope":"department", "subject":"unknown-department", "level_id":"basic"}),
            json!({"scope":"department", "subject":"../sales", "level_id":"basic"}),
            json!({"scope":"user", "subject":member.user_id}),
            json!({"scope":"user", "subject":member.user_id, "level_id":false})] {
            assert_eq!(execute(home.path(), "model_tiers.caps.set", args, &admin), Err(TierRpcError::InvalidCap));
        }
        execute(home.path(), "model_tiers.caps.set", cap_request(&member.user_id, json!("basic")), &admin).unwrap();
        execute(home.path(), "model_tiers.caps.set", cap_request(&member.user_id, Value::Null), &admin).unwrap();
        assert!(db.list_model_tier_caps().unwrap().is_empty());
        assert_eq!(db.query_audit_log(Some(&admin.user_id), Some("model_tier_cap_cleared"), 10).unwrap().len(), 1);
    }

    #[test]
    fn caps_rpc_fails_closed_on_unknown_level_bad_config_and_missing_table() {
        let (home, db, admin, _manager, member) = caps_home();
        // Simulate a dangling reference left by manual DB/config edits.
        db.set_model_tier_cap(&admin, CapScope::User, &member.user_id, "missing", || Ok(())).unwrap();
        assert_eq!(execute(home.path(), "me.model_cap", json!({}), &member), Err(TierRpcError::InvalidCap));
        db.clear_model_tier_cap(&admin, CapScope::User, &member.user_id).unwrap();
        std::fs::write(home.path().join("config.toml"), "[model_tiers]\nlevels='broken'\n").unwrap();
        assert_eq!(execute(home.path(), "me.model_cap", json!({}), &member), Err(TierRpcError::Unreadable));
        assert!(execute(home.path(), "model_tiers.caps.set", cap_request(&member.user_id, json!("basic")), &admin).is_err());
        let conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
        conn.execute_batch("DROP TABLE model_tier_caps").unwrap();
        assert_eq!(execute(home.path(), "model_tiers.caps.list", json!({}), &admin), Err(TierRpcError::CapsUnreadable));
        assert_eq!(execute(home.path(), "me.model_cap", json!({}), &member), Err(TierRpcError::CapsUnreadable));
    }

    #[test]
    fn cap_set_and_tier_publication_share_reservation() {
        let (home, db, admin, _manager, member) = caps_home();
        let conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
        conn.busy_timeout(std::time::Duration::ZERO).unwrap();
        db.set_model_tier_cap(&admin, CapScope::User, &member.user_id, "advanced", || {
            assert!(conn.execute_batch("BEGIN IMMEDIATE").is_err());
            Ok(())
        }).unwrap();
        let mut args = request(home.path());
        args["levels"].as_array_mut().unwrap().pop();
        args["assign"] = json!({});
        assert_eq!(execute(home.path(), "model_tiers.set", args, &admin),
            Err(TierRpcError::LevelInUse { users:1, departments:0 }));
        assert_eq!(execute(home.path(), "me.model_cap", json!({}), &member).unwrap()["effective_cap"], "advanced");
    }


    #[test]
    fn reset_restores_stuck_corrupt_missing_and_exhausted_authority_and_invalidates_permits() {
        use duduclaw_auth::model_tier_epoch::{read, RECOVERY_CODE, RESET_ACTION};
        use crate::model_tier::{require, TierRefusal, TierSite};
        for damage in [
            "UPDATE auth_meta SET value=1 WHERE key='model_tier_authority_epoch'",
            "UPDATE auth_meta SET value=9223372036854775807 WHERE key='model_tier_authority_epoch'",
            "UPDATE auth_meta SET value=9223372036854775806 WHERE key='model_tier_authority_epoch'",
            "UPDATE auth_meta SET value=-1 WHERE key='model_tier_authority_epoch'",
            "UPDATE auth_meta SET value='invalid' WHERE key='model_tier_authority_epoch'",
            "UPDATE auth_meta SET value=1.5 WHERE key='model_tier_authority_epoch'",
            "DELETE FROM auth_meta WHERE key='model_tier_authority_epoch'",
            "UPDATE model_tier_authority SET incarnation='invalid'",
            "UPDATE model_tier_authority SET incarnation=zeroblob(32)",
            "DELETE FROM model_tier_authority",
            "DROP TABLE model_tier_authority",
        ] {
            let (home, db, admin, _manager, _member) = caps_home();
            let old = require(home.path(), Some("agent"), "local:test", TierSite::Primary).unwrap();
            let before = old.epoch().unwrap().clone();
            let conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
            conn.execute_batch(damage).unwrap();
            assert!(old.revalidate().is_err(), "{damage}");
            if let Err(reason) = require(home.path(), Some("agent"), "local:test", TierSite::Primary) {
                assert_eq!(reason.code(), RECOVERY_CODE);
                assert_eq!(reason.recovery_action(), Some(RESET_ACTION));
            } else {
                // The last even value is readable, but cannot begin a save.
                assert!(damage.contains("9223372036854775806"));
            }
            // Recovery remains reachable after a gateway restart. Migration
            // preserves damage, while account authentication still works.
            drop(duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap());
            let result = execute(home.path(), RESET_ACTION, json!({}), &admin).unwrap();
            assert_eq!(result["counter"], 0);
            let after = read(&conn).unwrap();
            assert_ne!(after.incarnation, before.incarnation);
            assert_eq!(after.counter, 0);
            assert_eq!(old.revalidate(), Err(TierRefusal::CapsUnreadable));
            // Even replaying the old numerical counter cannot revive a permit.
            conn.execute("UPDATE auth_meta SET value=?1 WHERE key='model_tier_authority_epoch'",
                [before.counter as i64]).unwrap();
            assert_eq!(old.revalidate(), Err(TierRefusal::CapsUnreadable));
            require(home.path(), Some("agent"), "local:test", TierSite::Primary).unwrap().revalidate().unwrap();
            let audit = db.query_audit_log(Some(&admin.user_id), Some(RESET_ACTION), 10).unwrap();
            assert_eq!(audit.len(), 1);
            let detail: Value = serde_json::from_str(audit[0].detail.as_deref().unwrap()).unwrap();
            assert_eq!(detail["incarnation"], after.incarnation);
            assert_eq!(detail["counter"], 0);
        }
    }

    #[test]
    fn reset_refused_for_non_admin_member_keys_and_non_dashboard_origins() {
        use duduclaw_auth::{acl::ContextOrigin, model_tier_epoch};
        let (home, _db, admin, manager, member) = caps_home();
        assert_eq!(minimum_role(model_tier_epoch::RESET_ACTION), Some(UserRole::Admin));
        assert_eq!(super::super::dashboard_scope::minimum_role(model_tier_epoch::RESET_ACTION), Some(UserRole::Admin));
        assert!(super::super::member_contract::member_key_method(model_tier_epoch::RESET_ACTION).is_none());
        let mut conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
        let before = model_tier_epoch::read(&conn).unwrap();
        let mut callers = vec![manager, member, UserContext::admin_fallback()];
        let mut key = admin.clone();
        key.member_key_id = Some("key".into());
        callers.push(key);
        for origin in [ContextOrigin::MemberKey, ContextOrigin::Other, ContextOrigin::AdminToken] {
            let mut actor = admin.clone();
            actor.origin = origin;
            callers.push(actor);
        }
        for actor in callers {
            assert_eq!(execute(home.path(), model_tier_epoch::RESET_ACTION, json!({}), &actor), Err(TierRpcError::Permission));
            conn.execute_batch("BEGIN IMMEDIATE").unwrap();
            assert_eq!(model_tier_epoch::reset_in_transaction(&mut conn, &actor), Err(CapError::Permission));
            conn.execute_batch("COMMIT").unwrap();
            assert_eq!(model_tier_epoch::read(&conn).unwrap(), before);
        }
        // The connection may still claim Admin after its live role is revoked.
        conn.execute("UPDATE users SET role='employee' WHERE id=?1", [&admin.user_id]).unwrap();
        assert_eq!(execute(home.path(), model_tier_epoch::RESET_ACTION, json!({}), &admin), Err(TierRpcError::Permission));
    }

    #[test]
    fn reset_refuses_each_ai_session_marker_even_when_empty() {
        let (_home, _db, admin, _manager, _member) = caps_home();
        assert_eq!(reset_actor(&admin, |_| false), Ok(()));
        for marker in RESET_AI_MARKERS {
            // Presence, not value, is authoritative: an empty marker denies.
            assert_eq!(reset_actor(&admin, |key| key == *marker), Err(TierRpcError::Permission), "{marker}");
        }
    }

    #[test]
    fn reset_audit_failure_rolls_back_even_if_caller_commits() {
        use duduclaw_auth::model_tier_epoch;
        let (home, _db, admin, _manager, _member) = caps_home();
        let mut conn = rusqlite::Connection::open(home.path().join("users.db")).unwrap();
        let before = model_tier_epoch::read(&conn).unwrap();
        conn.execute_batch("CREATE TRIGGER refuse_tier_reset_audit BEFORE INSERT ON auth_audit_log
            WHEN NEW.action='model_tiers.authority.reset'
            BEGIN SELECT RAISE(ABORT,'audit unavailable'); END;
            BEGIN IMMEDIATE;").unwrap();
        assert!(model_tier_epoch::reset_in_transaction(&mut conn, &admin).is_err());
        conn.execute_batch("COMMIT").unwrap();
        assert_eq!(model_tier_epoch::read(&conn).unwrap(), before);
    }

}
