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
fn refusal_has_closed_code_field_cap_and_three_languages() {
    let f = Fixture::new();
    let error = check_save(f.path(), "worker", &[("model.preferred", "expensive")]).err().unwrap();
    let payload = error.payload();
    assert_eq!(payload["code"], "model_tier_exceeded");
    assert_eq!(payload["field"], "model.preferred");
    assert_eq!(payload["cap"]["id"], "basic");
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
    duduclaw_core::preset::bind(f.path(), "worker", &f.path().join("agents/worker"),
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
    duduclaw_core::preset::bind(f.path(), "worker", &f.path().join("agents/worker"),
        "tier-test", "test", "fixture").unwrap();
    let before = current(&f);
    let mut after: toml::Table = before.parse().unwrap();
    after["model"].as_table_mut().unwrap().remove("preferred");
    check_text(f.path(), "worker", &before, &toml::to_string(&after).unwrap()).unwrap().revalidate().unwrap();
}
