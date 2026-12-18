//! One approved, immutable mail draft. Never call a send endpoint here.
use super::*;
use crate::autopilot_approval::{FrozenAction, FrozenDraft, digest_value, task_owner};
use crate::autopilot_store::{AutopilotDispatchRow, AutopilotRunRow};
use crate::google_workspace::{self, GoogleBackend};
use duduclaw_core::authority_coordinator::AuthorityCoordinator;
use serde_json::json;
use std::path::Path;

const DENIED: &str = "mailbox, employee or draft authorization changed";
const INVALID: &str = "invalid mail draft";
const UNKNOWN: &str = "draft outcome unconfirmed";

fn address(s: &str) -> bool {
    let Some((_, domain)) = s.split_once('@') else {
        return false;
    };
    crate::mail::is_plausible_address(s)
        && domain.split('.').all(|x| !x.is_empty())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@._+-".contains(&b))
}

fn check_text(subject: &str, body: &str) -> Result<(), String> {
    if subject.trim().is_empty()
        || subject.chars().any(char::is_control)
        || subject.chars().count() > 300
        || body.trim().is_empty()
        || body
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
        || body.chars().count() > crate::mail::BODY_MAX_CHARS_CEILING
        || !crate::autopilot_approval::credential_free(&json!([subject, body]))
    {
        return Err(INVALID.into());
    }
    Ok(())
}

pub(crate) fn validate(step: &Value) -> Result<(), String> {
    let obj = step.as_object().ok_or(INVALID)?;
    if step["type"] != "draft_mail"
        || step["require_approval"] != true
        || obj.keys().any(|k| {
            !matches!(
                k.as_str(),
                "type"
                    | "provider"
                    | "target_agent"
                    | "mailbox"
                    | "to"
                    | "subject"
                    | "body"
                    | "require_approval"
            )
        })
        || !step["target_agent"]
            .as_str()
            .is_some_and(duduclaw_core::is_valid_agent_id)
        || !matches!(step["provider"].as_str(), Some("codrive" | "gmail"))
        || !step["mailbox"].as_str().is_some_and(address)
        || !step["to"].as_str().is_some_and(address)
    {
        return Err(INVALID.into());
    }
    check_text(
        step["subject"].as_str().ok_or(INVALID)?,
        step["body"].as_str().ok_or(INVALID)?,
    )
}

// Pin the provider, employee policy and authority epoch before a delayed step.
// Neither the raw account configuration nor the token enters a card or history.
pub(super) fn identity(home: &Path, step: &Value) -> Result<String, String> {
    validate(step)?;
    let agent = step["target_agent"].as_str().ok_or(INVALID)?;
    let provider = step["provider"].as_str().ok_or(INVALID)?;
    let mailbox = step["mailbox"].as_str().ok_or(INVALID)?;
    let grant = crate::workflow_draft_context::creator_grant(home, agent).map_err(|_| DENIED)?;
    let tool = if provider == "gmail" {
        "gmail_create_draft"
    } else {
        "mail_send"
    };
    if !grant.allowed_tools.contains(tool) || crate::runtime_readiness::isolation_active() {
        return Err(DENIED.into());
    }
    let raw = std::fs::read_to_string(home.join("config.toml")).map_err(|_| DENIED)?;
    let table = raw.parse::<toml::Table>().map_err(|_| DENIED)?;
    let mode = if provider == "codrive" {
        let cfg = crate::mail::MailConfig::from_toml_str(&raw);
        // A malformed restriction must never become an unrestricted empty list.
        if let Some(value) = table.get("mail").and_then(|v| v.get("allowed_recipients")) {
            let valid = value.as_array().is_some_and(|items| {
                items
                    .iter()
                    .all(|item| item.as_str().is_some_and(|s| !s.trim().is_empty()))
            });
            if !valid {
                return Err(DENIED.into());
            }
        }
        let from = table
            .get("channels")
            .and_then(|x| x.get("email"))
            .and_then(|x| x.get("from_addr"))
            .and_then(|x| x.as_str());
        if !cfg.enabled
            || from != Some(mailbox)
            || !crate::mail::address_allowed(
                step["to"].as_str().ok_or(INVALID)?,
                &cfg.allowed_recipients,
            )
        {
            return Err(DENIED.into());
        }
        json!(["codrive", mailbox])
    } else {
        if !google_workspace::integration_enabled(home)
            || !google_workspace::native_rest_available(home, Some(agent))
        {
            return Err(DENIED.into());
        }
        use duduclaw_core::google_identity::{Effective, effective_for};
        let identity = effective_for(home, Some(agent));
        let selector = match identity.effective {
            Effective::Home => json!(["home"]),
            Effective::Delegate { email } if email == mailbox => json!(["delegate", email]),
            Effective::Personal {
                selector: duduclaw_core::google_identity::Selector::Owner,
            } => json!(["owner"]),
            Effective::Personal {
                selector: duduclaw_core::google_identity::Selector::User(user),
            } => json!(["user", user]),
            // A signed employee request/owner assertion cannot be synthesized by a rule.
            _ => return Err(DENIED.into()),
        };
        json!([
            selector,
            identity.explicit,
            identity.requesters.as_str(),
            identity.fallback.as_str()
        ])
    };
    let epoch = AuthorityCoordinator::new(home)
        .epoch()
        .map_err(|_| DENIED)?;
    Ok(digest_value(&json!([
        "draft-v1",
        agent,
        provider,
        mailbox,
        mode,
        grant.policy_revision,
        epoch,
        digest_value(&json!(raw))
    ])))
}

pub(super) fn prepare(
    home: &Path,
    rule: &AutopilotRuleRow,
    run: &AutopilotRunRow,
    step: &Value,
    fields: &serde_json::Map<String, Value>,
    banner: Option<&str>,
) -> Result<FrozenAction, String> {
    let identity_digest = identity(home, step)?;
    let text = |k: &str| step[k].as_str().unwrap_or_default().to_owned();
    let subject = render_template(&text("subject"), fields);
    let expanded = render_template(&text("body"), fields);
    if expanded.trim().is_empty() {
        return Err(INVALID.into());
    }
    let body = with_perception_banner(banner.or_else(|| event_data_banner(fields)), expanded);
    check_text(&subject, &body)?;
    let draft = FrozenDraft {
        owner_user_id: task_owner(rule).ok_or(DENIED)?.into(),
        target_agent: text("target_agent"),
        provider: text("provider"),
        mailbox: text("mailbox"),
        to: text("to"),
        subject: subject.trim().into(),
        body: body.trim().into(),
        identity_digest,
        run_id: run.run_id.clone(),
        step_index: run.step_index,
    };
    if draft.provider == "codrive" {
        let cfg = crate::mail::MailConfig::from_home(home);
        if draft.body.chars().count() > cfg.max_body_chars {
            return Err(INVALID.into());
        }
        crate::mail::validate_outbound(&cfg, &draft.to, &draft.subject, &draft.body)
            .map_err(|_| INVALID)?;
    } else {
        google_workspace::validate_native_tool_inputs(
            "gmail_create_draft",
            &json!({"to":draft.to,"subject":draft.subject,"body":draft.body}),
        )
        .map_err(|_| INVALID)?;
    }
    Ok(FrozenAction::DraftMail { draft })
}

pub(super) fn binding(d: &FrozenDraft) -> String {
    digest_value(&json!(["draft-v1", d]))
}

pub(super) fn claimed(
    home: &Path,
    id: &str,
) -> Result<duduclaw_core::fs_lock::FileLockGuard, String> {
    // Bounded set of private locks. Only a colliding dispatch waits for a later tick.
    let bucket = digest_value(&json!(id)).chars().take(2).collect::<String>();
    duduclaw_core::fs_lock::lock_exclusive_within(
        &home.join(format!(".draft-{bucket}")),
        std::time::Duration::from_millis(1),
    )
    .map_err(|_| "draft in progress".into())
}

#[async_trait::async_trait]
pub(super) trait Provider: Send + Sync {
    async fn save(&self, draft: &FrozenDraft, approval: &str) -> Result<String, String>;
}

pub(super) enum Ready {
    CoDrive(std::path::PathBuf, crate::mail::MailConfig),
    Gmail(GoogleBackend),
}

fn check_account(
    expected: &str,
    actual: &str,
    home: bool,
    resolved: Option<&str>,
) -> Result<(), String> {
    if actual != expected
        || (if home {
            resolved.is_some()
        } else {
            resolved != Some(expected)
        })
    {
        return Err(DENIED.into());
    }
    Ok(())
}

pub(super) async fn provider(home: &Path, d: &FrozenDraft) -> Result<Ready, String> {
    match d.provider.as_str() {
        "codrive" => Ok(Ready::CoDrive(
            home.to_owned(),
            crate::mail::MailConfig::from_home(home),
        )),
        "gmail" => {
            let home_account = matches!(
                duduclaw_core::google_identity::effective_for(home, Some(&d.target_agent))
                    .effective,
                duduclaw_core::google_identity::Effective::Home
            );
            let (backend, resolved) = crate::google_identity::gateway_backend_with_account(
                home,
                Some(&d.target_agent),
                "gmail_create_draft",
            )
            .await
            .map_err(|_| DENIED)?;
            // Never resolve again after the human-approved mailbox was checked.
            let email = google_workspace::verified_draft_mailbox(&backend).await?;
            check_account(&d.mailbox, &email, home_account, resolved.as_deref())?;
            Ok(Ready::Gmail(backend))
        }
        _ => Err(INVALID.into()),
    }
}

#[async_trait::async_trait]
impl Provider for Ready {
    async fn save(&self, d: &FrozenDraft, approval: &str) -> Result<String, String> {
        match self {
            Self::CoDrive(home, cfg) if d.provider == "codrive" => {
                crate::mail::save_automation_draft(home, cfg, d, approval)
            }
            Self::Gmail(backend) if d.provider == "gmail" => {
                google_workspace::gmail_create_draft_via(backend, &d.to, &d.subject, &d.body, None)
                    .await
                    .map(|saved| saved.draft_id)
                    .map_err(|_| UNKNOWN.into())
            }
            _ => Err(DENIED.into()),
        }
    }
}

fn receipt(row: &AutopilotDispatchRow, d: &FrozenDraft, id: &str) -> Option<String> {
    if id.is_empty()
        || id.len() > 512
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        || row.run_id.as_deref() != Some(d.run_id.as_str())
        || row.step_index != Some(d.step_index)
        || row.dedupe_key
            != crate::autopilot_approval::step_dispatch_dedupe_key(
                &row.rule_id,
                &row.rule_hash,
                &d.run_id,
                d.step_index,
            )
    {
        return None;
    }
    let digest = digest_value(&json!([
        "draft-receipt-v1",
        row.rule_id,
        row.rule_hash,
        row.dispatch_id,
        row.approval_id.as_ref()?,
        row.frozen_digest,
        d,
        id
    ]));
    Some(format!("draft-v1:{}:{id}:{digest}", d.provider))
}

pub(super) fn confirmed(row: &AutopilotDispatchRow, d: &FrozenDraft) -> bool {
    row.detail.as_deref().is_some_and(|raw| {
        raw.split(':')
            .nth(2)
            .and_then(|id| receipt(row, d, id))
            .as_deref()
            == Some(raw)
    })
}

pub(super) async fn save(
    store: &crate::autopilot_store::AutopilotStore,
    row: &AutopilotDispatchRow,
    d: &FrozenDraft,
    api: &dyn Provider,
) -> Result<String, String> {
    let approval = row.approval_id.as_deref().ok_or(INVALID)?;
    if row.detail.is_some() || !belongs(row, d) {
        return Err(UNKNOWN.into());
    }
    let id = api.save(d, approval).await.map_err(|_| UNKNOWN)?;
    let detail = receipt(row, d, &id).ok_or(UNKNOWN)?;
    store.record_draft_receipt(row, &detail).await?;
    Ok(detail)
}

pub(super) fn belongs(row: &AutopilotDispatchRow, d: &FrozenDraft) -> bool {
    receipt(row, d, "probe").is_some()
}

pub(super) fn settled_matches(row: &AutopilotDispatchRow, intent: Option<&str>) -> bool {
    use crate::autopilot_approval::FrozenDispatch;
    let Ok(card) = serde_json::from_str::<FrozenDispatch>(&row.frozen_json) else {
        return false;
    };
    let FrozenAction::DraftMail { draft } = &card.action else {
        return false;
    };
    card.digest() == row.frozen_digest
        && card.rule_id == row.rule_id
        && card.rule_hash == row.rule_hash
        && card.dispatch_id == row.dispatch_id
        && intent == Some(binding(draft).as_str())
        && confirmed(row, draft)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rm138_mail_identity_cannot_fall_back_or_switch() {
        let email = "sales@example.test";
        assert!(check_account(email, email, true, None).is_ok());
        assert!(check_account(email, email, false, Some(email)).is_ok());
        assert!(check_account(email, email, false, None).is_err());
        assert!(check_account(email, "other@example.test", true, None).is_err());
        assert!(check_account(email, email, false, Some("other@example.test")).is_err());
    }

    #[tokio::test]
    async fn rm138_mail_codrive_draft_never_becomes_sendable() {
        let h = crate::fs_safe::gateway_test_home();
        let cfg = crate::mail::MailConfig {
            enabled: true,
            ..Default::default()
        };
        let draft = FrozenDraft {
            provider: "codrive".into(),
            mailbox: "from@example.test".into(),
            to: "to@example.test".into(),
            target_agent: "plain".into(),
            owner_user_id: "owner".into(),
            subject: "Review".into(),
            body: "完整內容".into(),
            identity_digest: "a".repeat(64),
            run_id: "r".into(),
            step_index: 0,
        };
        let api = Ready::CoDrive(h.path().to_owned(), cfg);
        let id = api.save(&draft, "approval").await.unwrap();
        let rows =
            crate::mail::list_outbox(h.path(), None, Some(crate::mail::OutboxStatus::Draft), 10);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].mail_id, id);
        assert_eq!(rows[0].body, draft.body);
        assert_eq!(
            rows[0].draft_mailbox.as_deref(),
            Some(draft.mailbox.as_str())
        );
        assert_eq!(rows[0].approval_id, "approval");
        assert!(
            crate::mail::list_outbox(h.path(), None, Some(crate::mail::OutboxStatus::Pending), 10)
                .is_empty()
        );
    }
}
