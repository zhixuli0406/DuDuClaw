//! Reviewed model-writer inventory. Each edge must remain in production code;
//! comments, string literals and test-only calls cannot satisfy the contract.
use crate::model_tier::parity_tests::{functions, production_tokens, sequence};
use std::path::Path;

#[test]
fn model_tier_save_parity() {
    let gateway = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let cli = gateway.join("../../duduclaw-cli/src");
    // Cover the public entry points and every hop to their final-artifact sink.
    // All model selectors (preferred, singular/list fallbacks, runtime chain,
    // utility and team roles) share these sinks; tests exercise their values.
    let gateway_edges = [
        ("handlers/agents_update.rs", "agents_update_inner", "apply_agent_v168_keys"),
        ("handlers/agents_update_v168.rs", "apply_agent_v168_keys", "apply_advanced_kv"),
        ("handlers/agents_update.rs", "agents_update_inner", "update_agent_toml_as_within"),
        ("handlers/agents_ops.rs", "update_agent_toml_as_within", "update_agent_toml_edit_expected"),
        ("channel_reply/mod.rs", "update_agent_toml_edit_expected", "update_agent_toml_edit_within"),
        ("channel_reply/mod.rs", "update_agent_toml_edit_within", "commit_within"),
        ("agent_files/writer.rs", "commit_within", "commit_within_policy"),
        ("agent_files/writer.rs", "commit_within_policy", "commit_locked_inner"),
        ("agent_files/writer.rs", "commit_locked_inner", "check_text"),
        ("agent_files/writer.rs", "commit_locked_inner", "revalidate"),
        ("agent_files/writer.rs", "commit_locked_inner", "publish"),
        ("model_tier/save/bindings.rs", "bind", "check"),
        ("model_tier/save/bindings.rs", "bind", "bind_inner"),
        ("model_tier/save/bindings.rs", "bind_inner", "mutate_bindings"),
        ("model_tier/save/bindings.rs", "unbind", "check"),
        ("model_tier/save/bindings.rs", "unbind", "unbind_inner"),
        ("model_tier/save/bindings.rs", "unbind_inner", "mutate_bindings"),
        ("model_tier/save/bindings.rs", "mutate_bindings", "publish_bindings"),
        ("model_tier/save/bindings.rs", "write_atomic", "revalidate"),
        ("model_tier/save.rs", "publish", "revalidate"),
        ("model_tier/save/bindings.rs", "check", "check_save"),
        ("handlers/config_raw_rpc.rs", "config_raw_set_inner", "commit_within"),
        ("agent_files/flow.rs", "apply", "commit"),
        ("agent_files/writer.rs", "commit", "commit_within"),
        ("admin_ai/execute.rs", "execute_once_inner", "agents_update_inner"),
        ("handlers/config_commit.rs", "commit_rendered_inner_authorized", "check_text"),
        ("handlers/config_commit.rs", "commit_rendered_inner_authorized", "check_global_text"),
        ("handlers/config_commit.rs", "commit_rendered_inner_authorized", "revalidate"),
        ("product_policy.rs", "validate_write", "check_text"),
        ("product_policy.rs", "validate_write", "check_global_text"),
        ("handlers/agents_create.rs", "create_agent_files", "create_agent_files_inner"),
        ("handlers/agents_create.rs", "create_agent_files_inner", "check_create"),
        ("handlers/agents_create.rs", "create_agent_files_inner", "check_create_in"),
        ("handlers/templates_create.rs", "create_template_with_skills_inner", "check_create"),
        ("handlers/templates_create.rs", "create_template_with_skills_inner", "check_create_in"),
        ("handlers/self_create_member_rpc.rs", "handle_self_create_member", "create_member_employee"),
        ("member_self_create/create.rs", "create_member_employee", "create_member_after_attempt"),
        ("member_self_create/create.rs", "create_member_after_attempt", "create_template_with_skills_inner"),
        ("handlers/templates_create.rs", "create_template_with_skills_inner", "publish_self_create_template"),
        ("handlers/templates_create.rs", "publish_self_create_template", "check_create_in"),
        ("agent_files/external.rs", "edit_agent_toml_guarded_within", "write_file_guarded"),
        ("agent_files/external.rs", "write_file_guarded", "commit_locked_with_lifecycle_within"),
        ("agent_files/writer.rs", "commit_locked_with_lifecycle_within", "commit_locked_inner"),
    ];
    let mut missing = Vec::new();
    for (root, edges) in [(&gateway, gateway_edges.as_slice()), (&cli, &[
        ("mcp/agent_update.rs", "handle_agent_update", "edit_agent_toml_guarded_within"),
        ("lib.rs", "cmd_agent_create", "cmd_preset_bind"),
        ("preset_cmd.rs", "cmd_preset_bind", "bind"),
        ("preset_cmd.rs", "cmd_preset_unbind", "unbind"),
    ][..])] {
        for (file, function, callee) in edges {
            let source = std::fs::read_to_string(root.join(file)).unwrap();
            let tokens = production_tokens(&source);
            if !functions(&tokens).iter().any(|(name, body)| name.as_str() == *function
                && sequence(body, &[*callee, "("])) {
                missing.push(format!("{file}::{function} -> {callee}"));
            }
        }
    }
    assert!(missing.is_empty(), "model-writing paths lost their shared save gate: {missing:?}");
}

#[test]
fn binding_publication_is_sealed_in_the_save_gate() {
    let core = production_tokens(include_str!("../../../../duduclaw-core/src/preset.rs"));
    assert!(!functions(&core).iter().any(|(name, _)| matches!(name.as_str(), "bind" | "unbind" | "mutate_bindings" | "publish_bindings")));
    assert!(!core.iter().any(|token| token == "BindingSavePermit"));
    let gate = production_tokens(include_str!("bindings.rs"));
    assert!(!sequence(&gate, &["pub", "enum", "BindingPermit"]));
    assert!(!sequence(&gate, &["pub", "fn", "check"]));
    assert!(!gate.iter().any(|token| token == "Fixture" || token == "fixture_bind" || token == "fixture_unbind"));
    for (name, body) in functions(&gate) {
        if sequence(body, &["BindingPermit", ":", ":", "Checked", "("]) {
            assert_eq!(name, "check", "only the save gate may mint binding permits");
        }
    }
}
