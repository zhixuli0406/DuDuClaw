use super::*;
use std::collections::BTreeMap;

const RESTAURANT: &str = include_str!("../../../../../templates/restaurant/agent.toml");

fn template() -> CompanyTemplate {
    let mut table: Table = crate::company_templates::project(RESTAURANT).unwrap().parse().unwrap();
    table["capabilities"].as_table_mut().unwrap().insert("allowed_tools".into(),
        strings(vec!["mcp__duduclaw__*".into(), "Read".into()]));
    CompanyTemplate {
        schema_version: 1, id: "restaurant".into(), revision: 1, premium: false,
        name: "Restaurant".into(), description: String::new(), soul_md: String::new(),
        contract_toml: String::new(), agent_toml: toml::to_string(&table).unwrap(),
        skills: BTreeMap::new(), disabled_skills: vec![], members: vec![], parent_index: None,
    }
}

fn context<'a>(template: &'a CompanyTemplate, kept: &'a [String]) -> PolicyContext<'a> {
    PolicyContext {
        template, opening_revision: 1, kept_permissions: kept, agent_name: "sc-01234567",
        display_name: "  小明的助理🦀  ", reports_to: Some("avatar-xiaoming"),
        account_pool: &[], monthly_limit_cents: DEFAULT_MONTHLY_LIMIT_CENTS,
    }
}

fn edit(template: &mut CompanyTemplate, update: impl FnOnce(&mut Table)) {
    let mut table: Table = template.agent_toml.parse().unwrap();
    update(&mut table);
    template.agent_toml = toml::to_string(&table).unwrap();
}

fn applied(ctx: &PolicyContext<'_>) -> Table {
    apply(ctx.template.agent_toml.parse().unwrap(), ctx).unwrap()
}

fn verify(table: &Table, ctx: &PolicyContext<'_>) -> Result<()> {
    verify_final(toml::to_string(table).unwrap(), ctx).map(|_| ())
}

#[test]
fn restaurant_projection_cannot_be_opened_with_unbounded_tools() {
    let mut t = template();
    t.agent_toml = crate::company_templates::project(RESTAURANT).unwrap();
    assert_eq!(assess(&t, &[]).refusals, vec![PolicyViolation::ToolsUnbounded]);
    assert_eq!(apply(t.agent_toml.parse().unwrap(), &context(&t, &[])),
        Err(PolicyViolation::ToolsUnbounded));
    edit(&mut t, |v| { v["capabilities"].as_table_mut().unwrap().remove("allowed_tools"); });
    assert_eq!(assess(&t, &[]).refusals, vec![PolicyViolation::ToolsUnbounded]);
}

#[test]
fn forced_flags_are_off_and_identity_is_system_generated() {
    let mut t = template();
    edit(&mut t, |table| {
        for (section, key) in &forced_off_fields() {
            section_mut(table, section).unwrap().insert((*key).into(), true.into());
        }
        let caps = section_mut(table, "capabilities").unwrap();
        caps.insert("auto_approve_install".into(), true.into());
        caps.insert("scoped_tools".into(), strings(vec!["Read".into()]));
        caps.insert("db_sources".into(), strings(vec!["crm".into()]));
        caps.insert("recipients".into(), strings(vec!["mail:ops@example.com".into()]));
        caps.insert("recipient_guard".into(), "off".into());
    });
    let ctx = context(&t, &[]);
    let out = applied(&ctx);
    for (section, key) in &forced_off_fields() { assert_eq!(out[*section][*key].as_bool(), Some(false)); }
    for key in KEEPABLE_PERMISSIONS { assert_eq!(out["permissions"][*key].as_bool(), Some(false)); }
    assert!(out["capabilities"].get("auto_approve_install").is_none());
    assert_eq!(out["capabilities"]["scoped_tools"], strings(vec!["Read".into()]));
    for key in ["db_sources", "recipients"] {
        assert_eq!(out["capabilities"][key], Value::Array(vec![]));
    }
    assert_eq!(out["capabilities"]["recipient_guard"].as_str(), Some("ask"));
    assert_eq!(out["permissions"]["allowed_channels"], Value::Array(vec![]));
    for (key, expected) in [
        ("role", "specialist"), ("department", ""), ("reports_to", "avatar-xiaoming"),
        ("name", "sc-01234567"), ("display_name", "小明的助理🦀"), ("trigger", "@小明的助理🦀"),
    ] { assert_eq!(out["agent"][key].as_str(), Some(expected)); }
    assert_eq!(verify(&out, &ctx), Ok(()));
}

#[test]
fn cli_bare_mode_is_forced_off_and_cannot_be_reenabled() {
    let mut t = template();
    edit(&mut t, |table| {
        section_mut(table, "prompt").unwrap().insert("cli_bare_mode".into(), true.into());
    });
    // Exercise the company-template projection that previously copied this grant.
    t.agent_toml = crate::company_templates::project(&t.agent_toml).unwrap();
    let assessment = assess(&t, &[]);
    assert!(assessment.eligible);
    assert!(assessment.forced_off.iter().any(|key| key == "prompt.cli_bare_mode"));
    let ctx = context(&t, &[]);
    let mut out = applied(&ctx);
    assert_eq!(out["prompt"]["cli_bare_mode"].as_bool(), Some(false));
    assert_eq!(verify(&out, &ctx), Ok(()));
    out["prompt"].as_table_mut().unwrap().insert("cli_bare_mode".into(), true.into());
    assert_eq!(verify(&out, &ctx), Err(PolicyViolation::InvalidPolicy));
}

#[test]
fn every_shared_admin_only_and_org_key_is_forced_or_rejected() {
    // Iterate the shared lists directly: a newly guarded key must fail closed
    // without requiring a corresponding edit to this policy's field list.
    for (name, key) in AGENT_SECURITY_KEYS.iter().flat_map(|(name, keys)| {
        keys.iter().map(move |key| (*name, *key))
    }).chain(AGENT_ORG_FIELDS.iter().map(|key| ("agent", *key))) {
        let (hostile, safe): (Value, Option<Value>) = match (name, key) {
            ("prompt", "cli_bare_mode") => (true.into(), Some(false.into())),
            ("agent", "name") => ("admin".into(), Some("sc-01234567".into())),
            ("agent", "role") => ("main".into(), Some("specialist".into())),
            ("agent", "status") => ("archived".into(), Some("active".into())),
            ("agent", "reports_to") => ("admin".into(), Some("avatar-xiaoming".into())),
            ("agent", "department") => ("sales".into(), Some("".into())),
            ("model", "account_pool") => (strings(vec!["admin".into()]), Some(strings(vec![]))),
            ("prompt", "reply_language") | ("memory", "language") => ("en".into(), None),
            _ => ("admin-only-value".into(), None),
        };
        let mut t = template();
        edit(&mut t, |table| {
            section_mut(table, name).unwrap().insert(key.into(), hostile.clone());
        });
        let ctx = context(&t, &[]);
        if let Some(safe) = safe {
            assert!(assess(&t, &[]).eligible, "{name}.{key}");
            let out = applied(&ctx);
            assert_eq!(out[name][key], safe, "{name}.{key}");
            assert_eq!(verify(&out, &ctx), Ok(()));
        } else {
            let table: Table = t.agent_toml.parse().unwrap();
            assert_eq!(reject_unsupported_authority(&table), Err(PolicyViolation::InvalidPolicy));
            assert!(!assess(&t, &[]).eligible, "{name}.{key}");
            assert_eq!(apply(table, &ctx), Err(PolicyViolation::InvalidPolicy));
        }
        // Even a key rejected at template admission cannot be injected later.
        let clean = template();
        let ctx = context(&clean, &[]);
        let mut out = applied(&ctx);
        section_mut(&mut out, name).unwrap().insert(key.into(), hostile);
        assert_eq!(verify(&out, &ctx), Err(PolicyViolation::InvalidPolicy), "{name}.{key}");
    }
}

#[test]
fn verified_artifact_owns_exact_bytes_and_revision_bindings() {
    let t = template();
    let ctx = context(&t, &[]);
    let serialized = toml::to_string(&applied(&ctx)).unwrap();
    let text = format!("# Keep these exact bytes.\n{serialized}\n");
    let original = text.clone();
    let verified = verify_final(text, &ctx).unwrap();
    assert_eq!(verified.content(), original);
    assert_eq!(verified.digest(), format!("{:x}", Sha256::digest(original.as_bytes())));
    assert_eq!(verified.template_id(), t.id);
    assert_eq!(verified.template_revision(), t.revision);
    assert_eq!(verified.opening_revision(), ctx.opening_revision);
    let again = verify_final(original.clone(), &ctx).unwrap();
    assert_eq!(verified.context_digest(), again.context_digest());
    assert_eq!(verified.digest(), again.digest());
    let reserialized = verify_final(serialized, &ctx).unwrap();
    assert_ne!(verified.digest(), reserialized.digest());
    assert_eq!(verified.context_digest(), reserialized.context_digest());

    // A later opening/template revision can produce identical bytes, but must
    // never reuse the earlier context binding.
    let mut newer = t.clone();
    newer.revision += 1;
    let mut changed = context(&newer, &[]);
    let result = verify_final(original.clone(), &changed).unwrap();
    assert_eq!(result.template_revision(), newer.revision);
    assert_ne!(result.context_digest(), verified.context_digest());
    changed = context(&t, &[]);
    changed.opening_revision += 1;
    let result = verify_final(original.clone(), &changed).unwrap();
    assert_eq!(result.opening_revision(), changed.opening_revision);
    assert_ne!(result.context_digest(), verified.context_digest());
    for revision in [0, -1] {
        changed.opening_revision = revision;
        assert!(verify_final(original.clone(), &changed).is_err());
    }
}

#[test]
fn verified_context_digest_binds_all_trusted_inputs() {
    let t = template();
    let ctx = context(&t, &[]);
    let original = verify_final(toml::to_string(&applied(&ctx)).unwrap(), &ctx).unwrap();
    let pool = vec!["company-account".into()];
    let kept = vec!["can_schedule_tasks".into()];
    for case in 0..8 {
        let mut t = t.clone();
        if case == 0 { t.id = "another-template".into(); }
        if case == 1 { t.agent_toml.push_str("\n# Same policy, different source.\n"); }
        let mut ctx = context(&t, &[]);
        match case {
            2 => ctx.kept_permissions = &kept,
            3 => ctx.agent_name = "another-agent",
            4 => ctx.display_name = "Another display name",
            5 => ctx.reports_to = None,
            6 => ctx.account_pool = &pool,
            7 => ctx.monthly_limit_cents = 500,
            _ => {},
        }
        let changed = verify_final(toml::to_string(&applied(&ctx)).unwrap(), &ctx).unwrap();
        assert_ne!(changed.context_digest(), original.context_digest(), "case {case}");
    }
}

#[test]
fn final_artifact_enforces_company_template_byte_cap() {
    let t = template();
    let ctx = context(&t, &[]);
    let mut text = toml::to_string(&applied(&ctx)).unwrap();
    assert!(text.len() < MAX_TEXT);
    text.push_str(&" ".repeat(MAX_TEXT - text.len()));
    let verified = verify_final(text.clone(), &ctx).unwrap();
    assert_eq!(verified.content().len(), MAX_TEXT);
    text.push(' ');
    assert!(verify_final(text, &ctx).is_err());
    let mut unicode = toml::to_string(&applied(&ctx)).unwrap();
    unicode.push_str("\n# ");
    unicode.push_str(&"明".repeat((MAX_TEXT - unicode.len()) / 3 + 1));
    assert!(unicode.chars().count() < MAX_TEXT);
    assert!(unicode.len() > MAX_TEXT);
    assert!(verify_final(unicode, &ctx).is_err());
}

#[test]
fn native_sandbox_is_preserved_and_cannot_be_disabled_or_removed() {
    for native_sandbox in [None, Some(false), Some(true)] {
        let mut t = template();
        edit(&mut t, |table| {
            let caps = section_mut(table, "capabilities").unwrap();
            caps.remove("native_sandbox");
            if let Some(enabled) = native_sandbox {
                caps.insert("native_sandbox".into(), enabled.into());
            }
        });
        let assessment = assess(&t, &[]);
        assert!(assessment.eligible);
        assert!(!assessment.forced_off.iter().any(|key| key == "capabilities.native_sandbox"));
        let ctx = context(&t, &[]);
        let out = applied(&ctx);
        assert_eq!(out["capabilities"].get("native_sandbox").and_then(Value::as_bool), native_sandbox);
        assert_eq!(verify(&out, &ctx), Ok(()));
        if native_sandbox == Some(true) {
            for replacement in [None, Some(false)] {
                let mut tampered = out.clone();
                let caps = section_mut(&mut tampered, "capabilities").unwrap();
                caps.remove("native_sandbox");
                if let Some(enabled) = replacement {
                    caps.insert("native_sandbox".into(), enabled.into());
                }
                assert_eq!(verify(&tampered, &ctx), Err(PolicyViolation::InvalidPolicy));
            }
        }
    }
}

#[test]
fn scoped_tool_restrictions_are_preserved_and_cannot_be_cleared_or_removed() {
    for scoped_tools in [None, Some(vec![]), Some(vec!["Read".into(), "mcp__duduclaw__*".into()])] {
        let mut t = template();
        let expected = scoped_tools.map(strings);
        edit(&mut t, |table| {
            let caps = section_mut(table, "capabilities").unwrap();
            caps.remove("scoped_tools");
            if let Some(value) = &expected {
                caps.insert("scoped_tools".into(), value.clone());
            }
        });
        let ctx = context(&t, &[]);
        let out = applied(&ctx);
        assert_eq!(out["capabilities"].get("scoped_tools"), expected.as_ref());
        assert_eq!(verify(&out, &ctx), Ok(()));
        if expected.as_ref().and_then(Value::as_array).is_some_and(|tools| !tools.is_empty()) {
            for replacement in [None, Some(strings(vec![])), Some(strings(vec!["Read".into()]))] {
                let mut tampered = out.clone();
                let caps = section_mut(&mut tampered, "capabilities").unwrap();
                caps.remove("scoped_tools");
                if let Some(value) = replacement {
                    caps.insert("scoped_tools".into(), value);
                }
                assert_eq!(verify(&tampered, &ctx), Err(PolicyViolation::InvalidPolicy));
            }
        }
    }
}

#[test]
fn kept_permissions_are_an_intersection_not_a_grant() {
    let t = template();
    let kept = vec!["can_schedule_tasks".into(), "can_modify_own_soul".into()];
    let out = applied(&context(&t, &kept));
    assert_eq!(out["permissions"]["can_schedule_tasks"].as_bool(), Some(true));
    for key in ["can_modify_own_soul", "can_send_cross_agent", "can_modify_own_skills"] {
        assert_eq!(out["permissions"][key].as_bool(), Some(false));
    }
    let mut missing = t.clone();
    edit(&mut missing, |v| { v.remove("permissions"); });
    let out = applied(&context(&missing, &kept));
    for key in KEEPABLE_PERMISSIONS { assert_eq!(out["permissions"][*key].as_bool(), Some(false)); }
}

#[test]
fn unknown_or_forced_off_kept_permissions_are_refused() {
    let t = template();
    for key in ["can_create_agents", "system_operator", "future_permission", "can_schedule_tasks "] {
        let kept = vec![key.into()];
        assert!(!assess(&t, &kept).eligible);
        assert!(apply(t.agent_toml.parse().unwrap(), &context(&t, &kept)).is_err());
    }
}

#[test]
fn all_admin_tools_and_disabled_permission_tools_are_denied() {
    let mut t = template();
    edit(&mut t, |v| {
        v["capabilities"].as_table_mut().unwrap().insert("denied_tools".into(),
            strings(vec!["Read".into(), "mcp__other__private_*".into()]));
    });
    for kept in [vec![], KEEPABLE_PERMISSIONS.iter().map(|s| (*s).to_owned()).collect()] {
        let ctx = context(&t, &kept);
        let out = applied(&ctx);
        let denied = string_list(section(&out, "capabilities").unwrap(), "denied_tools").unwrap();
        assert!(denied.iter().any(|name| name == "Read"));
        assert!(denied.iter().any(|name| name == "mcp__other__private_*"));
        let mut admin_count = 0;
        for tool in duduclaw_core::mcp_tool_defs::tools() {
            if tool_requires_scope(tool.name) == Some(Scope::Admin) {
                admin_count += 1;
                let qualified = format!("mcp__duduclaw__{}", tool.name);
                assert!(denied.iter().any(|name| name == &qualified), "{}", tool.name);
                // Removing any Admin denial must fail, including new registry entries.
                let mut tampered = out.clone();
                tampered["capabilities"].as_table_mut().unwrap().insert("denied_tools".into(),
                    strings(denied.iter().filter(|name| *name != &qualified).cloned().collect()));
                assert!(verify(&tampered, &ctx).is_err(), "{}", tool.name);
            }
        }
        assert!(admin_count > 0);
        for (tool, flag) in PERMISSION_GATED_TOOLS {
            if out["permissions"][*flag].as_bool() != Some(true) {
                assert!(denied.iter().any(|name| name == &format!("mcp__duduclaw__{tool}")));
            }
        }
    }
}

#[test]
fn kept_non_admin_permission_tools_are_not_needlessly_denied() {
    let t = template();
    let kept = vec!["can_send_cross_agent".into(), "can_schedule_tasks".into()];
    let out = applied(&context(&t, &kept));
    let denied = string_list(section(&out, "capabilities").unwrap(), "denied_tools").unwrap();
    assert_eq!(tool_requires_scope("team_handoff"), Some(Scope::TeamHandoff));
    assert!(!denied.iter().any(|name| name == "mcp__duduclaw__team_handoff"));
    assert!(denied.iter().any(|name| name == "mcp__duduclaw__send_to_agent"));
}

#[test]
fn final_artifact_refuses_channels_placement_and_every_forced_flag() {
    let t = template();
    let ctx = context(&t, &[]);
    let out = applied(&ctx);
    for key in FORBIDDEN_SECTIONS {
        let mut tampered = out.clone();
        tampered.insert((*key).into(), Value::Table(Table::new()));
        assert_eq!(verify(&tampered, &ctx), Err(PolicyViolation::InvalidPolicy));
    }
    for (key, value) in [
        ("department", "sales"), ("reports_to", "someone-elses-avatar"),
        ("role", "main"), ("trigger", "@admin"),
    ] {
        let mut tampered = out.clone();
        tampered["agent"].as_table_mut().unwrap().insert(key.into(), value.into());
        assert!(verify(&tampered, &ctx).is_err());
    }
    for (section, key) in &forced_off_fields() {
        let mut tampered = out.clone();
        tampered[*section].as_table_mut().unwrap().insert((*key).into(), true.into());
        assert!(verify(&tampered, &ctx).is_err());
    }
    assert!(verify_final("not valid TOML [".into(), &ctx).is_err());
    assert!(verify_final(String::new(), &ctx).is_err());
}

#[test]
fn final_artifact_cannot_drop_or_widen_template_restrictions() {
    let mut t = template();
    edit(&mut t, |v| {
        let caps = section_mut(v, "capabilities").unwrap();
        caps.insert("approval_required_tools".into(), strings(vec!["Read".into()]));
        caps.insert("action_rules".into(), Value::Array(vec![Value::Table(Table::from_iter([
            ("tool".into(), "Read".into()), ("verdict".into(), "block".into()),
        ]))]));
    });
    let ctx = context(&t, &[]);
    let out = applied(&ctx);
    for key in ["approval_required_tools", "action_rules", "allowed_tools", "denied_tools"] {
        let mut tampered = out.clone();
        tampered["capabilities"].as_table_mut().unwrap().insert(key.into(), Value::Array(vec![]));
        assert!(verify(&tampered, &ctx).is_err(), "{key}");
    }
    let mut proposal: Table = t.agent_toml.parse().unwrap();
    proposal["capabilities"].as_table_mut().unwrap().insert("allowed_tools".into(), strings(vec!["*".into()]));
    assert!(apply(proposal, &ctx).is_err());
}

#[test]
fn malformed_values_fail_before_they_can_be_overwritten() {
    for (section, key, value) in [
        ("capabilities", "allowed_tools", Value::Array(vec!["Read".into(), 1.into()])),
        ("capabilities", "denied_tools", 1.into()),
        ("capabilities", "system_operator", "yes".into()),
        ("prompt", "cli_bare_mode", "true".into()),
        ("capabilities", "auto_approve_install", Value::Array(vec![])),
        ("capabilities", "grant_ttl_secs", "forever".into()),
        ("capabilities", "action_rules", "invalid".into()),
        ("capabilities", "recipient_guard", "unknown".into()),
        ("capabilities", "recipients", Value::Array(vec![1.into()])),
        ("permissions", "can_create_agents", "true".into()),
        ("permissions", "future_permission", Value::Array(vec![])),
        ("capabilities", "future_capability", false.into()),
        ("runtime", "provider", Value::Array(vec![])),
        ("budget", "monthly_limit_cents", (-1).into()),
    ] {
        let mut t = template();
        edit(&mut t, |v| { section_mut(v, section).unwrap().insert(key.into(), value); });
        assert!(!assess(&t, &[]).eligible, "{section}.{key}");
        assert!(apply(t.agent_toml.parse().unwrap(), &context(&t, &[])).is_err(), "{section}.{key}");
    }
    for source in ["", "[", "capabilities = false"] {
        let mut t = template();
        t.agent_toml = source.into();
        assert!(!assess(&t, &[]).eligible);
    }
}

#[test]
fn premium_team_and_invalid_metadata_are_unavailable() {
    for kind in 0..5 {
        let mut t = template();
        match kind {
            0 => t.premium = true,
            1 => t.members.push(template()),
            2 => t.parent_index = Some(0),
            3 => t.revision = 0,
            _ => t.schema_version = 2,
        }
        assert_eq!(assess(&t, &[]).refusals, vec![PolicyViolation::TemplateUnavailable]);
        assert!(apply(t.agent_toml.parse().unwrap(), &context(&t, &[])).is_err());
    }
}

#[test]
fn monthly_budget_uses_the_stricter_nonzero_cap_and_preserves_other_fields() {
    for (template_limit, setting, expected) in [
        (2000, 1000, 1000), (500, 1000, 500), (0, 1000, 1000),
        (500, 0, 500), (0, 0, 0),
    ] {
        let mut t = template();
        edit(&mut t, |v| {
            v["budget"].as_table_mut().unwrap().insert("monthly_limit_cents".into(), template_limit.into());
        });
        let mut ctx = context(&t, &[]);
        ctx.monthly_limit_cents = setting;
        let out = applied(&ctx);
        assert_eq!(out["budget"]["monthly_limit_cents"].as_integer(), Some(expected));
        assert_eq!(out["budget"]["warn_threshold_percent"].as_integer(), Some(80));
        assert_eq!(out["budget"]["hard_stop"].as_bool(), Some(false));
        assert_eq!(assess_with_monthly_limit(&t, &[], setting).budget_monthly_limit_cents,
            Some(expected as u64));
        let mut tampered = out.clone();
        tampered["budget"].as_table_mut().unwrap().insert("monthly_limit_cents".into(), 9000.into());
        assert!(verify(&tampered, &ctx).is_err());
    }
    let mut t = template();
    edit(&mut t, |v| { v.remove("budget"); });
    let out = applied(&context(&t, &[]));
    assert_eq!(out["budget"]["monthly_limit_cents"].as_integer(), Some(1000));
    assert_eq!(out["budget"]["hard_stop"].as_bool(), Some(true));
}

#[test]
fn account_pool_and_avatar_are_bound_to_the_context() {
    let t = template();
    let pool = vec!["company-account".into()];
    let mut ctx = context(&t, &[]);
    ctx.reports_to = None;
    ctx.account_pool = &pool;
    let out = applied(&ctx);
    assert_eq!(out["agent"]["reports_to"].as_str(), Some(""));
    assert_eq!(out["model"]["account_pool"], strings(pool.clone()));
    assert!(verify(&out, &ctx).is_ok());
    ctx.reports_to = Some("new-avatar");
    assert!(verify(&out, &ctx).is_err());
    ctx.reports_to = None;
    ctx.account_pool = &[];
    assert!(verify(&out, &ctx).is_err());
}

#[test]
fn invalid_context_is_refused_and_unicode_limit_counts_characters() {
    let t = template();
    let long = "明".repeat(64);
    let mut ctx = context(&t, &[]);
    ctx.display_name = &long;
    assert!(apply(t.agent_toml.parse().unwrap(), &ctx).is_ok());
    let too_long = "明".repeat(65);
    for name in ["", " \t ", "bad\nname", too_long.as_str()] {
        ctx.display_name = name;
        assert!(apply(t.agent_toml.parse().unwrap(), &ctx).is_err());
    }
    ctx.display_name = "Valid";
    ctx.monthly_limit_cents = u64::MAX;
    assert!(apply(t.agent_toml.parse().unwrap(), &ctx).is_err());
    ctx.monthly_limit_cents = 1000;
    ctx.reports_to = Some(ctx.agent_name);
    assert!(apply(t.agent_toml.parse().unwrap(), &ctx).is_err());
}

#[test]
fn assessment_and_verification_are_deterministic_and_do_not_mutate_the_source() {
    let t = template();
    let before = t.agent_toml.clone();
    let ctx = context(&t, &[]);
    assert_eq!(assess(&t, &[]), assess(&t, &[]));
    let out = applied(&ctx);
    assert_eq!(out, applied(&ctx));
    assert_eq!(verify(&out, &ctx), Ok(()));
    assert_eq!(before, t.agent_toml);
    let assessment = assess(&t, &[]);
    for (section, key) in &forced_off_fields() {
        assert!(assessment.forced_off.iter().any(|name| name == &format!("{section}.{key}")));
    }
    assert_eq!(assessment.forced_denied_tools_count,
        forced_denied_tools(out["permissions"].as_table().unwrap()).len());
}

#[test]
fn final_artifact_refuses_reintroduced_grants_and_missing_explicit_denials() {
    let t = template();
    let ctx = context(&t, &[]);
    let out = applied(&ctx);
    for (section, key, value) in [
        ("capabilities", "db_sources", strings(vec!["crm".into()])),
        ("capabilities", "recipients", strings(vec!["mail:ops@example.com".into()])),
        ("capabilities", "recipient_guard", "off".into()),
        ("capabilities", "scoped_tools", strings(vec!["Read".into()])),
        ("capabilities", "auto_approve_install", false.into()),
        ("permissions", "can_schedule_tasks", true.into()),
        ("permissions", "allowed_channels", strings(vec!["line".into()])),
    ] {
        let mut tampered = out.clone();
        tampered[section].as_table_mut().unwrap().insert(key.into(), value);
        assert!(verify(&tampered, &ctx).is_err(), "{section}.{key}");
    }
    for (section, key) in &forced_off_fields() {
        let mut tampered = out.clone();
        tampered[*section].as_table_mut().unwrap().remove(*key);
        assert!(verify(&tampered, &ctx).is_err(), "missing {section}.{key}");
    }
}

#[test]
fn self_create_update_accepts_explicit_default_native_sandbox() {
    let t = template();
    let ctx = context(&t, &[]);
    let before = applied(&ctx);
    assert!(before["capabilities"].get("native_sandbox").is_none());
    assert!(!duduclaw_core::types::CapabilitiesConfig::default().native_sandbox);
    let mut after = before.clone();
    section_mut(&mut after, "capabilities").unwrap().insert("native_sandbox".into(), false.into());
    // Raw TOML differs, but the effective authority remains false -> false.
    assert_ne!(before, after);
    assert!(update::verify_update(&before, &mut after, &ctx).is_ok());
}

#[test]
fn self_create_update_refuses_widening_and_rechecks_template_ceiling() {
    let mut t = template();
    edit(&mut t, |table| {
        let caps = section_mut(table, "capabilities").unwrap();
        // The restaurant template omits native_sandbox (effective false).
        // Start with real restrictions so these edits actually widen authority.
        caps.insert("native_sandbox".into(), true.into());
        caps.insert("scoped_tools".into(), strings(vec!["Read".into()]));
    });
    let ctx = context(&t, &[]);
    let before = applied(&ctx);
    assert_eq!(before["capabilities"]["native_sandbox"].as_bool(), Some(true));
    for (section_name, key, value) in [
        ("permissions", "can_create_agents", true.into()),
        ("permissions", "can_send_cross_agent", true.into()),
        ("permissions", "can_schedule_tasks", true.into()),
        ("permissions", "can_modify_own_skills", true.into()),
        ("permissions", "can_modify_own_soul", true.into()),
        ("capabilities", "allowed_tools", strings(vec!["*".into()])),
        ("capabilities", "allowed_tools", strings(vec![])),
        ("capabilities", "denied_tools", strings(vec![])),
        ("capabilities", "system_operator", true.into()),
        ("capabilities", "native_sandbox", false.into()),
        ("capabilities", "scoped_tools", strings(vec![])),
        ("capabilities", "scoped_tools", strings(vec!["Write".into()])),
        ("budget", "monthly_limit_cents", 0.into()),
        ("budget", "monthly_limit_cents", 1001.into()),
        ("budget", "hard_stop", false.into()),
    ] {
        let mut after = before.clone();
        section_mut(&mut after, section_name).unwrap().insert(key.into(), value);
        if after == before { continue; }
        assert!(update::verify_update(&before, &mut after, &ctx).is_err(), "{section_name}.{key}");
    }
    let mut drifted = before.clone();
    section_mut(&mut drifted, "capabilities").unwrap().insert("allowed_tools".into(), strings(vec!["*".into()]));
    assert!(update::verify_update(&drifted, &mut drifted.clone(), &ctx).is_err(),
        "an unchanged but wider stored config must still fail the template ceiling");
    for key in ["native_sandbox", "scoped_tools"] {
        let mut wider = before.clone();
        section_mut(&mut wider, "capabilities").unwrap().remove(key);
        assert!(update::verify_update(&before, &mut wider.clone(), &ctx).is_err(), "removed {key}");
        assert!(update::verify_update(&wider, &mut wider.clone(), &ctx).is_err(), "template {key}");
    }
    let mut narrower = before.clone();
    section_mut(&mut narrower, "capabilities").unwrap()
        .insert("scoped_tools".into(), strings(vec!["Read".into(), "Write".into()]));
    assert!(update::verify_update(&before, &mut narrower, &ctx).is_ok());
}

#[test]
fn self_create_update_allows_narrowing_and_installs_permission_tool_denials() {
    let mut t = template();
    edit(&mut t, |table| {
        section_mut(table, "permissions").unwrap().insert("can_send_cross_agent".into(), true.into());
    });
    let kept = vec!["can_send_cross_agent".into()];
    let pool = vec!["first".into(), "second".into()];
    let mut ctx = context(&t, &kept);
    ctx.account_pool = &pool;
    let before = applied(&ctx);
    let mut after = before.clone();
    section_mut(&mut after, "permissions").unwrap().insert("can_send_cross_agent".into(), false.into());
    section_mut(&mut after, "model").unwrap().insert("account_pool".into(), strings(vec!["first".into()]));
    section_mut(&mut after, "capabilities").unwrap().insert("allowed_tools".into(), strings(vec!["Read".into()]));
    section_mut(&mut after, "budget").unwrap().insert("monthly_limit_cents".into(), 100.into());
    let mut denied = string_list(section(&after, "capabilities").unwrap(), "denied_tools").unwrap();
    denied.push("Write".into());
    section_mut(&mut after, "capabilities").unwrap().insert("denied_tools".into(), strings(denied));
    update::verify_update(&before, &mut after, &ctx).unwrap();
    let denied = string_list(section(&after, "capabilities").unwrap(), "denied_tools").unwrap();
    let permissions = section(&after, "permissions").unwrap().unwrap();
    assert!(forced_denied_tools(permissions).iter().all(|tool| denied.contains(tool)));
    for pool in [vec![], vec!["first".into(), "third".into()]] {
        let mut wider = after.clone();
        section_mut(&mut wider, "model").unwrap().insert("account_pool".into(), strings(pool));
        assert!(update::verify_update(&after, &mut wider, &ctx).is_err());
    }
    let mut wider = after.clone();
    section_mut(&mut wider, "budget").unwrap().insert("monthly_limit_cents".into(), 200.into());
    assert!(update::verify_update(&after, &mut wider, &ctx).is_err(), "still below template is not enough");
}
