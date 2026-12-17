//! Temporary homes and a recording draft endpoint only. No SMTP or Google IO.
use super::*;
use crate::autopilot_approval::FrozenDraft;
use std::sync::Mutex;

struct Recording {
    writes: Mutex<Vec<(FrozenDraft, String)>>,
    unknown: bool,
}
#[async_trait::async_trait]
impl draft_mail::Provider for Recording {
    async fn save(&self, d: &FrozenDraft, approval: &str) -> Result<String, String> {
        self.writes
            .lock()
            .unwrap()
            .push((d.clone(), approval.into()));
        if self.unknown {
            Err("unconfirmed".into())
        } else {
            Ok("fake-draft-1".into())
        }
    }
}
fn step(provider: &str) -> Value {
    json!({"type":"draft_mail","provider":provider,"mailbox":"sales@example.test",
        "target_agent":"plain","to":"customer@example.test","subject":"Review {{task.title}}",
        "body":"完整草稿","require_approval":true})
}
#[test]
fn rm138_mail_requires_one_explicit_draft() {
    for provider in ["codrive", "gmail"] {
        let good = step(provider);
        assert!(draft_mail::validate(&good).is_ok());
        for (key, bad) in [
            ("require_approval", json!(false)),
            ("require_approval", Value::Null),
            ("provider", json!("smtp")),
            ("send", json!(true)),
            ("mailbox", json!("")),
            ("to", json!("{{agent}}@example.test")),
            ("subject", json!("x\ny")),
            ("body", json!(" ")),
        ] {
            let mut s = good.clone();
            s[key] = bad;
            assert!(draft_mail::validate(&s).is_err(), "{key}");
        }
    }
}
const CONFIG: &str = "[general]\ndefault_agent='main'\n[mail]\nenabled=true\nallowed_recipients=['customer@example.test']\n[channels.email]\nfrom_addr='sales@example.test'\n[integrations]\ngoogle_workspace=true\ngoogle_credential_path='oauth'\n";

#[tokio::test]
async fn rm138_mail_per_message_authority_recovery_and_race() {
    for provider in ["codrive", "gmail"] {
        for case in [
            "approved",
            "denied",
            "unknown",
            "revoked",
            "reviewer_revoked",
            "employee_denied",
            "chat",
            "lock_contention",
            "switched",
            "editor",
            "exact",
            "wrong",
            "interrupted",
        ] {
            let h = Harness::new();
            let (registry, users, _) = rm138_account(&h).await;
            let admin = |email: &str| {
                users
                    .create_user(
                        email,
                        "Reviewer",
                        "isolated-fixture-password",
                        duduclaw_auth::UserRole::Admin,
                    )
                    .unwrap()
                    .id
            };
            let owner = admin("mail-owner@example.invalid");
            let reviewer = admin("mail-review@example.invalid");
            std::fs::write(h.home.join("config.toml"), CONFIG).unwrap();
            let mut rule = h
                .rule(json!({"type":"steps","steps":[step(provider)]}))
                .await;
            assert!(h.store.remove_rule("r").await.unwrap());
            rule.created_by_user_id = Some(owner.clone());
            h.store.insert_rule(&rule).await.unwrap();
            let mock = Arc::new(Recording {
                writes: Mutex::new(Vec::new()),
                unknown: case == "unknown",
            });
            let restart = || {
                let mut e = h.approval_engine().with_registry(registry.clone());
                e.synthetic_drafts = Some(mock.clone());
                e
            };
            h.acquire();
            restart()
                .start_run(
                    EventOrigin::gateway(),
                    &rule,
                    "task_created",
                    &fields(),
                    Utc::now(),
                )
                .await
                .unwrap();
            let run = h.run().await;
            assert_eq!(run.state, RUN_AWAITING_APPROVAL, "{provider}/{case}");
            let row = h.step_dispatch(&run).await;
            let card = h.cards().await.pop().unwrap();
            let dispatch = gate::verify_card_payload(&row, &card.payload).unwrap();
            let FrozenAction::DraftMail { draft } = dispatch.action else {
                panic!("expected draft")
            };
            assert_eq!(draft.owner_user_id, owner);
            assert_eq!(draft.provider, provider);
            assert_eq!(draft.mailbox, "sales@example.test");
            assert_eq!(draft.run_id, run.run_id);
            for field in [
                "owner_user_id",
                "target_agent",
                "provider",
                "mailbox",
                "body",
                "to",
                "identity_digest",
            ] {
                let mut changed = card.payload.clone();
                changed[gate::PAYLOAD_KEY]["action"]["draft"][field] = json!("different");
                assert!(gate::verify_card_payload(&row, &changed).is_err());
            }
            assert!(mock.writes.lock().unwrap().is_empty());
            let broker = h.broker();
            let actor = if case == "chat" {
                format!("chat:{reviewer}")
            } else {
                format!("dashboard:{reviewer}")
            };
            broker
                .decide(&card.id, case != "denied", &actor)
                .await
                .unwrap();
            match case {
                "revoked" => users
                    .set_user_status(&owner, duduclaw_auth::UserStatus::Suspended)
                    .unwrap(),
                "reviewer_revoked" => users
                    .set_user_status(&reviewer, duduclaw_auth::UserStatus::Suspended)
                    .unwrap(),
                "employee_denied" => {
                    crate::trigger_route::tests::write_agent(
                        &h.home.join("agents"),
                        "plain",
                        "Sales",
                        "@sales",
                        "specialist",
                        "\n[capabilities]\ndenied_tools=['mail_send','gmail_create_draft']\n",
                    );
                }
                "lock_contention" => {
                    let held = draft_mail::claimed(&h.home, &row.dispatch_id).unwrap();
                    assert_eq!(restart().resume_approvals_once().await, 0);
                    assert_eq!(h.step_dispatch(&run).await.state, DISPATCH_AWAITING);
                    assert!(mock.writes.lock().unwrap().is_empty());
                    drop(held);
                }
                "switched" => std::fs::write(
                    h.home.join("config.toml"),
                    CONFIG.replace("sales@", "other@"),
                )
                .unwrap(),
                "editor" => {
                    h.store
                        .replace_rule_definition("r", &rule, Some(&reviewer), &run_ts(Utc::now()))
                        .await
                        .unwrap();
                }
                "exact" | "wrong" | "interrupted" => {
                    assert!(
                        h.store
                            .transition_dispatch(
                                &row.dispatch_id,
                                DISPATCH_AWAITING,
                                DISPATCH_EXECUTING
                            )
                            .await
                            .unwrap()
                    );
                    let rec = broker.get(&card.id).await.unwrap().unwrap();
                    assert!(
                        broker
                            .consume_autopilot_approval(
                                &rec,
                                &format!("{}{}", gate::CONSUMED_PREFIX, row.dispatch_id)
                            )
                            .await
                            .unwrap()
                    );
                    if case == "exact" {
                        draft_mail::save(&h.store, &row, &draft, mock.as_ref())
                            .await
                            .unwrap();
                        users
                            .set_user_status(&owner, duduclaw_auth::UserStatus::Suspended)
                            .unwrap();
                    } else if case == "wrong" {
                        h.store
                            .record_draft_receipt(&row, "draft-v1:gmail:other:wrong")
                            .await
                            .unwrap();
                    }
                    restart().recover_approval_dispatches().await;
                }
                _ => {}
            }
            let (one, two) = (restart(), restart());
            tokio::join!(one.resume_approvals_once(), two.resume_approvals_once());
            restart().recover_approval_dispatches().await;
            let settled = h.step_dispatch(&run).await;
            assert_eq!(settled.state, DISPATCH_SETTLED, "{case}");
            let writes = mock.writes.lock().unwrap();
            assert_eq!(
                writes.len(),
                usize::from(matches!(
                    case,
                    "approved" | "unknown" | "exact" | "lock_contention"
                )),
                "{case}"
            );
            if let Some((actual, id)) = writes.first() {
                assert_eq!(actual, &draft);
                assert_eq!(id, card.id.as_str());
            }
            if matches!(case, "approved" | "exact" | "lock_contention") {
                assert_eq!(settled.outcome.as_deref(), Some(gate::RESULT_SUCCESS));
                assert!(draft_mail::confirmed(&settled, &draft));
                assert!(draft_mail::settled_matches(
                    &settled,
                    Some(&draft_mail::binding(&draft))
                ));
                assert!(!draft_mail::settled_matches(&settled, Some("wrong")));
                let mut other = draft.clone();
                other.mailbox = "other@example.test".into();
                assert!(!draft_mail::confirmed(&settled, &other));
            } else {
                assert_ne!(settled.outcome.as_deref(), Some(gate::RESULT_SUCCESS));
                if matches!(case, "unknown" | "wrong" | "interrupted") {
                    assert_eq!(settled.outcome.as_deref(), Some(gate::RESULT_UNCERTAIN));
                }
            }
        }
    }
}

#[tokio::test]
async fn rm138_mail_two_messages_need_distinct_human_decisions() {
    let h = Harness::new();
    let (registry, users, _) = rm138_account(&h).await;
    let owner = users
        .create_user(
            "owner@example.invalid",
            "Owner",
            "isolated-fixture-password",
            duduclaw_auth::UserRole::Admin,
        )
        .unwrap()
        .id;
    std::fs::write(h.home.join("config.toml"), CONFIG).unwrap();
    let mut rule = h
        .rule(json!({"type":"steps","steps":[step("codrive"),step("gmail")]}))
        .await;
    assert!(h.store.remove_rule("r").await.unwrap());
    rule.created_by_user_id = Some(owner.clone());
    h.store.insert_rule(&rule).await.unwrap();
    h.acquire();
    let mock = Arc::new(Recording {
        writes: Mutex::new(Vec::new()),
        unknown: false,
    });
    let restart = || {
        let mut engine = h.approval_engine().with_registry(registry.clone());
        engine.synthetic_drafts = Some(mock.clone());
        engine
    };
    let actor = format!("dashboard:{owner}");
    restart()
        .fire_matched_rule_at(
            EventOrigin::gateway(),
            &rule,
            "task_created",
            &fields(),
            Utc::now(),
        )
        .await;
    let first = h.cards().await.pop().unwrap();
    h.broker().decide(&first.id, true, &actor).await.unwrap();
    assert_eq!(restart().resume_approvals_once().await, 1);
    restart().resume_runs_once(Utc::now()).await.unwrap();
    let second = h
        .cards()
        .await
        .into_iter()
        .find(|card| card.id != first.id)
        .unwrap();
    assert_eq!(h.run().await.step_index, 1);
    assert_eq!(restart().resume_approvals_once().await, 0);
    assert_eq!(mock.writes.lock().unwrap().len(), 1);
    h.broker().decide(&second.id, true, &actor).await.unwrap();
    assert_eq!(restart().resume_approvals_once().await, 1);
    restart().recover_approval_dispatches().await;
    assert_eq!(restart().resume_approvals_once().await, 0);
    assert_eq!(h.run().await.outcome.as_deref(), Some("completed"));
    let writes = mock.writes.lock().unwrap();
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[0].0.provider, "codrive");
    assert_eq!(writes[1].0.provider, "gmail");
    assert_eq!(writes[0].1, first.id.as_str());
    assert_eq!(writes[1].1, second.id.as_str());
}
