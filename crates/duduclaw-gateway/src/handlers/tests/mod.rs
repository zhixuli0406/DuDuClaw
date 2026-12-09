//! Split out of the pre-split `handlers.rs` (P12b). Pure movement.

#[allow(unused_imports)]
use super::*;

mod known_mcp_scopes_tests;
mod native_resume_settings_tests;
mod employee_health_rpc_tests;
mod transcription_config_tests;
mod knowledge_dashboard_rpc_tests;
mod knowledge_agent_tab_tests;
mod has_api_key_configured_tests;
mod doctor_repair_hint_tests;
mod edition_rpc_gate_table_tests;
mod must_change_password_gate_tests;
mod users_change_email_tests;
mod member_contract_tests;
mod live_acl_tests;
mod team_callable_rpc_tests;
mod team_history_rpc_tests;
mod member_key_history_tests;
mod computer_team_rpc_tests;
mod computer_watch_link_tests;
mod team_rpc_tests;
mod dashboard_reports_tests;
mod assign_schedule_rpc_tests;
mod skill_assign_rpc_tests;
mod data_file_guard_field_tests;
mod evolution_v3_dashboard_tests;
mod goal_task_settle_verb_tests;
mod bind_addr_validation_tests;
mod skill_source_url_tests;
mod mcp_manifest_tests;
mod marketplace_env_install_tests;
mod outfit_tests;
mod redaction_config_tests;
mod redaction_consistency_tests;
mod redaction_status_tests;
mod redaction_rpc_tests;
mod avatar_validation_tests;
mod archive_restore_tests;
mod agents_remove_org_store_tests;
mod agent_seats_persona_tests;
mod license_sync_rpc_tests;
mod migrate_validation_tests;
mod skill_synthesis_config_tests;
mod autopilot_validation_tests;
mod odoo_test_params_tests;
mod p1_config_helper_tests;
mod p2_dashboard_config_tests;
mod chat_history_row_content_and_artifact_tests;
mod runs_tests;
mod timeline_tests;
mod skills_install_scan_tests;
mod skills_manage_rpc_tests;
mod d6_curation_tests;
mod channels_add_enc_only_tests;
mod channels_test_rpc_tests;
mod channels_config_access_rpc_tests;
mod canvas_rpc_tests;
mod agents_avatar_rpc_tests;
mod identity_dashboard_tests;
mod topology_rpc_tests;
mod skills_share_tests;
mod os_native_page_tests;
mod wp5c_auto_page_rpc_tests;
mod google_credentials_display_tests;
mod odoo_credentials_display_tests;
// WP-S (v1.68.0)
mod wps_settings_fixes_tests;
mod wp15_memory_split_tests;
mod memory_decay_viz_tests;
mod delegation_admin_rpc_tests;
mod agents_create_reserved_name_tests;
mod agents_create_name_collision_tests;
mod task_forward_model_switch_tests;
mod resident_sensing_dashboard_tests;
mod goal_contract_freeze_tests;
mod goal_continue_tests;
mod wp_h1_mask_sensitive_fields_tests;
mod accounts_add_tests;
mod wp7g_batch2_tail_tests;
mod device_rpc_tests;
mod system_settings_rpc_tests;
mod power_local_dispatch_tests;
mod db_source_capability_tests;
mod runtime_deprecation_tests;
mod agents_inspect_sandbox_tests;
mod knowledge_quarantine_decide_tests;
mod v168_config_rpc_tests;
mod permission_history_rpc_tests;
mod agent_channels_rpc_tests;
mod agent_files_rpc_tests;
mod org_change_rpc_tests;
mod org_change_reach_tests;
mod agents_pause_binding_tests;
mod agent_files_skill_tests;
mod responsibilities_rpc_tests;

mod reseller_boundary_tests;

mod product_policy_tests;

mod subscription_risk_gate_tests;
mod credential_protection_rpc_tests;
mod google_identity_rpc_tests;
mod google_personal_rpc_tests;

mod runtime_model_alignment_tests;

mod egress_shadow_rpc_tests;

mod tool_pruning_rpc_tests;

mod main_agent_rpc_tests;

mod agents_main_commit_tests;

mod mcp_oauth_grants_rpc_tests;
mod templates_library_tests;
mod cron_scoped_rpc_tests;
mod dashboard_scope_tests;
mod status_tokens_rpc_tests;
mod member_keys_rpc_tests;
mod mcp_keys_rpc_tests;

mod skill_trust_rpc_tests;
mod odoo_member_rpc_tests;
mod dept_grant_matrix_tests;
mod dept_grants_rpc_tests;
mod main_access_rpc_tests;
mod google_drive_write_rpc_tests;

mod self_create_admin_tests;
mod self_create_member_tests;
