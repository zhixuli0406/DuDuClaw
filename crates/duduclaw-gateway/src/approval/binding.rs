//! Typed requests and immutable authorization snapshots. Transport is never authority.
use super::*;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind {
    #[default]
    Approval,
    Question,
    Invalid,
}
impl RequestKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approval => "approval",
            Self::Question => "question",
            Self::Invalid => "invalid",
        }
    }
    pub(crate) fn from_db(s: &str) -> Self {
        match s {
            "approval" => Self::Approval,
            "question" => Self::Question,
            _ => Self::Invalid,
        }
    }
}

/// `action_kind` of a workflow activation card. Accepting a workflow version
/// grants a standing authority, so only a current Admin decides it, through
/// the dashboard or the verified chat-admin decision service.
pub const WORKFLOW_ACTIVATION_KIND: &str = "workflow_activation";

/// ChatAdmin entries come only from the decision service after live Active
/// Admin, handshake, configuration and receipt preflight checks. Transport
/// context alone never confers this authority (including for egress cards).
#[derive(Clone, Copy)]
pub(crate) enum BoundAuthority<'a> {
    Channel,
    Dashboard(&'a duduclaw_auth::UserContext),
    ChatAdmin(&'a super::chat_admin::LedgerEntry),
    Owner(&'a super::owner_confirm::OwnerProof),
}

fn is_activation_payload(payload: &Value) -> bool {
    payload.get("kind").and_then(Value::as_str) == Some(WORKFLOW_ACTIVATION_KIND)
}

/// Set exclusively by a verified inbound adapter. No credential is stored here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionContext {
    pub channel: String,
    pub account_id: String,
    pub conversation_id: String,
    pub principal_id: String,
}
impl DecisionContext {
    pub fn validate(&self) -> Result<(), String> {
        for v in [
            &self.channel,
            &self.account_id,
            &self.conversation_id,
            &self.principal_id,
        ] {
            if v.is_empty() || v.len() > 512 || v.chars().any(char::is_control) {
                return Err("incomplete decision identity".into());
            }
        }
        Ok(())
    }
}

tokio::task_local! { pub static CURRENT_DECISION_CONTEXT: Option<DecisionContext>; }

/// Captured only from authenticated adapter metadata; absent/unknown is never private.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversationAudience {
    Private,
    #[default]
    MultiParty,
}
impl ConversationAudience {
    pub fn is_multi_party(&self) -> bool { *self == Self::MultiParty }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionBinding {
    pub schema_version: u32,
    pub run_id: String,
    #[serde(default)]
    pub run_origin_kind: String,
    pub actor_principal: String,
    #[serde(default, skip_serializing_if = "ConversationAudience::is_multi_party")]
    pub conversation_audience: ConversationAudience,
    pub decision_context: DecisionContext,
    pub task_id: Option<String>,
    pub task_revision: Option<i64>,
    pub task_snapshot_hash: Option<String>,
    pub payload_hash: String,
    pub policy_revision: String,
    pub cwd: Option<String>,
    pub environment_hash: String,
    pub file_hashes: std::collections::BTreeMap<String, String>,
    pub expires_at: String,
    pub resume_handler: String,
    pub resume_version: u32,
}
impl ExecutionBinding {
    pub fn validate(&self, payload: &Value) -> Result<(), String> {
        self.decision_context.validate()?;
        if self.schema_version != 1
            || self.resume_version != 1
            || self.run_id.is_empty()
            || !matches!(
                self.run_origin_kind.as_str(),
                "ingress" | "computer_session" | "workflow" | "scheduled"
            )
            || self.actor_principal.is_empty()
            || self.policy_revision.is_empty()
            || self.environment_hash.is_empty()
            || self.payload_hash != payload_hash(payload)
            || !matches!(
                self.resume_handler.as_str(),
                "live_only_v1"
                    | "computer_reobserve_v1"
                    | "workflow_v1"
                    | "goal_kickoff_v1"
                    | "question_data_v1"
            )
            || self.task_id.is_some() != self.task_revision.is_some()
            || self.task_id.is_some() != self.task_snapshot_hash.is_some()
        {
            return Err("invalid or unsupported execution binding".into());
        }
        let expiry =
            DateTime::parse_from_rfc3339(&self.expires_at).map_err(|_| "invalid expiry")?;
        if expiry <= Utc::now() {
            return Err("request expired".into());
        }
        Ok(())
    }
    pub(super) fn validate_host_files(&self) -> Result<(), String> {
        if let Some(cwd) = self.cwd.as_deref() {
            if !Path::new(cwd).is_absolute() || !Path::new(cwd).is_dir() {
                return Err("execution cwd unavailable".into());
            }
        }
        for (path, expected) in &self.file_hashes {
            let path = Path::new(path);
            let path = if path.is_absolute() {
                path.to_path_buf()
            } else {
                Path::new(
                    self.cwd
                        .as_deref()
                        .ok_or("relative file binding requires cwd")?,
                )
                .join(path)
            };
            let bytes = std::fs::read(path).map_err(|_| "bound file unreadable")?;
            if hex::encode(Sha256::digest(bytes)) != *expected {
                return Err("bound file changed".into());
            }
        }
        Ok(())
    }
    pub fn digest(&self) -> String {
        payload_hash(&serde_json::to_value(self).expect("serializable binding"))
    }
}

/// Canonical key order makes identical typed JSON stable across writers.
pub fn payload_hash(value: &Value) -> String {
    fn canonical(v: &Value) -> Value {
        match v {
            Value::Object(m) => {
                let sorted: std::collections::BTreeMap<_, _> =
                    m.iter().map(|(k, v)| (k.clone(), canonical(v))).collect();
                serde_json::to_value(sorted).unwrap()
            }
            Value::Array(a) => Value::Array(a.iter().map(canonical).collect()),
            _ => v.clone(),
        }
    }
    hex::encode(Sha256::digest(canonical(value).to_string().as_bytes()))
}

/// Authority snapshot re-read by the host immediately before claim and
/// execute: a hash of the normalized authority fields only (see
/// `policy_snapshot`). Missing mandatory agent policy or unreadable policy
/// fails closed; no secrets are exposed.
pub fn policy_revision(home: &Path, actor: &str) -> Result<String, String> {
    Ok(super::policy_snapshot::revision_of(
        &super::policy_snapshot::policy_digests(home, actor)?,
    ))
}

/// Parsed-only policy fingerprint for protected execution admission.
pub fn strict_policy_revision(home: &Path, actor: &str) -> Result<String, String> {
    super::policy_snapshot::strict_revision(home, actor)
}

impl ApprovalBroker {
    /// Commit before notifying: an immediate reply can never race a missing row.
    pub async fn request_bound(
        &self,
        kind: RequestKind,
        agent_id: &str,
        summary: &str,
        payload: Value,
        binding: ExecutionBinding,
    ) -> Result<ApprovalId, String> {
        let rec = self
            .bound_record(ApprovalId::new(), kind, agent_id, summary, payload, binding)
            .await?;
        self.store.insert(&rec).await?;
        // Bound callers own delivery to the exact configured account; no fallback fan-out.
        Ok(rec.id)
    }

    /// Same as [`Self::request_bound`] but keyed: the id is derived from
    /// `key`, so a retry after a crash or a lost reply returns the one
    /// existing card instead of creating a second decidable card. A stored
    /// card with a different kind, actor, payload or binding is refused.
    pub async fn request_bound_keyed(
        &self,
        key: &str,
        kind: RequestKind,
        agent_id: &str,
        summary: &str,
        payload: Value,
        binding: ExecutionBinding,
    ) -> Result<ApprovalId, String> {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(format!("duduclaw-keyed-approval:{key}").as_bytes());
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        let id = ApprovalId::from(
            uuid::Builder::from_random_bytes(bytes)
                .into_uuid()
                .to_string(),
        );
        let rec = self
            .bound_record(id, kind, agent_id, summary, payload, binding)
            .await?;
        self.store.insert_if_absent(&rec).await?;
        let stored = self.get(&rec.id).await?.ok_or("keyed request missing")?;
        if stored.request_kind != rec.request_kind
            || stored.agent_id != rec.agent_id
            || stored.binding != rec.binding
            || payload_hash(&stored.payload) != payload_hash(&rec.payload)
        {
            return Err("keyed request already exists with a different contract".into());
        }
        Ok(stored.id)
    }

    pub(super) async fn bound_record(
        &self,
        id: ApprovalId,
        kind: RequestKind,
        agent_id: &str,
        summary: &str,
        payload: Value,
        binding: ExecutionBinding,
    ) -> Result<ApprovalRecord, String> {
        if kind == RequestKind::Invalid {
            return Err("invalid request kind".into());
        }
        binding.validate(&payload)?;
        if agent_id != binding.actor_principal {
            return Err("request actor does not own the employee identity".into());
        }
        self.validate_task_snapshot(&binding).await?;
        let now = Utc::now();
        let expiry = DateTime::parse_from_rfc3339(&binding.expires_at)
            .map_err(|_| "invalid expiry")?
            .with_timezone(&Utc);
        Ok(ApprovalRecord {
            id,
            agent_id: agent_id.into(),
            action_kind: if kind == RequestKind::Question {
                "bound_question"
            } else if is_activation_payload(&payload) {
                WORKFLOW_ACTIVATION_KIND
            } else {
                "bound_action"
            }
            .into(),
            summary: duduclaw_security::credential_detect::mask(summary),
            payload,
            status: ApprovalStatus::Pending,
            created_at: now.to_rfc3339(),
            decided_at: None,
            decided_by: None,
            ttl_seconds: (expiry - now).num_seconds().max(1),
            notify_channel: Some(binding.decision_context.channel.clone()),
            notify_chat_id: Some(binding.decision_context.conversation_id.clone()),
            reminded_at: None,
            simulation: None,
            request_kind: kind,
            binding: Some(binding),
            answer: None,
            invalidated_reason: None,
            on_behalf_of: raising_principal(),
            execution_result: None,
        })
    }

    pub(super) async fn validate_task_snapshot(&self, binding: &ExecutionBinding) -> Result<(), String> {
        if let Some(id) = binding.task_id.as_ref() {
            let home = self.home_dir().ok_or("task requires durable store")?;
            let store = crate::task_store::TaskStore::open(&home)?;
            let snapshot = store.authority_snapshot(id).await?.ok_or("task missing")?;
            if !snapshot.eligible
                || Some(snapshot.revision) != binding.task_revision
                || Some(snapshot.hash) != binding.task_snapshot_hash
            {
                return Err("task contract changed or task is closed".into());
            }
        }
        Ok(())
    }

    pub async fn decide_bound(
        &self,
        id: &ApprovalId,
        context: &DecisionContext,
        approve: bool,
    ) -> Result<(), String> {
        self.resolve_bound(
            id,
            context,
            RequestKind::Approval,
            if approve {
                ApprovalStatus::Approved
            } else {
                ApprovalStatus::Denied
            },
            None,
            BoundAuthority::Channel,
        )
        .await
    }
    pub async fn answer_question(
        &self,
        id: &ApprovalId,
        context: &DecisionContext,
        answer: Value,
    ) -> Result<(), String> {
        let text = answer.as_str().ok_or("question answer must be text")?;
        if text.trim().is_empty() || text.len() > 8192 {
            return Err("question answer empty or too long".into());
        }
        let row = self.get(id).await?.ok_or("request not found")?;
        if let Some(options) = row.payload.get("options").and_then(Value::as_array) {
            if options.is_empty()
                || !options.iter().all(Value::is_string)
                || !options.contains(&answer)
            {
                return Err("answer is not an offered option".into());
            }
        }
        self.resolve_bound(
            id,
            context,
            RequestKind::Question,
            ApprovalStatus::Answered,
            Some(answer),
            BoundAuthority::Channel,
        )
        .await
    }
    async fn resolve_bound(
        &self,
        id: &ApprovalId,
        context: &DecisionContext,
        kind: RequestKind,
        status: ApprovalStatus,
        answer: Option<Value>,
        authority: BoundAuthority<'_>,
    ) -> Result<(), String> {
        context.validate()?;
        if let Some(value) = &answer {
            require_credential_free_payload(value)?;
        }
        let rec = self.get(id).await?.ok_or("request not found")?;
        // Delivered owner cards may only use the receipt-bound owner decision
        // service, never the legacy requester/text lane (including denial).
        if matches!(authority, BoundAuthority::Channel)
            && super::chat_admin::receipts::has_owner_for_approval(&self.store, id).await? {
            return Err("請按確認卡上的按鈕；目前也可到網頁處理。".into());
        }
        if let BoundAuthority::Owner(proof) = authority {
            let home = self.home_dir().ok_or("owner confirmation requires durable identity")?;
            super::owner_confirm::ledger::validate_decision(&home, &rec, proof, status == ApprovalStatus::Approved)?;
        }
        if let BoundAuthority::ChatAdmin(entry) = authority {
            self.store.validate_bound_chat_decision(&rec, entry)?;
        }
        if rec.action_kind == crate::admin_ai::card::ACTION_KIND {
            let home = self.home_dir().ok_or(crate::admin_ai::REFUSAL)?;
            let user = match authority {
                BoundAuthority::Dashboard(ctx) => ctx.user_id.clone(),
                BoundAuthority::ChatAdmin(entry) => entry.user_id.to_string(),
                BoundAuthority::Channel | BoundAuthority::Owner(_) => return Err(crate::admin_ai::REFUSAL.into()),
            };
            if !crate::admin_ai::may_decide(&home, &rec, &user) { return Err(crate::admin_ai::REFUSAL.into()); }
        }
        if crate::google_identity::member_card::is_member_card(&rec) {
            let home = self.home_dir().ok_or("Chat confirmation home unavailable")?;
            if !crate::google_identity::member_card::eligible(&home, &rec) { return Err("Chat confirmation changed".into()); }
            if matches!(authority, BoundAuthority::ChatAdmin(_)) {
                return Err("Only the requesting member may confirm".into());
            }
            if let BoundAuthority::Dashboard(ctx) = authority {
                if !crate::google_identity::member_card::may_decide(&home, &rec, &ctx.user_id) { return Err("Only the requesting member may confirm".into()); }
            } else if matches!(authority, BoundAuthority::Channel) && rec.binding.as_ref().is_none_or(|b| b.conversation_audience != super::ConversationAudience::Private) {
                return Err("Confirm privately in My Connections".into());
            }
        }
        if super::is_outbound_data_card(&rec) {
            match authority {
                BoundAuthority::Dashboard(ctx) => {
                    self.require_outbound_reviewer(ctx, &rec)?;
                }
                // The service verified the Admin or owner; channel metadata alone grants neither.
                BoundAuthority::ChatAdmin(_) | BoundAuthority::Owner(_) => (),
                BoundAuthority::Channel => {
                    if !self.home_dir().is_some_and(|home| super::mail_requester::eligible(&home, &rec)) {
                        return Err("outgoing data approval requires a dashboard Admin".into());
                    }
                }
            }
        }
        let binding = rec
            .binding
            .as_ref()
            .ok_or("legacy request has no authorization binding")?;
        binding.validate(&rec.payload)?;
        if rec.request_kind != kind || (matches!(authority, BoundAuthority::Channel) && &binding.decision_context != context)
        {
            return Err("request kind or decision identity mismatch".into());
        }
        // An activation is decided by a current, authenticated Admin, never
        // by a channel press, whatever the press's context says.
        if (rec.action_kind == WORKFLOW_ACTIVATION_KIND || is_activation_payload(&rec.payload))
            && matches!(authority, BoundAuthority::Channel | BoundAuthority::Owner(_))
        {
            return Err("workflow activation is decided by an Admin in the dashboard".into());
        }
        if let Some(home) = self.home_dir() {
            if policy_revision(&home, &binding.actor_principal)? != binding.policy_revision {
                return Err("policy changed; request a new approval".into());
            }
        }
        if rec.payload["name"] == "mail_send" && super::is_outbound_data_card(&rec)
            && binding.run_origin_kind == "ingress" && binding.resume_handler == "live_only_v1" {
            let home = self.home_dir().ok_or("mail policy home unavailable")?;
            if super::mail_requester::environment_hash(&home, &rec.agent_id, &binding.run_id)? != binding.environment_hash {
                return Err("mail policy changed; request a new approval".into());
            }
        }
        binding.validate_host_files()?;
        self.validate_task_snapshot(binding).await?;
        let mut outbound_reviewer = None;
        let mut standing_events = Vec::new();
        {
            let mut conn = self.store.conn.lock().await;
            self.attach_tasks(&conn, binding)?;
            let resume_workflow = self.attach_workflow_for_resume(&conn, binding)?;
            let tx = begin_live_write(&mut conn)?;
            Self::check_task(&tx, binding)?;
            let current = super::store::record_in_connection(&tx, id)?.ok_or("request missing")?;
            if current.status != ApprovalStatus::Pending || current.is_stale(Utc::now()) {
                return Err("request expired or decided concurrently".into());
            }
            if super::is_outbound_data_card(&current) {
                if let BoundAuthority::Dashboard(ctx) = authority {
                    outbound_reviewer = Some(self.require_outbound_reviewer(ctx, &current)?);
                }
            }
            if matches!(authority, BoundAuthority::Channel) {
                let owner_card: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM chat_admin_cards WHERE approval_id=?1 AND purpose='rm028')",
                    [id.as_str()], |row| row.get(0)).map_err(|e| format!("read owner receipt: {e}"))?;
                if owner_card { return Err("請按確認卡上的按鈕；目前也可到網頁處理。".into()); }
            }
            check_expected_digest(&current)?;
            if current.action_kind == crate::admin_ai::card::ACTION_KIND {
                let home = self.home_dir().ok_or(crate::admin_ai::REFUSAL)?;
                let user = match authority {
                    BoundAuthority::Dashboard(ctx) => ctx.user_id.clone(),
                    BoundAuthority::ChatAdmin(entry) => entry.user_id.to_string(),
                    BoundAuthority::Channel | BoundAuthority::Owner(_) => return Err(crate::admin_ai::REFUSAL.into()),
                };
                if !crate::admin_ai::may_decide(&home, &current, &user) {
                    return Err(crate::admin_ai::REFUSAL.into());
                }
            }
            if let BoundAuthority::ChatAdmin(entry) = authority {
                // Re-read classification, requester exceptions and the receipt
                // digest under the write transaction; this helper never locks.
                self.store.validate_bound_chat_decision(&current, entry)?;
                if current.action_kind == crate::admin_ai::card::ACTION_KIND
                    && !crate::admin_ai::receipt_matches(&tx, &current, entry) {
                    return Err(crate::admin_ai::REFUSAL.into());
                }
            }
            if let BoundAuthority::Owner(proof) = authority {
                let home = self.home_dir().ok_or("owner confirmation requires durable identity")?;
                super::owner_confirm::ledger::validate_in_transaction(
                    &home, &tx, &current, proof, status == ApprovalStatus::Approved,
                )?;
            }
            let decided_at = Utc::now().to_rfc3339();
            let decided_by = match authority {
                BoundAuthority::Owner(proof) => proof.decided_by()?,
                BoundAuthority::Dashboard(ctx) => format!("dashboard:{}", ctx.user_id),
                BoundAuthority::ChatAdmin(entry) => entry.decided_by().to_string(),
                BoundAuthority::Channel if super::is_outbound_data_card(&rec) =>
                    format!("requester:{}:{}", context.channel, context.principal_id),
                BoundAuthority::Channel => format!("{}:{}", context.channel, context.principal_id),
            };
            let n = tx
                .execute(
                    &format!("UPDATE approvals SET status=?1, decided_at=?2, decided_by=?3, answer_json=?4
                WHERE id=?5 AND status='pending' AND request_kind=?6 AND binding_json=?7
                AND {live_origin}
                AND julianday(?2) < julianday(json_extract(binding_json,'$.expires_at'))
                AND julianday(?2) < julianday(created_at) + ttl_seconds/86400.0",
                        live_origin = super::turn_origin::LIVE_ORIGIN_SQL),
                    params![
                        status.as_str(),
                        decided_at,
                        decided_by,
                        answer.as_ref().map(Value::to_string),
                        id.as_str(),
                        kind.as_str(),
                        serde_json::to_string(binding).unwrap()
                    ],
                )
                .map_err(|e| e.to_string())?;
            if n != 1 {
                return Err("request expired or decided concurrently".into());
            }
            super::lifecycle::record_resolution(&tx, id, status)?;
            if let BoundAuthority::ChatAdmin(entry) = authority {
                super::chat_admin::ledger::insert_and_consume(
                    &tx, id, status == ApprovalStatus::Approved, entry, &decided_at,
                )?;
            }
            if let BoundAuthority::Owner(proof) = authority {
                super::owner_confirm::ledger::insert(
                    &tx, id, status == ApprovalStatus::Approved, proof, answer.as_ref(), &decided_at,
                )?;
                let home = self.home_dir().ok_or("standing policy home missing")?;
                standing_events = super::standing_send::issuance::in_transaction(
                    &home, &tx, &current, proof.user_id(), status == ApprovalStatus::Approved)?;
            }
            // A decision on a workflow step wakes the same run in the same
            // transaction; the runner still re-checks every gate on resume.
            if resume_workflow {
                Self::write_workflow_resume(&tx, binding, id)?;
            }
            commit_live_write(tx)?;
        }
        if !standing_events.is_empty() {
            let home = self.home_dir().ok_or("standing policy home missing")?;
            for mut event in standing_events {
                event.details["phase"] = serde_json::json!("committed");
                super::standing_send::issuance::audit(&home, &event)?;
            }
        }
        if super::is_outbound_data_card(&rec) && let Some(home) = self.home_dir() {
            if let Some(ctx) = outbound_reviewer {
                super::outbound::audit(&home, &rec, &ctx.user_id, ctx.is_admin(), Some(status == ApprovalStatus::Approved));
            } else if let BoundAuthority::ChatAdmin(entry) = authority {
                super::outbound::audit(&home, &rec, &entry.user_id.to_string(), true, Some(status == ApprovalStatus::Approved));
            }
        }
        self.store.emit_lifecycle("approval.decided", &rec, status).await;
        Ok(())
    }

    pub(crate) fn require_current_dashboard_role(
        &self,
        ctx: &duduclaw_auth::UserContext,
        min: duduclaw_auth::UserRole,
    ) -> Result<(), String> {
        let home = self
            .home_dir()
            .ok_or("dashboard decisions require durable identity")?;
        require_current_dashboard_role_in_home(&home, ctx, min)
    }

    /// Dashboard is a distinct, authenticated managerial authority. It does
    /// not fabricate the channel principal and cannot answer private questions.
    pub async fn decide_bound_dashboard(
        &self,
        id: &ApprovalId,
        ctx: &duduclaw_auth::UserContext,
        approve: bool,
    ) -> Result<(), String> {
        let rec = self.get(id).await?.ok_or("request missing")?;
        if rec.action_kind == crate::admin_ai::card::ACTION_KIND {
            let home = self.home_dir().ok_or(crate::admin_ai::REFUSAL)?;
            if !crate::admin_ai::may_decide(&home, &rec, &ctx.user_id) { return Err(crate::admin_ai::REFUSAL.into()); }
        }
        if crate::google_identity::member_card::is_member_card(&rec) {
            let home = self.home_dir().ok_or("Chat confirmation home unavailable")?;
            if !crate::google_identity::member_card::may_decide(&home, &rec, &ctx.user_id) { return Err("Only the requesting member may confirm".into()); }
            let context = rec.binding.as_ref().ok_or("binding missing")?.decision_context.clone();
            return self.resolve_bound(id, &context, RequestKind::Approval,
                if approve { ApprovalStatus::Approved } else { ApprovalStatus::Denied }, None, BoundAuthority::Dashboard(ctx)).await;
        }
        let activation =
            rec.action_kind == WORKFLOW_ACTIVATION_KIND || is_activation_payload(&rec.payload);
        self.require_current_dashboard_role(
            ctx,
            if activation {
                duduclaw_auth::UserRole::Admin
            } else {
                duduclaw_auth::UserRole::Manager
            },
        )?;
        if super::is_outbound_data_card(&rec) { self.require_outbound_reviewer(ctx, &rec)?; }
        let context = rec
            .binding
            .as_ref()
            .ok_or("binding missing")?
            .decision_context
            .clone();
        self.resolve_bound(
            id,
            &context,
            RequestKind::Approval,
            if approve {
                ApprovalStatus::Approved
            } else {
                ApprovalStatus::Denied
            },
            None,
            BoundAuthority::Dashboard(ctx),
        )
        .await
    }

    /// Only the decision service may supply this entry after verifying a live
    /// Active Admin and the exact proof/receipt. Never infer it from a binding.
    pub(crate) async fn decide_bound_chat_admin(
        &self,
        id: &ApprovalId,
        entry: &super::chat_admin::LedgerEntry,
        approve: bool,
    ) -> Result<(), String> {
        let rec = self.get(id).await?.ok_or("request missing")?;
        let context = rec.binding.as_ref().ok_or("binding missing")?.decision_context.clone();
        self.resolve_bound(
            id, &context, RequestKind::Approval,
            if approve { ApprovalStatus::Approved } else { ApprovalStatus::Denied },
            None, BoundAuthority::ChatAdmin(entry),
        ).await
    }

    /// Only the decision service supplies an authenticated owner proof.
    pub(in crate::approval) async fn decide_bound_owner(
        &self, id: &ApprovalId, proof: &super::owner_confirm::OwnerProof, approve: bool,
    ) -> Result<(), String> {
        let rec = self.get(id).await?.ok_or("request missing")?;
        let context = rec.binding.as_ref().ok_or("binding missing")?.decision_context.clone();
        self.resolve_bound(id, &context, RequestKind::Approval,
            if approve { ApprovalStatus::Approved } else { ApprovalStatus::Denied },
            proof.answer(), BoundAuthority::Owner(proof)).await
    }

    pub async fn invalidate_request(&self, id: &ApprovalId, reason: &str) -> Result<(), String> {
        let changed = {
            let mut conn = self.store.conn.lock().await;
            let tx = begin_live_write(&mut conn)?;
            let rec = super::store::record_in_connection(&tx, id)?;
            let n = tx.execute(
                "UPDATE approvals SET status='invalidated',invalidated_reason=?1 WHERE id=?2 AND status IN ('pending',
                    'approved')",
                params![duduclaw_security::credential_detect::mask(reason), id.as_str()],
            ).map_err(|e| e.to_string())?;
            commit_live_write(tx)?;
            if n > 0 { rec } else { None }
        };
        if let Some(rec) = changed {
            self.store.emit_lifecycle("approval.decided", &rec, ApprovalStatus::Invalidated).await;
        }
        Ok(())
    }

    /// Single-use claim of an approved request: `approved → invalidated`.
    /// `true` only for the one caller whose update changed the row, so two
    /// concurrent appliers can never both act on one approval.
    ///
    /// SR5 item 3: a card that carries an employee incarnation is consumed
    /// only while that employee's confirmed row is live at the same
    /// incarnation; otherwise (tombstoned, restored as a new incarnation,
    /// unreadable lifecycle) it is invalidated in the same transaction and
    /// the claim is refused with an error.
    pub async fn consume_approved(&self, id: &ApprovalId, reason: &str) -> Result<bool, String> {
        let home = self.store.db_path.as_deref().and_then(duduclaw_core::private_sqlite::database_home).map(Path::to_path_buf);
        let mut connection = self.store.conn.lock().await;
        let conn = begin_live_write(&mut connection)?;
        let bound: Option<(String, Option<i64>)> = conn
            .query_row(
                "SELECT agent_id, employee_incarnation FROM approvals WHERE id=?1 AND status='approved'",
                params![id.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        // SR5 round 3 N2: a card without an incarnation is checked too (a
        // protected employee's NULL card is refused, never fail-open).
        if let Some((agent, stored)) = bound
            && let Err((reason, refusal)) = super::store::card_consumable(home.as_deref(), &agent, stored)
        {
            conn.execute(
                "UPDATE approvals SET status='invalidated',invalidated_reason=?1 WHERE id=?2 AND status='approved'",
                params![reason, id.as_str()],
            )
            .map_err(|e| e.to_string())?;
            commit_live_write(conn)?;
            return Err(refusal);
        }
        let n = conn
            .execute(
                "UPDATE approvals SET status='invalidated',invalidated_reason=?1
                  WHERE id=?2 AND status='approved'",
                params![duduclaw_security::credential_detect::mask(reason), id.as_str()],
            )
            .map_err(|e| e.to_string())?;
        commit_live_write(conn)?;
        Ok(n == 1)
    }
}

/// Read fresh identity without creating an unrelated approvals database.
pub(crate) fn require_current_dashboard_role_in_home(
    home: &Path,
    ctx: &duduclaw_auth::UserContext,
    min: duduclaw_auth::UserRole,
) -> Result<(), String> {
    if !ctx.has_role(min) {
        return Err("dashboard authority required".into());
    }
    let Some(db) = crate::decision_notify::open_user_db(home)? else {
        return if !home.join("users.db").exists() && ctx.user_id == "system" {
            Ok(())
        } else {
            Err("identity store unavailable".into())
        };
    };
    if ctx.user_id == "system"
        && db
            .list_users()
            .map_err(|_| "identity store unreadable")?
            .is_empty()
    {
        return Ok(());
    }
    let user = db
        .get_user(&ctx.user_id)
        .map_err(|_| "identity lookup failed")?
        .ok_or("decision principal unavailable")?;
    if user.status != duduclaw_auth::UserStatus::Active || !user.role.at_least(min) {
        return Err("decision authority revoked".into());
    }
    Ok(())
}
