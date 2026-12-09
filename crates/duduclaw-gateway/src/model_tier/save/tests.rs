use super::*;
use crate::model_tier::parity_tests::Fixture;
use crate::agent_files::external::{write_file, ExternalBaseline, ExternalFile};

fn write(f: &Fixture, user: &str, source: &'static str, text: &str) -> Result<(), String> {
    write_file(f.path(), "worker", ExternalFile::AgentToml, source, user,
        ExternalBaseline::Accept, |_| Ok(text.into())).map(|_| ())
}
fn current(f: &Fixture) -> String {
    std::fs::read_to_string(f.path().join("agents/worker/agent.toml")).unwrap()
}
fn refusal(result: Result<(), String>) -> SaveRefusal {
    let error = result.unwrap_err();
    SaveRefusal::decode(&error).unwrap_or_else(|| panic!("expected closed tier refusal: {error}"))
}

#[test]
fn missing_users_db_allows_save_and_creation_without_creating_it() {
    let home = tempfile::tempdir().unwrap();
    let text = "[model]\npreferred='unknown'\n";
    check_text(home.path(), "worker", "", text).unwrap().revalidate().unwrap();
    check_create(home.path(), "worker", None, text).unwrap();
    assert!(!home.path().join("users.db").exists());
    assert!(check_create(home.path(), "worker", Some("member"), text).is_err());
    assert!(!home.path().join("users.db").exists());

    let permit = check_text(home.path(), "worker", "", text).unwrap();
    std::fs::write(home.path().join("users.db"), "not a database").unwrap();
    assert!(permit.revalidate().is_err());
    assert!(check_text(home.path(), "worker", "", text).is_err());
    assert!(check_create(home.path(), "worker", None, text).is_err());
}

#[test]
fn preset_binding_without_users_db_is_allowed_but_corruption_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("agents/worker");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("agent.toml"), "[agent]\nname='worker'\n").unwrap();
    let preset = duduclaw_core::preset::preset_dir(home.path(), "tier-test");
    std::fs::create_dir_all(&preset).unwrap();
    std::fs::write(preset.join("preset.toml"), "[preset]\nversion='1'\n[model]\npreferred='unknown'\n").unwrap();
    bindings::bind(home.path(), "worker", &dir, "tier-test", "admin", "test").unwrap();
    assert!(!home.path().join("users.db").exists());
    bindings::unbind(home.path(), "worker", "admin", "test").unwrap();
    assert!(!home.path().join("users.db").exists());
    std::fs::write(home.path().join("users.db"), "not a database").unwrap();
    assert!(bindings::bind(home.path(), "worker", &dir, "tier-test", "admin", "test").is_err());
    assert!(duduclaw_core::preset::load_bindings_checked(home.path()).unwrap().get("worker").is_none());
}

#[test]
fn every_model_field_is_checked_on_the_final_artifact() {
    let f = Fixture::new();
    let before = current(&f);
    for extra in ["fallback='expensive'", "fallbacks=['cheap','expensive']", "utility='expensive'",
        "standard='expensive'", "\n[team.roles.planner]\nmodel='expensive'",
        "\n[team.roles.utility]\nmodel='expensive'"] {
        let error = refusal(write(&f, "admin", "raw_editor", &format!("{before}\n{extra}\n")));
        assert_eq!(error.refusal.code(), "model_tier_exceeded", "{extra}");
        assert_eq!(current(&f), before);
    }
}

#[test]
fn runtime_fallbacks_check_selected_catalog_models() {
    let f = Fixture::new();
    let before = current(&f);
    for selection in ["fallback='codex'", "fallbacks=['codex']"] {
        let after = before.replace("provider='claude'", &format!("provider='claude'\n{selection}"));
        let error = refusal(write(&f, "admin", "raw_editor", &after));
        assert_eq!(error.refusal.code(), "model_tier_exceeded");
        assert!(error.field.starts_with("runtime.fallback"));
        assert_eq!(current(&f), before);
    }
}

#[test]
fn runtime_fallbacks_check_discovered_models() {
    let f = Fixture::new();
    let before = current(&f);
    let mut cache = serde_json::json!({
        "fetched_at": chrono::Utc::now().to_rfc3339(),
        "providers": {
            "grok": {
                "source": "cli_catalog", "fetched_at": chrono::Utc::now().to_rfc3339(),
                "models": [{ "id": "grok-4.7", "label": "Grok", "provider": "grok", "priority": 1 }]
            }
        }
    });
    for selection in ["fallback='grok'", "fallbacks=['grok']"] {
        let after = before.replace("provider='claude'", &format!("provider='claude'\n{selection}"));
        cache["providers"]["grok"]["models"][0]["id"] = "grok-4.1-fast".into();
        std::fs::write(f.path().join("runtime_models.json"), cache.to_string()).unwrap();
        check_text(f.path(), "worker", &before, &after).unwrap().revalidate().unwrap();

        cache["providers"]["grok"]["models"][0]["id"] = "grok-4.7".into();
        std::fs::write(f.path().join("runtime_models.json"), cache.to_string()).unwrap();
        let error = refusal(write(&f, "admin", "raw_editor", &after));
        assert_eq!(error.refusal.code(), "model_tier_exceeded");
        assert!(error.field.starts_with("runtime.fallback"));
        assert_eq!(current(&f), before);
    }
}

#[test]
fn raw_editor_and_admin_ai_share_the_writer_gate() {
    let f = Fixture::new();
    let before = current(&f);
    let after = before.replace("claude-haiku-4-5", "expensive");
    // The proposal adapter calls the same writer after its own snapshot checks.
    for source in ["agents.update", "config.raw.set", "restore", "mcp.agent_update"] {
        assert_eq!(refusal(write(&f, "admin", source, &after)).refusal.code(), "model_tier_exceeded");
        assert_eq!(current(&f), before);
    }
}

#[test]
fn within_cap_saves() {
    let f = Fixture::new();
    let after = current(&f).replace("claude-haiku-4-5", "cheap");
    write(&f, "member", "agents.update", &after).unwrap();
    assert_eq!(current(&f), after);
}

#[test]
fn existing_over_cap_config_not_rewritten() {
    let f = Fixture::new();
    let before = current(&f).replace("claude-haiku-4-5", "expensive");
    std::fs::write(f.path().join("agents/worker/agent.toml"), &before).unwrap();
    let after = before.replace("status='active'", "status='active'\nicon='new'");
    write(&f, "member", "agents.update", &after).unwrap();
    assert_eq!(current(&f), after);
    assert!(current(&f).contains("preferred='expensive'"));
}

#[test]
fn unreadable_tier_state_refuses_without_writing() {
    for corrupt in ["config", "caps"] {
        let f = Fixture::new();
        let before = current(&f);
        if corrupt == "config" {
            std::fs::write(f.path().join("config.toml"), "[broken").unwrap();
        } else {
            rusqlite::Connection::open(f.path().join("users.db")).unwrap()
                .execute_batch("DROP TABLE model_tier_caps;").unwrap();
        }
        let error = refusal(write(&f, "admin", "agents.update", &before.replace("claude-haiku-4-5", "cheap")));
        assert_ne!(error.refusal.code(), "model_tier_exceeded");
        assert_eq!(current(&f), before);
    }
}

#[test]
fn malformed_selectors_cannot_become_uncapped_defaults() {
    let f = Fixture::new();
    let before = current(&f);
    for extra in ["fallbacks='cheap'", "utility=1", "\n[team.roles]\nplanner=1"] {
        assert!(check_text(f.path(), "worker", &before, &format!("{before}\n{extra}")).is_err());
    }
}

#[test]
fn save_permit_rejects_changed_authority() {
    let f = Fixture::new();
    let permit = check_save(f.path(), "worker", &[("model.preferred", "cheap")]).unwrap();
    let db = duduclaw_auth::UserDb::new(&f.path().join("users.db")).unwrap();
    db.clear_model_tier_cap(&duduclaw_auth::UserContext::admin_fallback(),
        duduclaw_auth::model_tier_caps::CapScope::User, "member").unwrap();
    assert_eq!(permit.revalidate().unwrap_err().refusal, TierRefusal::CapsUnreadable);
}

#[test]
fn self_create_over_cap_rejected() {
    let f = Fixture::new();
    let conn = rusqlite::Connection::open(f.path().join("users.db")).unwrap();
    let tx = conn.unchecked_transaction().unwrap();
    // The new id deliberately has no binding yet.
    let error = check_create_in(f.path(), &tx, "new-member-ai", Some("member"),
        "[model]\npreferred='expensive'\n").unwrap_err();
    assert_eq!(error.refusal.code(), "model_tier_exceeded");
    assert!(!f.path().join("agents/new-member-ai").exists());
}

#[test]
fn avatar_create_over_cap_rejected() {
    let f = Fixture::new();
    assert_eq!(check_create(f.path(), "new-avatar", Some("member"),
        "[model]\npreferred='expensive'\n").unwrap_err().refusal.code(), "model_tier_exceeded");
    check_create(f.path(), "new-avatar", Some("member"), "[model]\npreferred='cheap'\n").unwrap();
}

#[test]
fn missing_prospective_owner_refuses_creation() {
    let f = Fixture::new();
    assert_eq!(check_create(f.path(), "new-avatar", Some("missing"),
        "[model]\npreferred='cheap'\n").unwrap_err().refusal, TierRefusal::CapsUnreadable);
}

#[test]
fn refusal_has_closed_code_field_and_three_languages_without_audience() {
    let f = Fixture::new();
    let error = check_save(f.path(), "worker", &[("model.preferred", "expensive")]).err().unwrap();
    let payload = error.payload();
    assert_eq!(payload["code"], "model_tier_exceeded");
    assert_eq!(payload["field"], "model.preferred");
    assert!(payload.get("cap").is_none());
    for language in ["zh-TW", "en", "ja-JP"] {
        assert!(!payload["messages"][language].as_str().unwrap().is_empty());
    }
    assert_ne!(payload["messages"]["en"], payload["messages"]["zh-TW"]);
    let crate::protocol::WsFrame::Response { error: Some(frame), .. } =
        crate::protocol::WsFrame::error_response("", &error.encode()) else { panic!("response") };
    assert_eq!(frame, payload);
    assert!(SaveRefusal::decode("model_tier_save:{\"refusal\":\"allow\",\"field\":\"model\"}").is_none());
}

#[test]
fn clearing_override_checks_the_model_exposed_by_the_preset() {
    let f = Fixture::new();
    let default = crate::runtime_config::default_preferred_model(RuntimeType::Claude).unwrap();
    let config_path = f.path().join("config.toml");
    let mut config: toml::Table = std::fs::read_to_string(&config_path).unwrap().parse().unwrap();
    config["model_tiers"]["assign"].as_table_mut().unwrap().insert(default.clone(), "basic".into());
    std::fs::write(&config_path, toml::to_string(&config).unwrap()).unwrap();
    let before = current(&f).replace("claude-haiku-4-5", &default);
    std::fs::write(f.path().join("agents/worker/agent.toml"), &before).unwrap();
    let dir = duduclaw_core::preset::preset_dir(f.path(), "tier-test");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("preset.toml"), "[preset]\nversion='1'\n[model]\npreferred='expensive'\n").unwrap();
    crate::model_tier::save::bindings::fixture_bind(f.path(), "worker", &f.path().join("agents/worker"),
        "tier-test", "test", "fixture").unwrap();
    let mut after: toml::Table = before.parse().unwrap();
    after["model"].as_table_mut().unwrap().remove("preferred");
    let error = refusal(write(&f, "admin", "raw_editor", &toml::to_string(&after).unwrap()));
    assert_eq!(error.refusal.code(), "model_tier_exceeded");
    assert_eq!(current(&f), before);
}

#[test]
fn role_runtime_only_checks_the_substituted_model() {
    let f = Fixture::new();
    let before = current(&f).replace("claude-haiku-4-5", "sonnet");
    std::fs::write(f.path().join("agents/worker/agent.toml"), &before).unwrap();
    let after = format!("{before}\n[team.roles.planner]\nruntime='codex'\n");
    let error = refusal(write(&f, "admin", "raw_editor", &after));
    assert_eq!(error.refusal.code(), "model_tier_exceeded");
    assert_eq!(error.field, "team.roles.planner.model.selected");
    assert_eq!(current(&f), before);
}

#[test]
fn global_team_models_honor_each_owner_and_local_overrides() {
    let f = Fixture::new();
    let path = f.path().join("config.toml");
    let before = std::fs::read_to_string(&path).unwrap();
    let after = format!("{before}\n[team.roles.planner]\nruntime='claude'\nmodel='expensive'\n");
    let error = refusal(crate::handlers::config_commit::commit_text_locked(&path,
        &crate::handlers::config_commit::content_hash(&before), &after));
    assert_eq!(error.refusal.code(), "model_tier_exceeded");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    let own = format!("{}\n[team.roles.planner]\nruntime='claude'\nmodel='cheap'\n", current(&f));
    std::fs::write(f.path().join("agents/worker/agent.toml"), own).unwrap();
    check_global_text(f.path(), &before, &after).unwrap().revalidate().unwrap();
}

#[test]
fn generic_config_commit_cannot_bypass_the_agent_writer() {
    let f = Fixture::new();
    let before = current(&f);
    let after = before.replace("claude-haiku-4-5", "expensive");
    let error = refusal(crate::handlers::config_commit::commit_text_locked(
        &f.path().join("agents/worker/agent.toml"),
        &crate::handlers::config_commit::content_hash(&before), &after));
    assert_eq!(error.refusal.code(), "model_tier_exceeded");
    assert_eq!(current(&f), before);
}

#[test]
fn save_permit_rejects_replaced_authority_incarnation() {
    let f = Fixture::new();
    let permit = check_save(f.path(), "worker", &[("model.preferred", "cheap")]).unwrap();
    let conn = rusqlite::Connection::open(f.path().join("users.db")).unwrap();
    let current: String = conn.query_row("SELECT incarnation FROM model_tier_authority", [], |r| r.get(0)).unwrap();
    let next = if current == "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" {
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
    } else { "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" };
    conn.execute("UPDATE model_tier_authority SET incarnation=?1", [next]).unwrap();
    assert_eq!(permit.revalidate().unwrap_err().refusal, TierRefusal::CapsUnreadable);
}

#[test]
fn prospective_owner_and_existing_owners_use_the_strictest_cap() {
    let f = Fixture::new();
    let db = duduclaw_auth::UserDb::new(&f.path().join("users.db")).unwrap();
    let admin = db.create_user("tier-admin@test.invalid", "Admin", "password123", duduclaw_auth::UserRole::Admin).unwrap();
    // An Admin prospective Owner cannot erase the employee's existing ceiling.
    assert_eq!(check_create(f.path(), "worker", Some(&admin.id),
        "[model]\npreferred='expensive'\n").unwrap_err().refusal.code(), "model_tier_exceeded");
    // M5: a new AI with only an Admin Owner is exempt.
    check_create(f.path(), "admin-ai", Some(&admin.id), "[model]\npreferred='expensive'\n").unwrap();
}

#[test]
fn utility_substitution_cannot_hide_a_higher_tier() {
    let f = Fixture::new();
    let before = current(&f).replace("provider='claude'", "provider='codex'")
        .replace("claude-haiku-4-5", "gpt-5.4");
    // The legacy primary is already over cap. Only the changed utility is
    // checked; its cheap Claude selector would execute as Codex's default.
    let after = format!("{before}\nutility='sonnet'\n");
    let error = check_text(f.path(), "worker", &before, &after).err().unwrap();
    assert_eq!(error.refusal.code(), "model_tier_exceeded");
    assert_eq!(error.field, "model.utility.selected");
}

#[test]
fn creation_rechecks_the_exact_staged_artifact() {
    let f = Fixture::new();
    let path = f.path().join("staged.toml");
    let expected = "[model]\npreferred='cheap'\n";
    std::fs::write(&path, expected).unwrap();
    assert_eq!(staged_text(&path, expected).unwrap(), expected);
    std::fs::write(&path, "[model]\npreferred='expensive'\n").unwrap();
    assert_eq!(staged_text(&path, expected).unwrap_err().refusal, TierRefusal::ConfigUnreadable);
}

#[test]
fn allowed_preset_does_not_check_an_unused_raw_default() {
    let f = Fixture::new();
    let dir = duduclaw_core::preset::preset_dir(f.path(), "tier-test");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("preset.toml"), "[preset]\nversion='1'\n[model]\npreferred='cheap'\n").unwrap();
    crate::model_tier::save::bindings::fixture_bind(f.path(), "worker", &f.path().join("agents/worker"),
        "tier-test", "test", "fixture").unwrap();
    let before = current(&f);
    let mut after: toml::Table = before.parse().unwrap();
    after["model"].as_table_mut().unwrap().remove("preferred");
    check_text(f.path(), "worker", &before, &toml::to_string(&after).unwrap()).unwrap().revalidate().unwrap();
}

fn binding_fixture(f: &Fixture, model: &str) -> std::path::PathBuf {
    let dir = duduclaw_core::preset::preset_dir(f.path(), "tier-test");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("preset.toml"), format!("[preset]\nversion='1'\n[model]\npreferred='{model}'\n")).unwrap();
    let mut table: toml::Table = current(f).parse().unwrap();
    table["model"].as_table_mut().unwrap().remove("preferred");
    std::fs::write(f.path().join("agents/worker/agent.toml"), toml::to_string(&table).unwrap()).unwrap();
    f.path().join("agents/worker")
}

#[test]
fn binding_over_ceiling_preset_is_refused_without_publication() {
    let f = Fixture::new();
    let dir = binding_fixture(&f, "expensive");
    let path = duduclaw_core::preset::bindings_path(f.path());
    let result = crate::model_tier::save::bindings::bind(f.path(), "worker", &dir, "tier-test", "admin", "test");
    assert!(result.unwrap_err().to_string().contains("ExceededRedacted"));
    assert!(!path.exists());
}

#[test]
fn unbind_exposing_over_ceiling_default_is_refused() {
    let f = Fixture::new();
    let dir = binding_fixture(&f, "cheap");
    // Without a preset, the underlying Claude default is above the member's
    // ceiling. Explicit per-agent values override presets, so the removed
    // binding must be tested with the actual default that resolution exposes.
    let default = crate::runtime_config::default_preferred_model(RuntimeType::Claude).unwrap();
    let path = f.path().join("config.toml");
    let mut config: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
    config["model_tiers"]["assign"].as_table_mut().unwrap().insert(default, "advanced".into());
    std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    crate::model_tier::save::bindings::bind(f.path(), "worker", &dir, "tier-test", "admin", "test").unwrap();
    let path = duduclaw_core::preset::bindings_path(f.path());
    let before = std::fs::read_to_string(&path).unwrap();
    let error = crate::model_tier::save::bindings::unbind(f.path(), "worker", "admin", "test").unwrap_err();
    assert_eq!(SaveRefusal::decode(&error.to_string()).unwrap().refusal.code(), "model_tier_exceeded");
    assert_eq!(std::fs::read_to_string(path).unwrap(), before);
}

#[test]
fn preset_binding_and_unbinding_within_ceiling_succeed() {
    let f = Fixture::new();
    let dir = binding_fixture(&f, "cheap");
    let default = crate::runtime_config::default_preferred_model(RuntimeType::Claude).unwrap();
    let path = f.path().join("config.toml");
    let mut config: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
    config["model_tiers"]["assign"].as_table_mut().unwrap().insert(default, "basic".into());
    std::fs::write(path, toml::to_string(&config).unwrap()).unwrap();
    crate::model_tier::save::bindings::bind(f.path(), "worker", &dir, "tier-test", "admin", "test").unwrap();
    assert!(duduclaw_core::preset::load_bindings_checked(f.path()).unwrap().get("worker").is_some());
    crate::model_tier::save::bindings::unbind(f.path(), "worker", "admin", "test").unwrap();
    assert!(duduclaw_core::preset::load_bindings_checked(f.path()).unwrap().get("worker").is_none());
}

#[test]
fn corrupt_binding_store_is_not_rebuilt_or_published() {
    let f = Fixture::new();
    let dir = binding_fixture(&f, "cheap");
    let path = duduclaw_core::preset::bindings_path(f.path());
    std::fs::write(&path, "broken = [").unwrap();
    assert!(crate::model_tier::save::bindings::bind(f.path(), "worker", &dir, "tier-test", "admin", "test").is_err());
    assert_eq!(std::fs::read_to_string(path).unwrap(), "broken = [");
}

#[test]
fn generic_config_commit_cannot_publish_preset_bindings() {
    let f = Fixture::new();
    let path = duduclaw_core::preset::bindings_path(f.path());
    assert!(crate::handlers::config_commit::commit_text_locked(&path,
        &crate::handlers::config_commit::content_hash(""), "schema = 1\n").is_err());
    assert!(!path.exists());
}

#[tokio::test]
async fn refusal_details_are_limited_to_admin_or_the_limiting_member() {
    use duduclaw_auth::{UserContext, UserDb, UserRole, AccessLevel, model_tier_caps::CapScope};
    let f = Fixture::new();
    let db = UserDb::new(&f.path().join("users.db")).unwrap();
    let other = db.create_user("other-owner@test.invalid", "Other", "password123", UserRole::Employee).unwrap();
    db.bind_agent(&other.id, "worker", AccessLevel::Owner).unwrap();
    db.set_model_tier_cap(&UserContext::admin_fallback(), CapScope::User, &other.id, "advanced", || Ok(())).unwrap();
    let other = db.live_user_context(&other.id).unwrap().unwrap();
    let own = db.live_user_context("member").unwrap().unwrap();
    let viewer = db.create_user("tier-viewer@test.invalid", "Viewer", "password123", UserRole::Employee).unwrap();
    db.bind_agent(&viewer.id, "worker", AccessLevel::Viewer).unwrap();
    db.set_model_tier_cap(&UserContext::admin_fallback(), CapScope::User, &viewer.id, "basic", || Ok(())).unwrap();
    let viewer = db.live_user_context(&viewer.id).unwrap().unwrap();
    let error = check_save(f.path(), "worker", &[("model.preferred", "expensive")]).err().unwrap();
    for caller in [None, Some(&other), Some(&viewer)] {
        let check = async {
            let payload = error.payload();
            assert!(payload.get("cap").is_none());
            assert!(payload.get("level").is_none());
            for value in [serde_json::to_string(&payload).unwrap(), error.encode(), error.refusal.to_string(),
                serde_json::to_string(&error).unwrap()] {
                for secret in ["basic", "advanced", "基本", "進階"] { assert!(!value.contains(secret), "{value}"); }
            }
        };
        if let Some(caller) = caller { super::super::disclosure::scope(f.path(), caller, Some("worker"), check).await; }
        else { check.await; }
    }
    for caller in [own, UserContext::admin_fallback()] {
        super::super::disclosure::scope(f.path(), &caller, Some("worker"), async {
            let payload = error.payload();
            assert_eq!(payload["cap"]["id"], "basic");
            assert_eq!(payload["level"]["id"], "advanced");
            assert!(error.refusal.user_text(Some("en")).contains("limit:"));
        }).await;
    }
}

#[test]
fn stale_save_permit_cannot_enter_publication_callback() {
    let f = Fixture::new();
    let permit = check_save(f.path(), "worker", &[("model.preferred", "cheap")]).unwrap();
    let db = duduclaw_auth::UserDb::new(&f.path().join("users.db")).unwrap();
    db.clear_model_tier_cap(&duduclaw_auth::UserContext::admin_fallback(),
        duduclaw_auth::model_tier_caps::CapScope::User, "member").unwrap();
    let mut published = false;
    assert!(publish(&permit, || { published = true; Ok(()) }).is_err());
    assert!(!published);
}

#[tokio::test]
async fn refusal_audience_survives_blocking_save_worker() {
    let f = Fixture::new();
    let home = f.path().to_owned();
    super::super::disclosure::scope(f.path(), &duduclaw_auth::UserContext::admin_fallback(), Some("worker"), async {
        let encoded = super::super::disclosure::spawn_blocking(move || {
            check_save(&home, "worker", &[("model.preferred", "expensive")]).err().unwrap().encode()
        }).await.unwrap();
        let payload = SaveRefusal::decode(&encoded).unwrap().payload();
        assert_eq!(payload["cap"]["id"], "basic");
    }).await;
}

#[test]
fn unbind_removes_the_entry_and_records_history() {
    let f = Fixture::new();
    let dir = binding_fixture(&f, "cheap");
    bindings::fixture_bind(f.path(), "worker", &dir, "tier-test", "tester", "test").unwrap();
    let removed = bindings::fixture_unbind(f.path(), "worker", "tester", "cleanup").unwrap();
    assert!(removed.is_some());
    assert!(duduclaw_core::preset::load_bindings(f.path()).get("worker").is_none());
    let history = std::fs::read_to_string(duduclaw_core::preset::bindings_history_path(f.path())).unwrap();
    assert_eq!(history.lines().count(), 2, "one bind + one unbind entry");
}

#[test]
fn binding_publication_advances_isolation_epoch() {
    let f = Fixture::new();
    let connection = rusqlite::Connection::open(f.path().join("users.db")).unwrap();
    let epoch = || connection.query_row("SELECT value FROM auth_meta WHERE key='isolation_policy_epoch'", [],
        |row| row.get::<_, i64>(0)).unwrap();
    let before = epoch();
    bindings::unbind(f.path(), "worker", "admin", "test").unwrap();
    assert_eq!(epoch(), before + 1);
}
