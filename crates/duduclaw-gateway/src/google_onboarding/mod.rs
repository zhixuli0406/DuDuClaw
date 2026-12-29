//! DuDuClaw v1.90.0 (RM-247 WP1) Google Onboarding Backend:
//! - Persistent 8-step onboarding state machine (`state.rs`)
//! - Unified 3-callback OAuth redirect URI planner (`redirect_uris.rs`)
//! - Zero-Exposure `client_secret_*.json` importer for `web` & `installed` (`client_import.rs`)
//! - Personal multi-account compatibility layer & Pre-flight App Reuse gate (`personal_accounts.rs`)
//! - Admin-authenticated REST JSON routes (`routes.rs`) sharing the exact WS RPC contract.

pub mod client_import;
pub mod personal_accounts;
pub mod redirect_uris;
pub mod routes;
pub mod state;

#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use std::path::Path;

use self::personal_accounts::{PersonalAccountStatus, PersonalAccountSummary};
use self::redirect_uris::RedirectUriPlan;
use self::state::{
    AccountType, GcpStepUrls, HumanCheckpoint, ImportedClientType, OnboardingMode, OnboardingState,
    OnboardingStep, PublishMode,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecommendedPath {
    ResolveRevokeLock,
    ReuseConnect,
    CompleteConnect,
    CreateNewApp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreflightSummary {
    pub has_existing_app: bool,
    pub existing_app_usable: bool,
    pub existing_app_client_id: Option<String>,
    pub existing_app_secret_masked: Option<String>,
    pub existing_app_redirect_uris_complete: bool,
    pub missing_required_redirect_uris: Vec<String>,
    pub missing_recommended_redirect_uris: Vec<String>,
    pub can_reuse_existing_app: bool,
    pub recommended_path: RecommendedPath,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientStatus {
    pub configured: bool,
    pub has_secret: bool,
    pub client_id: Option<String>,
    pub client_secret_masked: Option<String>,
    pub client_type: Option<ImportedClientType>,
    pub redirect_uri: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionStatus {
    pub connected: bool,
    pub home_connected: bool,
    pub home_needs_reconnect: bool,
    pub home_testing_warning: bool,
    pub home_error_code: Option<String>,
    pub home_connected_at: Option<String>,
    pub integration_enabled: bool,
    pub selected_credential_path: String,
    pub connected_account_count: usize,
    pub connected_accounts: Vec<PersonalAccountSummary>,
    pub enterprise_personal_connection_count: usize,
    pub revoke_uncertain_locked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryBlocker {
    pub code: String,
    pub message: String,
    pub action: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryHints {
    pub two_strike_handoff_recommended: bool,
    pub handoff_target_mode: Option<OnboardingMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_handoff_triggered_at: Option<String>,
    pub active_blockers: Vec<RecoveryBlocker>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OnboardingInspect {
    pub edition: String,
    pub resumable: bool,
    pub state: OnboardingState,
    pub preflight: PreflightSummary,
    pub client_status: ClientStatus,
    pub connection_status: ConnectionStatus,
    pub redirect_uris: RedirectUriPlan,
    pub step_urls: GcpStepUrls,
    pub recovery: RecoveryHints,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepFailureInput {
    pub step: OnboardingStep,
    pub diagnostic_code: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OnboardingUpdatePatch {
    pub mode: Option<OnboardingMode>,
    pub step: Option<OnboardingStep>,
    #[serde(default)]
    pub advance: bool,
    pub target_email: Option<String>,
    pub account_type: Option<AccountType>,
    pub provisional_project_id: Option<String>,
    /// Accepts either a bare GCP Project ID or a pasted console.cloud.google.com URL.
    pub project_id_input: Option<String>,
    #[serde(default)]
    pub clear_project_lock: bool,
    pub reuse_existing_app: Option<bool>,
    pub include_chat_api: Option<bool>,
    pub include_meet_api: Option<bool>,
    pub publish_mode: Option<PublishMode>,
    pub awaiting_human_action: Option<HumanCheckpoint>,
    #[serde(default)]
    pub clear_human_action: bool,
    pub record_step_failure: Option<StepFailureInput>,
    pub clear_step_failure: Option<OnboardingStep>,
}

pub fn default_mode_for_edition(is_personal: bool) -> OnboardingMode {
    if is_personal {
        OnboardingMode::Assist
    } else {
        OnboardingMode::External
    }
}

/// Inspect live onboarding state, Pre-flight App Reuse eligibility, decoupled
/// client vs connection status, all 3 redirect URIs, parameterized GCP links,
/// and recovery hints.
pub fn inspect(home: &Path, is_personal: bool) -> Result<OnboardingInspect, String> {
    let edition = if is_personal { "personal" } else { "enterprise" }.to_string();
    let default_mode = default_mode_for_edition(is_personal);

    let persisted = state::load_state(home)?;
    let resumable = persisted
        .as_ref()
        .is_some_and(|s| s.step != OnboardingStep::Done);
    let current_state = persisted.unwrap_or_else(|| OnboardingState::fresh(default_mode));

    let redirect_plan = redirect_uris::build_plan(home, is_personal);
    let revoke_uncertain_locked =
        crate::google_personal::grants::check_metadata_barrier(home).is_err();

    // 1. Client status (strictly read from `mcp-oauth-configs.json`; never exposes secret).
    let stored_client = crate::mcp_oauth::get_client_config(home, "google");
    let has_client_id = stored_client
        .as_ref()
        .is_some_and(|c| !c.client_id.trim().is_empty());
    let has_secret = stored_client
        .as_ref()
        .is_some_and(|c| !c.client_secret.trim().is_empty());
    let client_id = stored_client
        .as_ref()
        .filter(|c| !c.client_id.trim().is_empty())
        .map(|c| c.client_id.clone());
    let client_secret_masked = stored_client
        .as_ref()
        .filter(|c| !c.client_secret.trim().is_empty())
        .map(|c| crate::mcp_oauth::mask_secret_tail(&c.client_secret));
    let stored_redirect_uri = stored_client
        .as_ref()
        .filter(|c| !c.redirect_uri.trim().is_empty())
        .map(|c| c.redirect_uri.clone());

    let client_status = ClientStatus {
        configured: has_client_id && has_secret,
        has_secret,
        client_id: client_id.clone(),
        client_secret_masked: client_secret_masked.clone(),
        client_type: current_state.imported_client_type,
        redirect_uri: stored_redirect_uri.clone(),
    };

    // 2. Decoupled live connection verification (NEVER inferred from client_status).
    let home_token = crate::mcp_oauth::get_stored_token(home, "google");
    let home_diag = crate::mcp_oauth::google_setup_status(home);
    let home_needs_reconnect = home_diag["needs_reconnect"].as_bool().unwrap_or(false);
    let home_testing_warning = home_diag["testing_warning"].as_bool().unwrap_or(false);
    let home_error_code = home_diag["error_code"].as_str().map(str::to_string);
    let home_connected_at = home_diag["connected_at"].as_str().map(str::to_string);
    let home_connected = home_token.as_ref().is_some_and(|t| {
        let expired = crate::mcp_oauth::token_expired(t);
        (!expired || t.refresh_token.is_some()) && !home_needs_reconnect
    });

    let personal_view = personal_accounts::list_view(home, is_personal)?;
    let connected_accounts = personal_view.accounts;
    let healthy_personal_count = connected_accounts
        .iter()
        .filter(|a| a.status == PersonalAccountStatus::Connected)
        .count();

    let enterprise_personal_connection_count = if !is_personal {
        crate::person_credentials::all_metadata(home)
            .ok()
            .map(|rows| {
                rows.into_iter()
                    .filter(|m| m.status == crate::person_credentials::Status::Connected)
                    .count()
            })
            .unwrap_or(0)
    } else {
        0
    };

    let connected_account_count = if is_personal {
        healthy_personal_count
    } else {
        usize::from(home_connected) + enterprise_personal_connection_count
    };
    let connected = connected_account_count > 0;

    let selected_credential_path = crate::google_workspace::selected_path(home)
        .unwrap_or_else(|_| "none".to_string());
    let integration_enabled = crate::google_workspace::integration_enabled(home);

    let connection_status = ConnectionStatus {
        connected,
        home_connected,
        home_needs_reconnect,
        home_testing_warning,
        home_error_code: home_error_code.clone(),
        home_connected_at,
        integration_enabled,
        selected_credential_path,
        connected_account_count,
        connected_accounts,
        enterprise_personal_connection_count,
        revoke_uncertain_locked,
    };

    // 3. Pre-flight existing App reuse check.
    let registered_for_check: Vec<String> = if !current_state.imported_redirect_uris.is_empty() {
        current_state.imported_redirect_uris.clone()
    } else {
        stored_redirect_uri.into_iter().collect()
    };
    let coverage = if current_state.imported_client_type == Some(ImportedClientType::Installed) {
        let ok = redirect_uris::installed_covers_loopback(&redirect_plan, &registered_for_check);
        redirect_uris::RedirectCoverage {
            complete_required: ok,
            complete_all: false,
            missing_required: if ok {
                Vec::new()
            } else {
                redirect_plan.required.clone()
            },
            missing_recommended: redirect_plan
                .all
                .iter()
                .filter(|e| !e.required_now)
                .map(|e| e.uri.clone())
                .collect(),
            matched: if ok {
                registered_for_check.clone()
            } else {
                Vec::new()
            },
        }
    } else {
        redirect_uris::check_web_coverage(&redirect_plan, &registered_for_check)
    };

    let has_existing_app = has_client_id;
    let existing_app_usable = client_status.configured
        && !revoke_uncertain_locked
        && redirect_plan.public_url_error.is_none();
    let can_reuse_existing_app = existing_app_usable;

    let recommended_path = if revoke_uncertain_locked {
        RecommendedPath::ResolveRevokeLock
    } else if existing_app_usable && connected {
        RecommendedPath::ReuseConnect
    } else if existing_app_usable && !connected {
        RecommendedPath::CompleteConnect
    } else {
        RecommendedPath::CreateNewApp
    };

    let preflight = PreflightSummary {
        has_existing_app,
        existing_app_usable,
        existing_app_client_id: client_id,
        existing_app_secret_masked: client_secret_masked,
        existing_app_redirect_uris_complete: coverage.complete_required,
        missing_required_redirect_uris: coverage.missing_required,
        missing_recommended_redirect_uris: coverage.missing_recommended,
        can_reuse_existing_app,
        recommended_path,
    };

    // 4. GCP step deep-links and recovery hints.
    let step_urls = state::build_gcp_step_urls(home, &current_state);
    let mut active_blockers = Vec::new();
    if revoke_uncertain_locked {
        active_blockers.push(RecoveryBlocker {
            code: "revoke_uncertain_locked".to_string(),
            message: crate::google_personal::grants::UNCERTAIN.to_string(),
            action: "inspect_offline_revoke_guide".to_string(),
        });
    }
    if let Some(err) = &redirect_plan.public_url_error {
        active_blockers.push(RecoveryBlocker {
            code: "invalid_public_url".to_string(),
            message: err.clone(),
            action: "fix_public_url".to_string(),
        });
    }
    if client_status.configured && !connected {
        active_blockers.push(RecoveryBlocker {
            code: "client_ready_not_connected".to_string(),
            message: "Google 應用程式已經準備好了！只差最後一步「授權帳號」就能開始使用。".to_string(),
            action: "open_connect_card".to_string(),
        });
    }
    if home_needs_reconnect || home_testing_warning {
        active_blockers.push(RecoveryBlocker {
            code: if home_needs_reconnect {
                "needs_reconnect".to_string()
            } else {
                "testing_expiring".to_string()
            },
            message: "目前是測試模式或授權已過期，把信箱加入測試名單或重新授權即可恢復。".to_string(),
            action: "reconnect_or_add_test_user".to_string(),
        });
    }
    if let Some(code) = &current_state.last_diagnostic_code {
        match code.as_str() {
            "gcp_project_quota_exceeded" => active_blockers.push(RecoveryBlocker {
                code: code.clone(),
                message: "這個 Google 帳號的專案數量已達上限，我們可以直接改用你現有的 Google Cloud 專案，或沿用已建立的應用程式。".to_string(),
                action: "select_existing_project_or_reuse".to_string(),
            }),
            "gcp_project_inaccessible" => active_blockers.push(RecoveryBlocker {
                code: code.clone(),
                message: "先前選擇的 Google Cloud 專案目前無法存取，不會影響已儲存的其他資料。".to_string(),
                action: "reselect_project".to_string(),
            }),
            "gcp_download_missed" => active_blockers.push(RecoveryBlocker {
                code: code.clone(),
                message: "Google 只會在建立當下顯示一次密鑰；你可以直接新增一組新金鑰下載，或匯入手邊已下載的 JSON 檔。".to_string(),
                action: "recreate_secret_or_import_json".to_string(),
            }),
            _ => {}
        }
    }

    let two_strike = current_state.two_strike_handoff_recommended();
    let handoff_target_mode = if two_strike {
        Some(if is_personal {
            OnboardingMode::SideBySide
        } else {
            OnboardingMode::External
        })
    } else {
        None
    };
    let auto_handoff_triggered_at = current_state.auto_handoff_triggered_at.clone();

    Ok(OnboardingInspect {
        edition,
        resumable,
        state: current_state,
        preflight,
        client_status,
        connection_status,
        redirect_uris: redirect_plan,
        step_urls,
        recovery: RecoveryHints {
            two_strike_handoff_recommended: two_strike,
            handoff_target_mode,
            auto_handoff_triggered_at,
            active_blockers,
        },
    })
}

/// Apply a validated state machine transition/patch and return the fresh full
/// `OnboardingInspect` snapshot.
pub fn apply_update(
    home: &Path,
    is_personal: bool,
    patch: OnboardingUpdatePatch,
) -> Result<OnboardingInspect, String> {
    let before = inspect(home, is_personal)?;
    let default_mode = default_mode_for_edition(is_personal);

    // Pre-validate email / project IDs outside the lock.
    let normalized_email = match patch.target_email.as_deref().map(str::trim) {
        Some("") => None,
        Some(raw) => Some(duduclaw_core::google_identity::normalize_email(raw)?),
        None => None,
    };
    let provisional_pid = match patch.provisional_project_id.as_deref().map(str::trim) {
        Some("") => None,
        Some(raw) => {
            if !state::is_valid_gcp_project_id(raw) {
                return Err("暫存 Project ID 格式無效。".into());
            }
            Some(raw.to_string())
        }
        None => None,
    };
    let locked_pid = match patch.project_id_input.as_deref().map(str::trim) {
        Some("") => None,
        Some(raw) => Some(state::extract_project_id_from_input(raw)?),
        None => None,
    };
    if let Some(failure) = &patch.record_step_failure {
        if !state::is_allowed_diagnostic_code(&failure.diagnostic_code) {
            return Err("診斷代碼不在允許清單中。".into());
        }
    }

    state::update_state_locked(home, default_mode, |s| {
        if let Some(mode) = patch.mode {
            // Switching track mode preserves step, locked_project_id, and account_type.
            s.mode = mode;
            s.auto_handoff_triggered_at = None;
        }
        if let Some(email) = normalized_email {
            if patch.account_type.is_none() && s.account_type == AccountType::Unknown {
                s.account_type = state::infer_account_type(&email);
            }
            s.target_email = Some(email);
        }
        if let Some(account_type) = patch.account_type {
            s.account_type = account_type;
        }
        if let Some(inc) = patch.include_chat_api {
            s.include_chat_api = inc;
        }
        if let Some(inc) = patch.include_meet_api {
            s.include_meet_api = inc;
        }
        if let Some(publish_mode) = patch.publish_mode {
            s.publish_mode = publish_mode;
        }
        if patch.clear_project_lock {
            s.locked_project_id = None;
            s.provisional_project_id = None;
            s.project_id_locked_at = None;
            if s.step.requires_locked_project() {
                s.step = OnboardingStep::Project;
            }
        } else {
            if let Some(pid) = provisional_pid {
                s.provisional_project_id = Some(pid);
            }
            if let Some(pid) = locked_pid {
                s.locked_project_id = Some(pid);
                s.project_id_locked_at = Some(chrono::Utc::now().to_rfc3339());
                s.step_failures.remove(OnboardingStep::Project.as_str());
                if s.last_diagnostic_code.as_deref() == Some("gcp_project_inaccessible") {
                    s.last_diagnostic_code = None;
                }
            }
        }
        if let Some(reuse) = patch.reuse_existing_app {
            if reuse {
                if !before.preflight.can_reuse_existing_app {
                    return Err("目前沒有可沿用的 Google 應用程式，請先完成建立或解除安全鎖定。".into());
                }
                s.reuse_existing_app = true;
                s.step = OnboardingStep::Connect;
                s.awaiting_human_action = None;
                s.auto_handoff_triggered_at = None;
            } else {
                s.reuse_existing_app = false;
            }
        }
        if patch.clear_human_action {
            s.awaiting_human_action = None;
        } else if let Some(checkpoint) = patch.awaiting_human_action {
            s.awaiting_human_action = Some(checkpoint);
        }
        if let Some(step_to_clear) = patch.clear_step_failure {
            s.step_failures.remove(step_to_clear.as_str());
            if step_to_clear == s.step {
                s.auto_handoff_triggered_at = None;
            }
        }
        if let Some(failure) = patch.record_step_failure {
            let entry = s
                .step_failures
                .entry(failure.step.as_str().to_string())
                .or_insert(0);
            *entry = entry.saturating_add(1);
            s.last_diagnostic_code = Some(failure.diagnostic_code);
            // 2-Strike Auto-Handoff: drop out of `assist` automatically and
            // record the trigger timestamp so callers can render a handoff banner.
            if *entry >= 2 && s.mode == OnboardingMode::Assist {
                s.mode = if is_personal {
                    OnboardingMode::SideBySide
                } else {
                    OnboardingMode::External
                };
                s.auto_handoff_triggered_at = Some(chrono::Utc::now().to_rfc3339());
            }
        }

        // Explicit step transition or deterministic advance.
        let desired_step = if let Some(target) = patch.step {
            Some(target)
        } else if patch.advance {
            Some(s.step.next_for(s.account_type))
        } else {
            None
        };

        if let Some(target) = desired_step {
            if target.requires_locked_project()
                && !s.reuse_existing_app
                && s.locked_project_id.is_none()
            {
                return Err("請先確認並鎖定 Google Cloud Project ID，才能進入後續設定步驟。".into());
            }
            if target == OnboardingStep::Connect && !before.client_status.configured {
                return Err("請先匯入 Google OAuth 用戶端 JSON，才能進入帳號授權步驟。".into());
            }
            if target == OnboardingStep::Done && !before.connection_status.connected {
                return Err("尚未完成實際 Google 帳號授權，不能標記為完成；請先完成 Connect 授權。".into());
            }
            if target != s.step {
                s.step_failures.remove(s.step.as_str());
                s.awaiting_human_action = None;
                s.auto_handoff_triggered_at = None;
                s.step = target;
            }
        }
        Ok(())
    })?;

    inspect(home, is_personal)
}
