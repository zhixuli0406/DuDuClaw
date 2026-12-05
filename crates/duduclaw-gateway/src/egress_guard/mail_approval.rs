//! Host-attested owner bindings, retaining the legacy native-mail route.
use super::*;
use crate::approval::{ApprovalBroker, ApprovalId, ExecutionBinding};
use duduclaw_knowledge::requester::RequesterIdentity;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OwnerRequest {
    pub(crate) turn_id: String,
    pub(crate) summary: String,
    pub(crate) payload: Value,
    pub(crate) ttl_seconds: i64,
    pub(crate) simulation: Option<Value>,
}

pub(super) async fn request(
    State(state): State<Arc<RouteState>>, ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap, body: Bytes,
) -> Response {
    if check_peer(peer).is_err() { return StatusCode::UNAUTHORIZED.into_response(); }
    let runtime = tokio::runtime::Handle::current();
    blocking_response(state.blocking.clone(), move || {
        runtime.block_on(handle(&state, peer, &headers, &body))
    }).await
}

async fn handle(state: &RouteState, peer: SocketAddr, headers: &HeaderMap, body: &[u8]) -> Response {
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|v| v.as_secs()).unwrap_or(0);
    let Ok(caller) = authenticate(&state.home, peer, headers, body, unix) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let now = Instant::now();
    if !state.rate.allow(&caller.agent_id, now) || !state.replay.record(&caller.nonce, now) {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let Ok(request) = serde_json::from_slice::<OwnerRequest>(body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(identity) = duduclaw_core::load_identity_key(&state.home) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(token) = duduclaw_core::current_agent_token(&state.home, &identity, &caller.agent_id) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let timestamp = headers.get(TIMESTAMP_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("");
    let signature = headers.get(SIGNATURE_HEADER).and_then(|v| v.to_str().ok()).unwrap_or("");
    let Some(key) = crate::mcp_internal_key::valid_internal_keys(&state.home).into_iter().find(|key| {
        duduclaw_core::verify_internal_request_signature(key.as_bytes(), &caller.agent_id, &token,
            timestamp, &caller.nonce, body, signature)
    }) else { return StatusCode::UNAUTHORIZED.into_response(); };
    let value = match create_owner_bound(&state.home, &caller.agent_id, request).await {
        Ok(id) => json!({"approval_id": id.map(|id| id.to_string())}),
        Err(error) => json!({"error": error}),
    };
    let bytes = serde_json::to_vec(&value).expect("mail approval response serializable");
    let signature = duduclaw_core::internal_request_signature(key.as_bytes(), &caller.agent_id,
        &token, duduclaw_core::egress_guard::RESPONSE_DOMAIN, &caller.nonce, &bytes);
    ([("content-type", "application/json"),
        (duduclaw_core::egress_guard::RESPONSE_SIGNATURE_HEADER, signature.as_str())], bytes).into_response()
}

pub(crate) async fn create_owner_bound(home: &Path, agent: &str, request: OwnerRequest) -> Result<Option<ApprovalId>, String> {
    if !crate::turn_context::valid_turn_id(&request.turn_id)
        || !request.payload["name"].is_string()
        || !request.payload["arguments"].is_object()
        || (request.payload["name"] == "mail_send" && !request.payload["egress_guard"].is_object())
        || request.payload.get("egress_guard").is_some_and(|value| !value.is_object())
        || !(1..=crate::approval::DEFAULT_TTL_SECONDS).contains(&request.ttl_seconds)
    {
        return Err("invalid owner confirmation request".into());
    }
    let tool = request.payload["name"].as_str().ok_or("invalid owner confirmation tool")?;
    let legacy_mail = tool == "mail_send";
    let grant = crate::approval::action_grant::ActionGrant::build(agent, tool, &request.payload);
    if !grant.matches_stored(&request.payload[crate::approval::action_grant::ACTION_GRANT_KEY]) {
        return Err("owner confirmation requires the exact single-use action grant".into());
    }
    if legacy_mail {
        if !crate::approval::mail_requester::enabled(home) { return Ok(None); }
    }
    if !crate::approval::owner_confirm::owner_payload_enabled(home, agent, &request.payload) {
        return Ok(None);
    }
    let source = crate::turn_context::execution_source_for(agent, &request.turn_id);
    let (context, user, audience, run_origin_kind) = if let Some(source) = source.as_ref() {
        // A scheduled owner comes only from the live host registration. This
        // synthetic decision context attests no inbound/private conversation.
        let context = crate::approval::DecisionContext {
            channel: "webchat".into(), account_id: "gateway".into(),
            conversation_id: format!("scheduled:{}:{}", source.kind, source.id),
            principal_id: source.owner_user_id.clone(),
        };
        let Some(user) = crate::approval::mail_requester::requester_user(home, &context, agent) else {
            return Ok(None);
        };
        if user != source.owner_user_id { return Ok(None); }
        (context, user, crate::approval::ConversationAudience::MultiParty, "scheduled")
    } else {
        let Some(context) = crate::turn_context::decision_context_for(agent, &request.turn_id) else {
            return Ok(None);
        };
        let Some(user) = crate::approval::mail_requester::requester_user(home, &context, agent) else {
            return Ok(None);
        };
        let requester = crate::knowledge::turn_requesters::lookup(agent, &request.turn_id);
        let registered_user = match requester.clone() {
            Some(RequesterIdentity::DashboardUser { user_id }) if context.channel == "webchat" => Some(user_id),
            Some(RequesterIdentity::ChannelUser { user_id, channel, sender, .. })
                if channel == context.channel && sender == context.principal_id => user_id,
            _ => None,
        };
        if registered_user.as_deref() != Some(user.as_str()) { return Ok(None); }
        // WebChat authority comes only from the authenticated dashboard identity.
        // Public widget ChannelUser identities never qualify, even if linked.
        let audience = if context.channel == "webchat" {
            if !matches!(requester, Some(RequesterIdentity::DashboardUser { .. })) { return Ok(None); }
            crate::approval::ConversationAudience::Private
        } else {
            let Some(target) = crate::turn_context::target_for(agent, &request.turn_id) else { return Ok(None); };
            if target.context != context { return Ok(None); }
            target.conversation_audience
        };
        (context, user, audience, "ingress")
    };
    // Legacy mail retains its existing group/Admin binding. New owner routes
    // require a private ingress conversation or a host-attested schedule.
    if !legacy_mail && run_origin_kind == "ingress"
        && audience != crate::approval::ConversationAudience::Private {
        return Ok(None);
    }
    let Some(session) = crate::turn_context::session_for(agent, &request.turn_id) else {
        return Ok(None);
    };
    let principal = duduclaw_core::HumanPrincipal::user(&user)
        .ok_or("invalid requester identity")?.to_string();
    let mut payload = request.payload;
    // The card's private-data warning is attested by the host too. Preserve
    // sources already observed by another MCP process and add current taint.
    let taint = query_turn(agent, Some(&request.turn_id));
    if taint.tainted {
        if payload.get("egress_guard").is_none() {
            payload["egress_guard"] = json!({"reason":"private_data", "sources":[]});
        }
        let mut sources = payload["egress_guard"]["sources"].as_array().cloned().unwrap_or_default();
        for source in taint.sources {
            let source = Value::String(source);
            if !sources.contains(&source) { sources.push(source); }
        }
        payload["egress_guard"]["sources"] = Value::Array(sources);
    }
    // A task id only adds restrictions. Read one current task row so the
    // revision, lifecycle and contract hash describe the same artifact.
    let task = match payload.get("task_id") {
        None => None,
        Some(value) => {
            let id = value.as_str().filter(|id| duduclaw_core::is_valid_agent_id(id))
                .ok_or("invalid mail approval task")?;
            let task = crate::task_store::TaskStore::open(home)?.get_task(id).await?
                .ok_or("mail approval task missing")?;
            if task.assigned_to != agent || !task.approval_eligible() {
                return Err("mail approval task is closed or belongs to another employee".into());
            }
            Some(task)
        }
    };
    let binding = ExecutionBinding {
        conversation_audience: audience,
        schema_version: 1,
        run_id: request.turn_id.clone(),
        run_origin_kind: run_origin_kind.into(),
        actor_principal: agent.into(),
        decision_context: context,
        task_id: task.as_ref().map(|task| task.id.clone()),
        task_revision: task.as_ref().map(|task| task.authority_revision),
        task_snapshot_hash: task.as_ref().map(|task| task.authority_snapshot_hash()),
        payload_hash: crate::approval::payload_hash(&payload),
        policy_revision: crate::approval::policy_revision(home, agent)?,
        cwd: None,
        environment_hash: crate::approval::mail_requester::environment_hash(home, agent, &request.turn_id)?,
        file_hashes: Default::default(),
        expires_at: (chrono::Utc::now() + chrono::Duration::seconds(request.ttl_seconds)).to_rfc3339(),
        resume_handler: "live_only_v1".into(), resume_version: 1,
    };
    let broker = ApprovalBroker::open(home)?;
    let id = crate::on_behalf_of::ON_BEHALF_OF.scope(Some(principal),
        crate::approval::scope_turn(&session, &request.turn_id,
            broker.request_bound_owner(agent, &request.summary, payload, binding, request.simulation, source.as_ref())),
    ).await?;
    let Some(id) = id else { return Ok(None); };
    // Preserve the exact row before notifying. Notification never changes who
    // may decide, and a transport outage never grants authority.
    let record = broker.get(&id).await?.ok_or("mail approval disappeared")?;
    if record.status == crate::approval::ApprovalStatus::Pending {
        tokio::spawn(async move { broker.push_new_request(&record).await; });
    }
    Ok(Some(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request_for(agent: &str, turn: &str) -> OwnerRequest {
        let mut payload = json!({"name":"mail_send", "arguments":{
            "to":"recipient@example.com", "subject":"Status", "body":"Approved report"},
            "egress_guard":{"reason":"recipient_guard","sources":[],
                "recipient_guard":{"reason":"outside_allowed_recipients"}}});
        payload["action_grant"] = crate::approval::action_grant::ActionGrant::build(agent, "mail_send", &payload).to_json();
        OwnerRequest { turn_id:turn.into(), summary:"Mail confirmation".into(), payload,
            ttl_seconds:300, simulation:None }
    }

    fn fixture() -> (tempfile::TempDir, String, String) {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.toml"),
            "[approval.confirm_policy]\nodoo_message='owner'\n").unwrap();
        let agent = format!("mail-{}", uuid::Uuid::new_v4().simple());
        let dir = home.path().join("agents").join(&agent);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("agent.toml"), format!("[agent]\nid='{agent}'\n")).unwrap();
        let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        let user = db.create_user("requester@example.com", "Requester", "test-password", duduclaw_auth::UserRole::Employee).unwrap();
        db.bind_agent(&user.id, &agent, duduclaw_auth::AccessLevel::Operator).unwrap();
        (home, agent, user.id)
    }

    async fn register(agent: &str, turn: &str, user: &str) -> crate::turn_context::TurnGuard {
        crate::ccr_runtime::AUTHENTICATED_WEBCHAT_PRINCIPAL.scope(user.into(),
            crate::knowledge::turn_requesters::CURRENT_REQUESTER.scope(
                RequesterIdentity::DashboardUser { user_id:user.into() },
                duduclaw_memory::feedback::CURRENT_SESSION_ID.scope(Some("requester-session".into()), async {
                    crate::turn_context::register(agent, turn, "webchat:requester-session").unwrap()
                }),
            ),
        ).await
    }

    fn owner_request_for(agent: &str, turn: &str, tool: &str) -> OwnerRequest {
        let mut request = request_for(agent, turn);
        request.payload = json!({"name":tool, "arguments":{"message":"確認這則訊息🙂"}});
        request.payload["action_grant"] = crate::approval::action_grant::ActionGrant::build(
            agent, tool, &request.payload).to_json();
        request
    }

    #[tokio::test]
    async fn owner_bound_card_for_google_chat_and_odoo_message() {
        let (home, agent, user) = fixture();
        let _turn = register(&agent, "owner-tools", &user).await;
        let _requester = crate::knowledge::turn_requesters::register(&agent, "owner-tools",
            RequesterIdentity::DashboardUser { user_id:user.clone() }).unwrap();
        let broker = ApprovalBroker::open(home.path()).unwrap();
        for tool in ["google_chat_send", "odoo_message_send", "gmail_send_draft"] {
            let request = owner_request_for(&agent, "owner-tools", tool);
            let expected = request.payload["arguments"].clone();
            let id = create_owner_bound(home.path(), &agent, request).await.unwrap().unwrap();
            let rec = broker.get(&id).await.unwrap().unwrap();
            assert_eq!(rec.action_kind, "bound_action");
            assert_eq!(rec.payload["name"], tool);
            assert_eq!(rec.payload["arguments"], expected);
            assert_eq!(rec.on_behalf_of, Some(format!("user:{user}")));
            assert!(rec.binding.as_ref().unwrap().validate(&rec.payload).is_ok());
            assert!(crate::approval::owner_confirm::eligible(home.path(), &rec).is_some());
        }
    }

    #[tokio::test]
    async fn turn_not_live_returns_none() {
        let (home, agent, user) = fixture();
        let turn = register(&agent, "ended-owner", &user).await;
        let _requester = crate::knowledge::turn_requesters::register(&agent, "ended-owner",
            RequesterIdentity::DashboardUser { user_id:user }).unwrap();
        drop(turn);
        for tool in ["mail_send", "gmail_send_draft", "google_chat_send", "odoo_message_send"] {
            let request = if tool == "mail_send" { request_for(&agent, "ended-owner") }
                else { owner_request_for(&agent, "ended-owner", tool) };
            assert!(create_owner_bound(home.path(), &agent, request).await.unwrap().is_none());
        }
        assert!(!duduclaw_core::private_sqlite::approvals_db_path(home.path()).exists());
    }

    #[tokio::test]
    async fn grant_mismatch_rejected() {
        let (home, agent, user) = fixture();
        let _turn = register(&agent, "grant-owner", &user).await;
        let _requester = crate::knowledge::turn_requesters::register(&agent, "grant-owner",
            RequesterIdentity::DashboardUser { user_id:user }).unwrap();
        for tool in ["gmail_send_draft", "google_chat_send", "odoo_message_send"] {
            for mutation in ["arguments", "tool", "agent", "missing"] {
                let mut request = owner_request_for(&agent, "grant-owner", tool);
                match mutation {
                    "arguments" => request.payload["arguments"]["message"] = json!("changed"),
                    "tool" => request.payload["name"] = json!(if tool == "google_chat_send" { "gmail_send_draft" } else { "google_chat_send" }),
                    "agent" => request.payload["action_grant"] = crate::approval::action_grant::ActionGrant::build(
                        "different-agent", tool, &request.payload).to_json(),
                    _ => request.payload["action_grant"] = Value::Null,
                }
                assert!(create_owner_bound(home.path(), &agent, request).await.is_err(), "{tool}: {mutation}");
            }
        }
        assert!(!duduclaw_core::private_sqlite::approvals_db_path(home.path()).exists());
    }

    #[tokio::test]
    async fn ttl_bounds_enforced() {
        let (home, agent, user) = fixture();
        let _turn = register(&agent, "ttl-owner", &user).await;
        let _requester = crate::knowledge::turn_requesters::register(&agent, "ttl-owner",
            RequesterIdentity::DashboardUser { user_id:user }).unwrap();
        for ttl in [i64::MIN, -1, 0, crate::approval::DEFAULT_TTL_SECONDS + 1, i64::MAX] {
            let mut request = owner_request_for(&agent, "ttl-owner", "google_chat_send");
            request.ttl_seconds = ttl;
            assert!(create_owner_bound(home.path(), &agent, request).await.is_err());
        }
        for ttl in [1, 300, crate::approval::DEFAULT_TTL_SECONDS] {
            let mut request = owner_request_for(&agent, "ttl-owner", "google_chat_send");
            request.ttl_seconds = ttl;
            let before = chrono::Utc::now();
            let id = create_owner_bound(home.path(), &agent, request).await.unwrap().unwrap();
            let rec = ApprovalBroker::open(home.path()).unwrap().get(&id).await.unwrap().unwrap();
            let expiry = chrono::DateTime::parse_from_rfc3339(&rec.binding.unwrap().expires_at).unwrap();
            assert!(expiry >= before + chrono::Duration::seconds(ttl));
            assert!(expiry <= chrono::Utc::now() + chrono::Duration::seconds(ttl));
        }
    }

    #[tokio::test]
    async fn owner_policy_and_unknown_tools_fall_back_without_cards() {
        let (home, agent, user) = fixture();
        let _turn = register(&agent, "policy-owner", &user).await;
        let _requester = crate::knowledge::turn_requesters::register(&agent, "policy-owner",
            RequesterIdentity::DashboardUser { user_id:user }).unwrap();
        for tool in ["unknown_send", "xgoogle_chat_send", "google_chat_send_extra", "calendar_delete_event", "drive_create_file"] {
            assert!(create_owner_bound(home.path(), &agent,
                owner_request_for(&agent, "policy-owner", tool)).await.unwrap().is_none());
        }
        for config in ["[approval]\nforbid_self_approval=true".to_owned(),
            "[approval.confirm_policy]\nmail_external='approver'".into(),
            format!("[approval.confirm_policy.agents.{agent}]\nmail_external='approver'"),
            "[approval".into(), "[security]\nmail_requester_approval=false".into()] {
            std::fs::write(home.path().join("config.toml"), &config).unwrap();
            assert!(create_owner_bound(home.path(), &agent,
                request_for(&agent, "policy-owner")).await.unwrap().is_none());
            assert!(create_owner_bound(home.path(), &agent,
                owner_request_for(&agent, "policy-owner", "gmail_send_draft")).await.unwrap().is_none());
        }
        assert!(!duduclaw_core::private_sqlite::approvals_db_path(home.path()).exists());
        // An empty P12 table uses factory defaults, including Odoo approver.
        std::fs::write(home.path().join("config.toml"), "[approval]\nconfirm_policy={}").unwrap();
        for tool in ["gmail_send_draft", "google_chat_send", "odoo_message_send"] {
            let id = create_owner_bound(home.path(), &agent,
                owner_request_for(&agent, "policy-owner", tool)).await.unwrap();
            assert_eq!(id.is_some(), tool != "odoo_message_send", "{tool}");
        }
    }

    #[tokio::test]
    async fn owner_bound_drive_tools_keep_rm131_policy() {
        use crate::google_workspace::drive_write_policy::{self as policy, ApprovalMode, DriveWritePolicy};
        let (home, agent, user) = fixture();
        let _turn = register(&agent, "drive-owner", &user).await;
        let _requester = crate::knowledge::turn_requesters::register(&agent, "drive-owner",
            RequesterIdentity::DashboardUser { user_id:user }).unwrap();
        for (mode, scoped) in [(ApprovalMode::Member, false), (ApprovalMode::Member, true),
            (ApprovalMode::MemberAndAdmin, true), (ApprovalMode::None, true)] {
            let mut drive = DriveWritePolicy::all_off();
            drive.create = true;
            drive.modify = true;
            drive.move_ = true;
            drive.trash = true;
            if scoped {
                drive.folders.push(policy::FolderEntry {
                    id: "OwnerFolder_012345".into(), name: "Owner folder".into(),
                    kind: policy::FolderKind::Folder,
                });
            }
            drive.approval.create = mode;
            drive.approval.modify = mode;
            drive.approval.move_ = mode;
            drive.approval.trash = mode;
            let ack = policy::sign(&drive, "admin-id", "admin@example.com", chrono::Utc::now());
            let mut config: toml::Table = "[integrations]\ngoogle_workspace=true\n[google]\n".parse().unwrap();
            config.get_mut("google").unwrap().as_table_mut().unwrap().insert("drive_write".into(), policy::render_section(&drive, &ack));
            std::fs::write(home.path().join("config.toml"), toml::to_string(&config).unwrap()).unwrap();
            for tool in policy::DRIVE_WRITE_TOOLS {
                let id = create_owner_bound(home.path(), &agent,
                    owner_request_for(&agent, "drive-owner", tool)).await.unwrap();
                let needs_scope = matches!(*tool, "drive_move_file" | "drive_trash_file");
                assert_eq!(id.is_some(), mode == ApprovalMode::Member && (scoped || !needs_scope),
                    "{tool}/{mode:?}/scoped={scoped}");
            }
        }
    }

    #[tokio::test]
    async fn scheduled_gmail_owner_card_requires_persisted_source_receipt() {
        let (home, agent, user) = fixture();
        let mut row = crate::cron_store::CronTaskRow::new("gmail-schedule".into(), "Report".into(),
            agent.clone(), "0 9 * * 1".into(), "Send report".into());
        row.on_behalf_of = Some(format!("user:{user}"));
        row.created_by_user_id = Some(user);
        let source = crate::execution_source::cron(&row).unwrap();
        let turn = crate::execution_source::scope(&agent, Some(source.clone()),
            duduclaw_memory::feedback::CURRENT_SESSION_ID.scope(Some("gmail-scheduled-session".into()), async {
                crate::turn_context::register(&agent, "scheduled-gmail", "runtime:cron").unwrap()
            }),
        ).await;
        let id = create_owner_bound(home.path(), &agent,
            owner_request_for(&agent, "scheduled-gmail", "gmail_send_draft")).await.unwrap().unwrap();
        let rec = ApprovalBroker::open(home.path()).unwrap().get(&id).await.unwrap().unwrap();
        assert_eq!(rec.binding.as_ref().unwrap().run_origin_kind, "scheduled");
        assert_eq!(crate::execution_source::source_for_approval(home.path(), &rec), Some(source));
        assert!(crate::approval::owner_confirm::eligible(home.path(), &rec).is_some());
        drop(turn);
        assert!(crate::approval::owner_confirm::eligible(home.path(), &rec).is_none());
    }

    #[tokio::test]
    async fn mail_send_v186_requester_decision_and_single_use_regression() {
        let (home, agent, user) = fixture();
        let _turn = register(&agent, "legacy-mail", &user).await;
        let _requester = crate::knowledge::turn_requesters::register(&agent, "legacy-mail",
            RequesterIdentity::DashboardUser { user_id:user }).unwrap();
        let request = request_for(&agent, "legacy-mail");
        let grant = crate::approval::action_grant::ActionGrant::build(&agent, "mail_send", &request.payload);
        let id = create_owner_bound(home.path(), &agent, request).await.unwrap().unwrap();
        let broker = ApprovalBroker::open(home.path()).unwrap();
        let rec = broker.get(&id).await.unwrap().unwrap();
        assert!(crate::approval::mail_requester::eligible(home.path(), &rec));
        broker.decide_bound(&id, &rec.binding.unwrap().decision_context, true).await.unwrap();
        crate::approval::action_grant::verify_and_consume(&broker, &id, &grant).await.unwrap();
        assert!(crate::approval::action_grant::verify_and_consume(&broker, &id, &grant).await.is_err());
    }

    #[tokio::test]
    async fn execution_source_scheduled_binding_comes_only_from_registered_source() {
        let (home, agent, user) = fixture();
        let mut row = crate::cron_store::CronTaskRow::new("mail-schedule".into(), "Report".into(),
            agent.clone(), "0 9 * * 1".into(), "Send report".into());
        row.on_behalf_of = Some(format!("user:{user}"));
        row.created_by_user_id = Some(user.clone());
        let source = crate::execution_source::cron(&row).unwrap();
        let _turn = crate::execution_source::scope(&agent, Some(source),
            duduclaw_memory::feedback::CURRENT_SESSION_ID.scope(Some("scheduled-session".into()), async {
                crate::turn_context::register(&agent, "scheduled-mail", "runtime:cron").unwrap()
            }),
        ).await;
        let id = create_owner_bound(home.path(), &agent, request_for(&agent, "scheduled-mail")).await.unwrap().unwrap();
        let broker = ApprovalBroker::open(home.path()).unwrap();
        let record = broker.get(&id).await.unwrap().unwrap();
        let binding = record.binding.as_ref().unwrap();
        assert_eq!(binding.run_origin_kind, "scheduled");
        assert_eq!(binding.decision_context.principal_id, user);
        assert!(binding.validate(&record.payload).is_ok());
        // P22 does not turn on standing sends or legacy ingress self-approval.
        assert!(!crate::approval::mail_requester::eligible(home.path(), &record));
    }

    struct SourceMailInvoker {
        seen: std::sync::Mutex<Vec<String>>,
        source: crate::execution_source::ExecutionSource,
    }

    #[async_trait::async_trait]
    impl crate::cron_scheduler::AgentInvoker for SourceMailInvoker {
        async fn invoke(&self, home: &Path,
            _registry: &Arc<tokio::sync::RwLock<duduclaw_agent::registry::AgentRegistry>>,
            agent: &str, prompt: &str) -> Result<String, String> {
            crate::claude_runner::invoke_recorded(home, agent, prompt,
                crate::cost_telemetry::RequestType::Cron,
                crate::claude_runner::execution_source_prepared_cli_test(home, agent, |turn| async move {
                    assert_eq!(crate::turn_context::execution_source_for(agent, &turn), Some(self.source.clone()));
                    // This is the route's real consumer, including persisted card creation.
                    let id = create_owner_bound(home, agent, request_for(agent, &turn)).await?.unwrap();
                    let record = ApprovalBroker::open(home)?.get(&id).await?.unwrap();
                    let binding = record.binding.as_ref().unwrap();
                    assert_eq!(binding.run_origin_kind, "scheduled");
                    assert_eq!(binding.decision_context.principal_id, self.source.owner_user_id);
                    assert_eq!(record.on_behalf_of.as_deref(),
                        Some(format!("user:{}", binding.decision_context.principal_id).as_str()));
                    assert!(binding.validate(&record.payload).is_ok());
                    assert!(!crate::approval::mail_requester::eligible(home, &record));
                    assert_eq!(crate::execution_source::source_for_approval(home, &record), Some(self.source.clone()));
                    assert!(crate::approval::owner_confirm::eligible(home, &record).is_some());
                    self.seen.lock().unwrap().push(turn);
                    // Empty reply avoids unrelated background memory extraction.
                    Ok(String::new())
                }),
            ).await
        }
    }

    #[tokio::test]
    async fn execution_source_real_cron_dispatch_reaches_mail_card() {
        let (home, agent, user) = fixture();
        // The non-admin cron gate must be able to read the configured default
        // before it can establish that this worker is not the main employee.
        std::fs::write(home.path().join("config.toml"), "[general]\ndefault_agent='main'\n").unwrap();
        crate::trigger_route::tests::write_agent(&home.path().join("agents"),
            &agent, "Scheduled mail", "", "worker", "");
        let mut registry = duduclaw_agent::registry::AgentRegistry::new(home.path().join("agents"));
        registry.scan().await.unwrap();
        assert!(registry.get(&agent).is_some(), "scheduled worker must load");
        let registry = Arc::new(tokio::sync::RwLock::new(registry));
        let store = Arc::new(crate::cron_store::CronStore::open(home.path()).unwrap());
        let mut row = crate::cron_store::CronTaskRow::new("source-mail-cron".into(), "Report".into(),
            agent.clone(), "0 9 * * 1".into(), "Send report".into());
        row.on_behalf_of = Some(format!("user:{user}"));
        row.created_by_user_id = Some(user);
        row.scoped_by_user_id = row.created_by_user_id.clone();
        row.cron_timezone = Some("Asia/Taipei".into());
        store.insert(&row).await.unwrap();
        let invoker = SourceMailInvoker { seen: Default::default(), source: crate::execution_source::cron(&row).unwrap() };
        crate::cron_scheduler::dispatch_cron_task_checked(home.path(), &store, &registry,
            &row, &invoker, None, None).await;
        let seen = invoker.seen.lock().unwrap().clone();
        let stored = store.get(&row.id).await.unwrap().unwrap();
        assert_eq!(seen.len(), 1, "cron must reach the actual mail consumer: status={:?}, error={:?}",
            stored.last_status, stored.last_error);
        assert!(crate::turn_context::execution_source_for(&agent, &seen[0]).is_none());
        assert_eq!(stored.last_status.as_deref(), Some("success"));
    }

    #[tokio::test]
    async fn execution_source_unregistered_runtime_has_no_decision_context_or_mail_card() {
        let (home, agent, user) = fixture();
        let context = crate::approval::DecisionContext { channel:"webchat".into(),
            account_id:"gateway".into(), conversation_id:"unregistered-session".into(), principal_id:user.clone() };
        crate::approval::CURRENT_DECISION_CONTEXT.scope(Some(context),
            crate::knowledge::turn_requesters::CURRENT_REQUESTER.scope(
                RequesterIdentity::DashboardUser { user_id:user },
                crate::claude_runner::invoke_recorded(home.path(), &agent, "work",
                    crate::cost_telemetry::RequestType::Chat, async {
                        let turn = duduclaw_memory::feedback::CURRENT_TURN_ID.with(Clone::clone).unwrap();
                        let _requester = crate::knowledge::turn_requesters::register_current_turn(&agent).unwrap();
                        assert!(crate::turn_context::decision_context_for(&agent, &turn).is_none());
                        assert!(crate::turn_context::target_for(&agent, &turn).is_none());
                        assert!(crate::turn_context::reply_channel_for(&agent, &turn).is_none());
                        assert!(create_owner_bound(home.path(), &agent, request_for(&agent, &turn)).await?.is_none());
                        Ok(String::new())
                    }),
            ),
        ).await.unwrap();
    }

    #[tokio::test]
    async fn execution_source_ingress_card_eligibility_survives_recorded_invocation() {
        let (home, agent, user) = fixture();
        let _turn = register(&agent, "unchanged-ingress", &user).await;
        let _requester = crate::knowledge::turn_requesters::register(&agent, "unchanged-ingress",
            RequesterIdentity::DashboardUser { user_id:user }).unwrap();
        duduclaw_memory::feedback::CURRENT_TURN_ID.scope(Some("unchanged-ingress".into()),
            crate::claude_runner::invoke_recorded(home.path(), &agent, "work",
                crate::cost_telemetry::RequestType::Chat, async {
                    let id = create_owner_bound(home.path(), &agent, request_for(&agent, "unchanged-ingress")).await?.unwrap();
                    let record = ApprovalBroker::open(home.path())?.get(&id).await?.unwrap();
                    assert_eq!(record.binding.as_ref().unwrap().run_origin_kind, "ingress");
                    assert!(crate::approval::mail_requester::eligible(home.path(), &record));
                    Ok(String::new())
                }),
        ).await.unwrap();
    }

    #[tokio::test]
    async fn execution_source_tool_arguments_cannot_stamp_interactive_or_unknown_turns() {
        let (home, agent, user) = fixture();
        let _turn = register(&agent, "source-forgery", &user).await;
        let _requester = crate::knowledge::turn_requesters::register(&agent, "source-forgery",
            RequesterIdentity::DashboardUser { user_id:user }).unwrap();
        for turn in ["source-forgery", "invented-source"] {
            let mut request = request_for(&agent, turn);
            request.payload["execution_source"] = json!({"kind":"cron", "id":"forged"});
            request.payload["arguments"]["source_kind"] = json!("cron");
            request.payload["arguments"]["run_origin_kind"] = json!("scheduled");
            request.payload["action_grant"] = crate::approval::action_grant::ActionGrant::build(
                &agent, "mail_send", &request.payload).to_json();
            let result = create_owner_bound(home.path(), &agent, request).await.unwrap();
            if turn == "source-forgery" {
                let record = ApprovalBroker::open(home.path()).unwrap().get(&result.unwrap()).await.unwrap().unwrap();
                assert_eq!(record.binding.unwrap().run_origin_kind, "ingress");
            } else { assert!(result.is_none()); }
            assert!(crate::turn_context::execution_source_for(&agent, turn).is_none());
        }
        assert!(serde_json::from_value::<OwnerRequest>(json!({"turn_id":"source-forgery",
            "summary":"forged", "payload":{}, "ttl_seconds":300,
            "execution_source":{"kind":"cron"}})).is_err());
    }

    #[tokio::test]
    async fn mail_approval_route_binds_only_the_registered_human_and_exact_arguments() {
        let (home, agent, user) = fixture();
        let _turn = register(&agent, "live", &user).await;
        let _requester = crate::knowledge::turn_requesters::register(&agent, "live",
            RequesterIdentity::DashboardUser { user_id:user.clone() }).unwrap();
        let request = request_for(&agent, "live");
        let expected = request.payload["arguments"].clone();
        let id = create_owner_bound(home.path(), &agent, request).await.unwrap().unwrap();
        let broker = ApprovalBroker::open(home.path()).unwrap();
        let record = broker.get(&id).await.unwrap().unwrap();
        assert_eq!(record.payload["arguments"], expected);
        assert_eq!(record.on_behalf_of, Some(format!("user:{user}")));
        assert_eq!(record.binding.as_ref().unwrap().run_id, "live");
        assert_eq!(record.binding.as_ref().unwrap().decision_context.principal_id, user);
        assert!(crate::approval::mail_requester::eligible(home.path(), &record));
        assert!(create_owner_bound(home.path(), "different-agent", request_for("different-agent", "live")).await.unwrap().is_none());
        assert!(create_owner_bound(home.path(), &agent, request_for(&agent, "invented-turn")).await.unwrap().is_none());
        let mut changed = request_for(&agent, "live");
        changed.payload["arguments"]["to"] = json!("other@example.com");
        assert!(create_owner_bound(home.path(), &agent, changed).await.is_err());
    }

    #[tokio::test]
    async fn mail_approval_keeps_simulation_and_task_contract_in_the_persisted_record() {
        let (home, agent, user) = fixture();
        let _turn = register(&agent, "task-turn", &user).await;
        let _requester = crate::knowledge::turn_requesters::register(&agent, "task-turn",
            RequesterIdentity::DashboardUser { user_id:user }).unwrap();
        let store = crate::task_store::TaskStore::open(home.path()).unwrap();
        let task = crate::task_store::TaskRow::new("mail-task".into(), "Send report".into(),
            String::new(), "medium".into(), agent.clone(), "human".into());
        store.insert_task(&task).await.unwrap();
        let mut request = request_for(&agent, "task-turn");
        request.payload["task_id"] = json!("mail-task");
        request.simulation = Some(json!({"world_state_change":"The report is delivered", "risk_points":["External recipient"]}));
        let id = create_owner_bound(home.path(), &agent, request).await.unwrap().unwrap();
        let broker = ApprovalBroker::open(home.path()).unwrap();
        let row = broker.get(&id).await.unwrap().unwrap();
        assert_eq!(row.simulation.unwrap()["world_state_change"], "The report is delivered");
        let binding = row.binding.unwrap();
        assert_eq!(binding.task_id.as_deref(), Some("mail-task"));
        assert_eq!(binding.task_snapshot_hash.as_deref(), Some(task.authority_snapshot_hash().as_str()));
        store.update_task("mail-task", &json!({"title":"Changed contract"})).await.unwrap();
        assert!(broker.decide_bound(&id, &binding.decision_context, true).await.is_err());
    }

    #[tokio::test]
    async fn mail_approval_dispatch_refuses_a_task_contract_changed_after_approval() {
        use crate::approval::action_grant::{ActionGrant, verify_and_consume};
        let (home, agent, user) = fixture();
        let _turn = register(&agent, "dispatch-turn", &user).await;
        let _requester = crate::knowledge::turn_requesters::register(&agent, "dispatch-turn",
            RequesterIdentity::DashboardUser { user_id:user }).unwrap();
        let store = crate::task_store::TaskStore::open(home.path()).unwrap();
        let task = crate::task_store::TaskRow::new("dispatch-task".into(), "Send report".into(),
            String::new(), "medium".into(), agent.clone(), "human".into());
        store.insert_task(&task).await.unwrap();
        let mut request = request_for(&agent, "dispatch-turn");
        request.payload["task_id"] = json!("dispatch-task");
        let grant = ActionGrant::build(&agent, "mail_send", &request.payload);
        let id = create_owner_bound(home.path(), &agent, request).await.unwrap().unwrap();
        let broker = ApprovalBroker::open(home.path()).unwrap();
        let binding = broker.get(&id).await.unwrap().unwrap().binding.unwrap();
        broker.decide_bound(&id, &binding.decision_context, true).await.unwrap();
        store.update_task("dispatch-task", &json!({"title":"Different approved work"})).await.unwrap();
        assert!(verify_and_consume(&broker, &id, &grant).await.is_err());
        assert_eq!(broker.get(&id).await.unwrap().unwrap().status, crate::approval::ApprovalStatus::Approved,
            "a changed task contract never consumes a dispatch grant");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn mail_approval_route_uses_the_verified_line_company_user_and_exact_target() {
        let (home, agent, user) = fixture();
        let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
        db.bind_channel_identity(&user, "line", "line-human", true).unwrap();
        let context = crate::approval::DecisionContext { channel:"line".into(), account_id:"company-line-oa".into(),
            conversation_id:"line-human".into(), principal_id:"line-human".into() };
        let target = crate::approval::TrustedReplyTarget::new(context.clone(), "synthetic-line-token".into(),
            "line-human".into(), None).map(|target| target.with_chat_type(Some("user")));
        let turn = crate::approval::scope_trusted_reply(target,
            duduclaw_memory::feedback::CURRENT_SESSION_ID.scope(Some("line:line-human".into()), async {
                crate::turn_context::register(&agent, "line-turn", "line:line-human").unwrap()
            }),
        ).await;
        let _requester = crate::knowledge::turn_requesters::register(&agent, "line-turn",
            RequesterIdentity::ChannelUser { channel:"line".into(), chat:"line-human".into(),
                sender:"line-human".into(), user_id:Some(user.clone()), attested_private:false }).unwrap();
        assert_eq!(crate::turn_context::target_for(&agent, "line-turn").unwrap().context, context);
        let id = create_owner_bound(home.path(), &agent, request_for(&agent, "line-turn")).await.unwrap().unwrap();
        // End the registered transport before yielding to the detached notifier:
        // this current-thread test exercises authority without contacting LINE.
        drop(turn);
        let broker = ApprovalBroker::open(home.path()).unwrap();
        let row = broker.get(&id).await.unwrap().unwrap();
        assert_eq!(row.binding.as_ref().unwrap().decision_context, context);
        assert_eq!(row.on_behalf_of, Some(format!("user:{user}")));
        assert!(crate::approval::mail_requester::eligible(home.path(), &row));
        let mut other_person = context.clone();
        other_person.principal_id = "different-line-human".into();
        assert!(broker.decide_bound(&id, &other_person, true).await.is_err());
        broker.decide_bound(&id, &context, true).await.unwrap();
        assert_eq!(broker.get(&id).await.unwrap().unwrap().status, crate::approval::ApprovalStatus::Approved);
    }

    #[tokio::test]
    async fn mail_approval_route_never_binds_system_visitors_unverified_or_disabled_turns() {
        let (home, agent, user) = fixture();
        let _turn = register(&agent, "live", &user).await;
        for identity in [RequesterIdentity::Unknown,
            RequesterIdentity::System { kind:"cron".into(), on_behalf_of:Some(user.clone()) },
            RequesterIdentity::ChannelUser { channel:"odoolivechat".into(), chat:"visitor".into(),
                sender:user.clone(), user_id:Some(user.clone()), attested_private:false },
            RequesterIdentity::ChannelUser { channel:"webchat".into(), chat:"visitor".into(),
                sender:user.clone(), user_id:None, attested_private:false },
            RequesterIdentity::DashboardUser { user_id:"another-user".into() },
        ] {
            let _requester = crate::knowledge::turn_requesters::register(&agent, "live", identity).unwrap();
            assert!(create_owner_bound(home.path(), &agent, request_for(&agent, "live")).await.unwrap().is_none());
        }
        let _requester = crate::knowledge::turn_requesters::register(&agent, "live",
            RequesterIdentity::DashboardUser { user_id:user }).unwrap();
        for config in ["[security]\nmail_requester_approval=false", "[security", "[security]\nmail_requester_approval='true'"] {
            std::fs::write(home.path().join("config.toml"), config).unwrap();
            assert!(create_owner_bound(home.path(), &agent, request_for(&agent, "live")).await.unwrap().is_none());
        }
        assert!(!duduclaw_core::private_sqlite::approvals_db_path(home.path()).exists());
    }

    #[tokio::test]
    async fn mail_approval_public_webchat_even_linked_never_gets_requester_authority() {
        let (home, agent, user) = fixture();
        let _turn = register(&agent, "public", &user).await;
        let _requester = crate::knowledge::turn_requesters::register(&agent, "public",
            RequesterIdentity::ChannelUser { channel:"webchat".into(), chat:"visitor".into(),
                sender:user.clone(), user_id:Some(user), attested_private:false }).unwrap();
        assert!(create_owner_bound(home.path(), &agent, request_for(&agent, "public")).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn mail_approval_group_transport_never_receives_private_card() {
        for (channel, kind) in [("line", Some("group")), ("telegram", Some("supergroup")), ("line", None)] {
            let (home, agent, user) = fixture();
            let db = duduclaw_auth::UserDb::new(&home.path().join("users.db")).unwrap();
            db.bind_channel_identity(&user, channel, "human", true).unwrap();
            let provider = crate::test_channel_provider::TestChannelProvider::start().await;
            let context = crate::approval::DecisionContext { channel:channel.into(), account_id:"account".into(),
                conversation_id:"group".into(), principal_id:"human".into() };
            let target = crate::approval::TrustedReplyTarget::new(context.clone(), provider.token.clone(), "group".into(), None)
                .map(|target| target.with_chat_type(kind));
            let _turn = crate::approval::scope_trusted_reply(target,
                duduclaw_memory::feedback::CURRENT_SESSION_ID.scope(Some("group-session".into()), async {
                    crate::turn_context::register(&agent, "group-turn", &format!("{channel}:group")).unwrap()
                }),
            ).await;
            let _requester = crate::knowledge::turn_requesters::register(&agent, "group-turn",
                RequesterIdentity::ChannelUser { channel:channel.into(), chat:"group".into(), sender:"human".into(), user_id:Some(user), attested_private:false }).unwrap();
            let id = create_owner_bound(home.path(), &agent, request_for(&agent, "group-turn")).await.unwrap().unwrap();
            let broker = ApprovalBroker::open(home.path()).unwrap();
            let row = broker.get(&id).await.unwrap().unwrap();
            assert!(!crate::approval::mail_requester::eligible(home.path(), &row));
            assert!(broker.decide_bound(&id, &context, true).await.is_err());
            broker.push_new_request(&row).await;
            for request in provider.requests() {
                let text = request.body["text"].as_str()
                    .or_else(|| request.body["messages"][0]["text"].as_str()).unwrap();
                assert_eq!(text, crate::approval::owner_confirm::deliver::GROUP_NOTICE,
                    "the group may receive only the fixed notice, never mail content");
                assert!(request.body.get("reply_markup").is_none());
            }
        }
    }

    #[test]
    fn mail_approval_caller_cannot_supply_audience_attestation() {
        let request = request_for("alice", "turn");
        let mut value = json!({"turn_id":request.turn_id, "summary":request.summary,
            "payload":request.payload, "ttl_seconds":300, "simulation":null});
        value["conversation_audience"] = json!("private");
        assert!(serde_json::from_value::<OwnerRequest>(value).is_err());
    }

    #[tokio::test]
    async fn mail_approval_transport_requires_signature_and_rejects_caller_identity_fields() {
        use crate::computer_use_sessions::auth::{AGENT_ID_HEADER, NONCE_HEADER};
        let (home, agent, user) = fixture();
        let identity = duduclaw_core::ensure_identity_key(home.path()).unwrap();
        let key = crate::mcp_internal_key::ensure_internal_mcp_key_for_gateway(home.path(), "127.0.0.1:18789".parse().unwrap(), true, None).unwrap();
        let state = RouteState::new(home.path().into());
        let _turn = register(&agent, "live", &user).await;
        let _requester = crate::knowledge::turn_requesters::register(&agent, "live",
            RequesterIdentity::DashboardUser { user_id:user.clone() }).unwrap();
        let token = duduclaw_core::mint_identity_token(&identity, &agent);
        for (signed, forged_context, expected) in [(false,false,StatusCode::UNAUTHORIZED),
            (true,true,StatusCode::BAD_REQUEST), (true,false,StatusCode::OK)] {
            let req = request_for(&agent, "live");
            let mut data = json!({"turn_id":req.turn_id,"summary":req.summary,"payload":req.payload,"ttl_seconds":300,"simulation":null});
            if forged_context { data["decision_context"] = json!({"principal_id":user}); }
            let body = serde_json::to_vec(&data).unwrap();
            let timestamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs().to_string();
            let nonce = uuid::Uuid::new_v4().simple().to_string();
            let signature = duduclaw_core::internal_request_signature(key.as_bytes(), &agent, &token, &timestamp, &nonce, &body);
            let mut headers = HeaderMap::new();
            if signed {
                for (name,value) in [(AGENT_ID_HEADER,agent.as_str()),(TIMESTAMP_HEADER,timestamp.as_str()),
                    (NONCE_HEADER,nonce.as_str()),(SIGNATURE_HEADER,signature.as_str())] {
                    headers.insert(name,value.parse().unwrap());
                }
            }
            let response = handle(&state, "127.0.0.1:50001".parse().unwrap(), &headers, &body).await;
            assert_eq!(response.status(),expected);
            if expected == StatusCode::OK {
                let sig = response.headers()[duduclaw_core::egress_guard::RESPONSE_SIGNATURE_HEADER].to_str().unwrap().to_owned();
                let bytes = axum::body::to_bytes(response.into_body(),4096).await.unwrap();
                assert!(duduclaw_core::verify_internal_request_signature(key.as_bytes(), &agent, &token,
                    duduclaw_core::egress_guard::RESPONSE_DOMAIN, &nonce, &bytes, &sig));
                let value: Value = serde_json::from_slice(&bytes).unwrap();
                assert!(value["approval_id"].as_str().is_some());
                assert_eq!(handle(&state,"127.0.0.1:50001".parse().unwrap(),&headers,&body).await.status(),StatusCode::TOO_MANY_REQUESTS);
            }
        }
    }
}
