//! One read policy for approval RPCs and live invalidations. Disk-backed
//! resource facts are loaded once per frame; reader identity is never cached.
use super::*;
use crate::approval::ApprovalRecord;
use crate::review_evidence::audience::{
    TaskAudience, dashboard_may_read, dashboard_may_read_task, readonly_db, task_audience,
};
use duduclaw_knowledge::acl::{AclEntry, Role};
use rusqlite::OptionalExtension;

#[derive(Clone)]
struct TaskVisibility {
    owner: Result<Option<String>, String>,
    audience: TaskAudience,
    a2a_owner: Result<Option<String>, String>,
}

impl TaskVisibility {
    fn load(home: &Path, id: &str) -> Self {
        Self {
            owner: TaskStore::live_metadata(home, id).map(|r| r.map(|(owner, _)| owner)),
            audience: task_audience(home, id),
            a2a_owner: TaskStore::a2a_owner_readonly(home, id),
        }
    }

    fn may_read(&self, fresh: &UserContext, allow_removed_for_admin: bool) -> bool {
        let owner_allowed = match &self.owner {
            Ok(Some(owner)) => fresh.has_agent_access(owner, AccessLevel::Viewer),
            Ok(None) => allow_removed_for_admin && fresh.is_admin(),
            Err(_) => false,
        };
        owner_allowed
            && self.a2a_owner.as_ref().is_ok_and(|p| p.as_ref().is_none_or(|p| p == &format!("user:{}", fresh.user_id)))
            && dashboard_may_read_task(fresh, &self.audience)
    }
}

#[derive(Clone)]
struct ActivationVisibility {
    owner: String,
    audience: Vec<String>,
    task: TaskVisibility,
}

impl ActivationVisibility {
    fn load(home: &Path, payload: &Value) -> Option<Self> {
        let request: crate::workflow::ActivationRequest =
            serde_json::from_value(payload.get("request")?.clone()).ok()?;
        if crate::workflow::activation::activation_payload(&request) != *payload {
            return None;
        }
        let db = readonly_db(&home.join("workflow.db")).ok()?;
        let raw: String = db.query_row(
            "SELECT record_json FROM workflow_drafts WHERE draft_id=?1 AND revision=?2",
            rusqlite::params![request.draft_id, request.revision.definition.revision],
            |r| r.get(0),
        ).ok()?;
        let draft: crate::workflow_drafts::WorkflowDraft = serde_json::from_str(&raw).ok()?;
        if draft.draft_hash != request.draft_hash { return None; }
        Some(Self {
            task: TaskVisibility::load(home, &draft.source_task),
            owner: draft.owner,
            audience: draft.audience,
        })
    }

    fn may_read(&self, fresh: &UserContext) -> bool {
        fresh.has_agent_access(&self.owner, AccessLevel::Viewer)
            && self.task.may_read(fresh, true)
            && dashboard_may_read(fresh, &self.audience)
    }
}

/// Who may read one approval kind. Paired with the decide branches in
/// `approvals_decide` (operator CLI, workflow activation, support pilot,
/// board kinds, agent-file change, knowledge add-source).
#[derive(Clone, Copy)]
pub(crate) enum DashboardOnlyReader {
    /// A fresh Admin (`UserContext::is_admin` from `fresh_reader`).
    Admin,
    /// Admin, or Editor/Owner on the collection ACL loaded for this frame.
    CollectionEditor,
    /// Live EgressReview authority for this card only.
    OutboundReviewer,
    /// Manager with Viewer on the card's stored `agent_id`.
    EmployeeViewer,
    /// Nobody through the generic approval surfaces (approvals.list/get and
    /// live approval events), not even an Admin. SR2 N4: a Personal →
    /// Shared delegation card binds the owner's full task text; only that
    /// owner reads it, through `me.isolation.list_personal_delegations`.
    PersonalOwnerOnly,
}

/// Read policy for `record`. Dashboard-only delivery is not itself a filter;
/// the decide gate for that kind is.
pub(crate) fn dashboard_only_reader(record: &ApprovalRecord) -> DashboardOnlyReader {
    if record.action_kind == crate::isolation_background::PERSONAL_DELEGATION_KIND {
        return DashboardOnlyReader::PersonalOwnerOnly;
    }
    // Payload-detected activation is Admin even when `action_kind` differs.
    if crate::approval::is_activation_record(record) {
        return DashboardOnlyReader::Admin;
    }
    if crate::approval::is_outbound_data_card(record) {
        return DashboardOnlyReader::OutboundReviewer;
    }
    if record.action_kind == crate::knowledge::add_source_approval::ACTION_KIND {
        return DashboardOnlyReader::CollectionEditor;
    }
    if record.action_kind == crate::agent_files::approval::ACTION_KIND
        // RM-027: Managers follow their own proposals through
        // `org.pending_changes`; the approval centre card is the Admin's.
        || record.action_kind == crate::org_change_approval::ACTION_KIND
        || record.action_kind == "support_pilot_review"
        // v1.82: an autopilot rule action waits for a current Admin (rules
        // are Admin-managed; the card carries the exact frozen action).
        || record.action_kind == crate::autopilot_approval::ACTION_KIND
        || crate::approval::operator_cli_gate::spec_for(&record.action_kind).is_some()
        || crate::governance::ApprovalKind::parse(&record.action_kind).requires_board()
    {
        return DashboardOnlyReader::Admin;
    }
    // `knowledge_quarantine` and `expert_skills_enable` have no tighter decide
    // predicate than Manager. Visibility stays employee Viewer: that is who
    // the list already admitted, and widening to every Manager is refused.
    // `expert_skills_enable` stores the pack slug in `agent_id`.
    DashboardOnlyReader::EmployeeViewer
}

/// Resource authorization facts, independent of any connection's identity.
#[derive(Clone)]
pub(crate) struct ApprovalVisibility {
    collection_acl: Option<Vec<AclEntry>>,
    activation: Option<Option<ActivationVisibility>>,
    task: Option<TaskVisibility>,
    employee_requires_admin: Option<bool>,
    admin_ai_reader: Option<String>,
    outbound_reader: Option<String>,
    owner_reader: Option<String>,
}

impl ApprovalVisibility {
    /// Call off the socket loop. Failure to load a required fact denies.
    pub(crate) fn load(home: &Path, record: &ApprovalRecord, fresh: &UserContext) -> Self {
        Self::load_shared(home, record).for_reader(home, record, fresh)
    }

    /// Only resource facts are shared; employee authority is loaded per reader.
    pub(crate) fn load_shared(home: &Path, record: &ApprovalRecord) -> Self {
        let collection_acl = if record.action_kind == crate::knowledge::add_source_approval::ACTION_KIND {
            record.payload.get("collection_id").and_then(Value::as_str).and_then(|id| {
                let db = readonly_db(&duduclaw_knowledge::schema::db_path(home)).ok()?;
                duduclaw_knowledge::acl::get_acl(&db, id).ok().map(|(acl, _)| acl)
            })
        } else { None };
        let activation = (record.payload.get("kind").and_then(Value::as_str) == Some("workflow_activation"))
            .then(|| ActivationVisibility::load(home, &record.payload));
        let task = approval_task_ref(&record.payload).filter(|_| record.binding.is_none())
            .map(|id| TaskVisibility::load(home, &id));
        Self { collection_acl, activation, task, employee_requires_admin: None, admin_ai_reader: None, outbound_reader: None, owner_reader: None }
    }

    pub(crate) fn for_reader(mut self, home: &Path, record: &ApprovalRecord, fresh: &UserContext) -> Self {
        self.employee_requires_admin = None;
        // Recompute per reader, never retain owner authority in a shared frame.
        // Manager/Admin continue through their existing per-kind read gates.
        self.owner_reader = if fresh.role == UserRole::Employee
            && fresh.origin == duduclaw_auth::acl::ContextOrigin::DashboardSession
            && fresh.member_key_id.is_none() && !fresh.requires_password_change()
            && fresh.user_id != "system" && !fresh.user_id.is_empty()
        {
            crate::approval::owner_confirm::eligible(home, record)
                .filter(|proof| proof.user_id() == fresh.user_id)
                .map(|proof| proof.user_id().to_owned())
        } else { None };
        self.outbound_reader = (crate::approval::is_outbound_data_card(record)
            && crate::approval::outbound::authorize(home, fresh, record).is_ok())
            .then(|| fresh.user_id.clone());
        self.admin_ai_reader = (record.action_kind == crate::admin_ai::card::ACTION_KIND
            && crate::admin_ai::may_decide(home, record, &fresh.user_id)).then(|| fresh.user_id.clone());
        if !fresh.is_admin()
        {
            self.employee_requires_admin = Some(crate::machine_employee::requires_admin_for_id(home, &record.agent_id));
        }
        self
    }

    /// No I/O: both approvals.get/list and live pushes use this decision.
    /// Bound cards may be listed with their binding redacted; permission to
    /// decide is a separate gate and does not hide their metadata here.
    /// Employee owners get invalidations and the owner projection through
    /// `me.approvals.*` only; generic approvals.list/get remain Manager+.
    pub(crate) fn may_read(&self, record: &ApprovalRecord, fresh: &UserContext, department: Option<&str>) -> bool {
        if record.action_kind == crate::admin_ai::card::ACTION_KIND {
            return fresh.is_admin() && !fresh.requires_password_change()
                && self.admin_ai_reader.as_deref() == Some(fresh.user_id.as_str())
                && record.payload["admin_user_id"].as_str() == Some(fresh.user_id.as_str());
        }
        if crate::google_identity::member_card::is_member_card(record) { return false; }
        if fresh.role == UserRole::Employee {
            return !fresh.requires_password_change() && fresh.member_key_id.is_none()
                && fresh.origin == duduclaw_auth::acl::ContextOrigin::DashboardSession
                && self.owner_reader.as_deref() == Some(fresh.user_id.as_str());
        }
        if !fresh.has_role(UserRole::Manager) || fresh.requires_password_change() { return false; }
        if !fresh.is_admin() && self.employee_requires_admin != Some(false) { return false; }
        let allowed = match dashboard_only_reader(record) {
            DashboardOnlyReader::Admin => fresh.is_admin(),
            DashboardOnlyReader::OutboundReviewer => self.outbound_reader.as_deref() == Some(fresh.user_id.as_str()),
            // Same predicate as `add_source_approval::may_decide`, on this
            // frame's ACL snapshot. Admin is allowed without a grant. Everyone
            // else needs a current Editor or Owner grant. A missing snapshot
            // (collection absent or unreadable) denies non-admins. Employee
            // Viewer is not an extra requirement.
            DashboardOnlyReader::CollectionEditor => {
                fresh.is_admin()
                    || self.collection_acl.as_ref().is_some_and(|acl| {
                        duduclaw_knowledge::acl::role_from_grants(acl, &fresh.user_id, department)
                            .is_some_and(|role| role >= Role::Editor)
                    })
            }
            DashboardOnlyReader::EmployeeViewer => {
                fresh.has_agent_access(&record.agent_id, AccessLevel::Viewer)
            }
            DashboardOnlyReader::PersonalOwnerOnly => false,
        };
        if !allowed { return false; }
        if let Some(activation) = &self.activation {
            if !activation.as_ref().is_some_and(|a| a.may_read(fresh)) { return false; }
        }
        crate::approval::is_outbound_data_card(record)
            || self.task.as_ref().is_none_or(|task| task.may_read(fresh, false))
    }
}

/// Refresh the identity and the department used by knowledge collection ACLs
/// together, off the socket loop. Never retain this result across frames.
pub(crate) fn fresh_reader(home: &Path, ctx: &UserContext) -> Option<(UserContext, Option<String>)> {
    let mut fresh = live_reader_context(home, ctx).ok()?;
    fresh.origin = ctx.origin;
    let department = if fresh.user_id == "system" { None } else {
        readonly_db(&home.join("users.db")).ok().and_then(|db| {
            db.query_row("SELECT department FROM users WHERE id=?1", [&fresh.user_id], |r| r.get::<_, Option<String>>(0))
                .optional().ok().flatten().flatten()
        }).filter(|d| duduclaw_core::department::is_valid_department(d))
    };
    Some((fresh, department))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use crate::handlers::task_privacy_tests::{admin, fixture, payload};

    #[tokio::test]
    async fn machine_employee_approval_refuses_old_viewer_binding_in_rpc_and_shared_push() {
        let f = fixture().await;
        let root = admin(&f);
        f.db.bind_agent(&f.bob.user_id, "sales", AccessLevel::Viewer).unwrap();
        let broker = crate::approval::ApprovalBroker::open(&f.home).unwrap();
        let id = broker.request("sales", "dynamic_review_kind", "Review", json!({}), 300).await.unwrap();
        let record = broker.get(&id).await.unwrap().unwrap();
        assert!(ApprovalVisibility::load(&f.home, &record, &f.bob).may_read(&record, &f.bob, None));
        duduclaw_core::preset::install_system_operator_preset(&f.home, false).unwrap();
        duduclaw_core::preset::bind(&f.home, "sales", &f.home.join("agents/sales"),
            "system-operator", "test", "test", |_, _| Ok(|| Ok(()))).unwrap();
        let line = serde_json::to_string(&WsFrame::event("approval.created", json!({"id":id.as_str()}))).unwrap();
        let shared = Arc::new(crate::handlers::push_filter::PreparedPush::prepare(f.home.clone(), line.clone()).await.unwrap());
        // The same frame goes to an Admin first, then the old bound Manager.
        for (ctx, expected) in [(&root, true), (&f.bob, false), (&root, true)] {
            let (fresh, department) = fresh_reader(&f.home, ctx).unwrap();
            let snapshot = ApprovalVisibility::load(&f.home, &record, &fresh);
            assert_eq!(snapshot.may_read(&record, &fresh, department.as_deref()), expected);
            let rpc = payload(f.handler.handle_approvals_list(json!({"id":id.as_str()}), ctx).await);
            assert_eq!(rpc["count"], if expected { 1 } else { 0 });
            let mut gate = crate::handlers::push_filter::PushGate::new(&f.home, ctx, false);
            assert_eq!(gate.filter_prepared(shared.clone()).await.is_some(), expected);
        }
        std::fs::remove_file(f.home.join("presets/system-operator/preset.toml")).unwrap();
        assert!(!ApprovalVisibility::load(&f.home, &record, &f.bob).may_read(&record, &f.bob, None));
        let path = duduclaw_core::preset::bindings_path(&f.home);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(!ApprovalVisibility::load(&f.home, &record, &f.bob).may_read(&record, &f.bob, None));
        assert!(ApprovalVisibility::load(&f.home, &record, &root).may_read(&record, &root, None));
        // A previously prepared frame must load this fact for each reader.
        let mut gate = crate::handlers::push_filter::PushGate::new(&f.home, &f.bob, false);
        assert!(gate.filter_prepared(shared).await.is_none());
    }

    #[tokio::test]
    async fn collection_editor_cannot_read_machine_employee_cards() {
        let f = fixture().await;
        let root = admin(&f);
        let db = duduclaw_knowledge::schema::open_home(&f.home).unwrap();
        db.execute("INSERT INTO collections (id,slug,name,created_by,created_at,updated_at) VALUES ('c','c','Collection','system','now','now')", []).unwrap();
        db.execute("INSERT INTO collection_acl (collection_id,principal_kind,principal_id,role,granted_by,granted_at) VALUES ('c','user',?1,'editor','system','now')", [&f.alice.user_id]).unwrap();
        let broker = crate::approval::ApprovalBroker::open(&f.home).unwrap();
        let id = broker.request("sales", crate::knowledge::add_source_approval::ACTION_KIND,
            "Review source", json!({"collection_id":"c"}), 300).await.unwrap();
        let record = broker.get(&id).await.unwrap().unwrap();
        assert!(ApprovalVisibility::load(&f.home, &record, &f.alice).may_read(&record, &f.alice, None));
        duduclaw_core::preset::install_system_operator_preset(&f.home, false).unwrap();
        duduclaw_core::preset::bind(&f.home, "sales", &f.home.join("agents/sales"),
            "system-operator", "test", "test", |_, _| Ok(|| Ok(()))).unwrap();
        assert!(!ApprovalVisibility::load(&f.home, &record, &f.alice).may_read(&record, &f.alice, None));
        assert!(ApprovalVisibility::load(&f.home, &record, &root).may_read(&record, &root, None));
        let mut normal = record.clone();
        normal.agent_id = "normal".into();
        assert!(ApprovalVisibility::load(&f.home, &normal, &f.alice).may_read(&normal, &f.alice, None));
        let mut unloaded = ApprovalVisibility::load_shared(&f.home, &normal);
        assert!(!unloaded.may_read(&normal, &f.alice, None));
        unloaded.employee_requires_admin = Some(true);
        assert!(!unloaded.may_read(&normal, &f.alice, None));
    }

    #[tokio::test]
    async fn cli_egress_kind_or_payload_is_visible_only_to_admins() {
        let f = fixture().await;
        let root = admin(&f);
        f.db.bind_agent(&f.bob.user_id, "sales", AccessLevel::Viewer).unwrap();
        let broker = crate::approval::ApprovalBroker::open(&f.home).unwrap();
        for (kind, body) in [
            (crate::approval::cli_egress::KIND, json!({})),
            ("dynamic_kind", json!({"egress_guard":{}})),
            ("dynamic_kind", json!({"egress_guard":null})),
        ] {
            let id = broker.request("sales", kind, "Outbound review", body, 300).await.unwrap();
            let record = broker.get(&id).await.unwrap().unwrap();
            let line = serde_json::to_string(&WsFrame::event("approval.created", json!({"id":id.as_str()}))).unwrap();
            for (ctx, expected) in [(&f.bob, false), (&root, true)] {
                let (fresh, department) = fresh_reader(&f.home, ctx).unwrap();
                let snapshot = ApprovalVisibility::load(&f.home, &record, &fresh);
                assert_eq!(snapshot.may_read(&record, &fresh, department.as_deref()), expected);
                let rpc = payload(f.handler.handle_approvals_list(json!({"id":id.as_str()}), ctx).await);
                assert_eq!(rpc["count"], if expected { 1 } else { 0 });
                let mut gate = crate::handlers::push_filter::PushGate::new(&f.home, ctx, false);
                assert_eq!(gate.filter_live(&line, &f.handler).await.is_some(), expected);
            }
        }
    }

    #[tokio::test]
    async fn knowledge_visibility_matches_rpc_and_revocations() {
        let f = fixture().await;
        let db = duduclaw_knowledge::schema::open_home(&f.home).unwrap();
        db.execute("INSERT INTO collections (id,slug,name,created_by,created_at,updated_at) VALUES ('c','c','Collection','system','now','now')", []).unwrap();
        db.execute("INSERT INTO collection_acl (collection_id,principal_kind,principal_id,role,granted_by,granted_at) VALUES ('c','user',?1,'editor','system','now')", [&f.alice.user_id]).unwrap();
        let broker = crate::approval::ApprovalBroker::open(&f.home).unwrap();
        let id = broker.request("sales", crate::knowledge::add_source_approval::ACTION_KIND,
            "Review source", json!({"collection_id":"c"}), 300).await.unwrap();
        let record = broker.get(&id).await.unwrap().unwrap();
        let snapshot = ApprovalVisibility::load(&f.home, &record, &f.alice);
        let line = serde_json::to_string(&WsFrame::event("approval.created", json!({"id":id.as_str()}))).unwrap();
        for (ctx, expected) in [(&f.bob, false), (&f.alice, true), (&admin(&f), true)] {
            let (fresh, department) = fresh_reader(&f.home, ctx).unwrap();
            assert_eq!(snapshot.may_read(&record, &fresh, department.as_deref()), expected);
            let rpc = payload(f.handler.handle_approvals_list(json!({"id":id.as_str()}), ctx).await);
            assert_eq!(rpc["count"], if expected { 1 } else { 0 });
            let mut gate = crate::handlers::push_filter::PushGate::new(&f.home, ctx, false);
            assert_eq!(gate.filter_live(&line, &f.handler).await.is_some(), expected);
        }
        // Department grants use current user identity, never JWT metadata.
        db.execute("DELETE FROM collection_acl", []).unwrap();
        db.execute("INSERT INTO collection_acl (collection_id,principal_kind,principal_id,role,granted_by,granted_at) VALUES ('c','department','sales','editor','system','now')", []).unwrap();
        let users = rusqlite::Connection::open(f.home.join("users.db")).unwrap();
        users.execute("UPDATE users SET department='sales' WHERE id=?1", [&f.alice.user_id]).unwrap();
        let snapshot = ApprovalVisibility::load(&f.home, &record, &f.alice);
        let (fresh, department) = fresh_reader(&f.home, &f.alice).unwrap();
        assert!(snapshot.may_read(&record, &fresh, department.as_deref()));
        users.execute("UPDATE users SET department=NULL WHERE id=?1", [&f.alice.user_id]).unwrap();
        let (fresh, department) = fresh_reader(&f.home, &f.alice).unwrap();
        assert!(!snapshot.may_read(&record, &fresh, department.as_deref()));
        // A subsequent frame observes collection revocation.
        db.execute("DELETE FROM collection_acl", []).unwrap();
        assert!(!ApprovalVisibility::load(&f.home, &record, &f.alice).may_read(&record, &f.alice, Some("sales")));
        // An already prepared frame never retains the reader's role/status.
        db.execute("INSERT INTO collection_acl (collection_id,principal_kind,principal_id,role,granted_by,granted_at) VALUES ('c','user',?1,'editor','system','now')", [&f.alice.user_id]).unwrap();
        let frame = crate::handlers::push_filter::PreparedPush::prepare(f.home.clone(), line.clone()).await.unwrap();
        let mut gate = crate::handlers::push_filter::PushGate::new(&f.home, &f.alice, false);
        f.db.set_user_status(&f.alice.user_id, duduclaw_auth::UserStatus::Suspended).unwrap();
        assert!(fresh_reader(&f.home, &f.alice).is_none());
        assert!(gate.filter_prepared(Arc::new(frame)).await.is_none());
    }

    #[tokio::test]
    async fn approval_visibility_reuses_task_audience_without_retaining_reader_bindings() {
        let f = fixture().await;
        let broker = crate::approval::ApprovalBroker::open(&f.home).unwrap();
        let id = broker.request("sales", "goal_kickoff", "Review task",
            json!({"task_id": crate::handlers::task_privacy_tests::PRIVATE}), 300).await.unwrap();
        let record = broker.get(&id).await.unwrap().unwrap();
        let snapshot = ApprovalVisibility::load(&f.home, &record, &f.alice);
        assert!(snapshot.may_read(&record, &f.alice, None));
        assert!(!snapshot.may_read(&record, &f.bob, None));
        f.db.unbind_agent(&f.alice.user_id, "sales").unwrap();
        let (fresh, department) = fresh_reader(&f.home, &f.alice).unwrap();
        assert!(!snapshot.may_read(&record, &fresh, department.as_deref()));
        let rpc = payload(f.handler.handle_approvals_list(json!({"id":id.as_str()}), &f.alice).await);
        assert_eq!(rpc["count"], 0);
    }

    #[tokio::test]
    async fn dashboard_only_quarantine_follows_employee_access_not_admin_only() {
        let f = fixture().await;
        let broker = crate::approval::ApprovalBroker::open(&f.home).unwrap();
        let id = broker.request(
            "sales",
            crate::wiki_ingest::ACTION_KIND_KNOWLEDGE_QUARANTINE,
            "Review claim",
            json!({}),
            300,
        ).await.unwrap();
        let record = broker.get(&id).await.unwrap().unwrap();
        let snapshot = ApprovalVisibility::load(&f.home, &record, &f.alice);
        let line = serde_json::to_string(&WsFrame::event(
            "approval.created",
            json!({"id": id.as_str()}),
        )).unwrap();
        let (fresh, department) = fresh_reader(&f.home, &f.alice).unwrap();
        assert!(snapshot.may_read(&record, &fresh, department.as_deref()));
        let rpc = payload(f.handler.handle_approvals_list(json!({"id": id.as_str()}), &f.alice).await);
        assert_eq!(rpc["count"], 1);
        let mut gate = crate::handlers::push_filter::PushGate::new(&f.home, &f.alice, false);
        assert!(gate.filter_live(&line, &f.handler).await.is_some());

        f.db.unbind_agent(&f.bob.user_id, "sales").unwrap();
        let (fresh, department) = fresh_reader(&f.home, &f.bob).unwrap();
        assert!(!snapshot.may_read(&record, &fresh, department.as_deref()));
        let rpc = payload(f.handler.handle_approvals_list(json!({"id": id.as_str()}), &f.bob).await);
        assert_eq!(rpc["count"], 0);
        let mut gate = crate::handlers::push_filter::PushGate::new(&f.home, &f.bob, false);
        assert!(gate.filter_live(&line, &f.handler).await.is_none());

        let root = admin(&f);
        let (fresh, department) = fresh_reader(&f.home, &root).unwrap();
        assert!(snapshot.may_read(&record, &fresh, department.as_deref()));
        let rpc = payload(f.handler.handle_approvals_list(json!({"id": id.as_str()}), &root).await);
        assert_eq!(rpc["count"], 1);
    }

    /// SR2 N4: a Personal → Shared delegation card (it binds the owner's full
    /// task text) is never listed, returned or pushed by the generic approval
    /// surfaces — not to an Admin, not to Managers bound to the employee.
    /// Only its owner reads it, through `me.isolation.list_personal_delegations`.
    #[tokio::test]
    async fn personal_delegation_card_hidden_from_admin_list() {
        use crate::isolation_background::{personal_delegation_test_support as support, DelegationError,
            PERSONAL_DELEGATION_KIND};
        let f = fixture().await;
        let root = admin(&f);
        let task = "請把本季報價單整理後交給業務團隊。".repeat(30);
        // Filed for "sales", which alice and bob are bound to as Operators.
        assert_eq!(support::file_card(&f.home, &f.alice.user_id, "sales", duduclaw_isolation::ids::EmployeeId([1; 16]),
            "team", duduclaw_isolation::ids::EmployeeId([2; 16]), &task).await, Err(DelegationError::OwnerApprovalPending));
        let broker = crate::approval::ApprovalBroker::open(&f.home).unwrap();
        let card = broker.list_by_kind(PERSONAL_DELEGATION_KIND).await.unwrap().remove(0);
        assert!(matches!(dashboard_only_reader(&card), DashboardOnlyReader::PersonalOwnerOnly));
        // Control: the same readers do see an ordinary card for that employee.
        let control = broker.request("sales", "dynamic_review_kind", "Review", json!({}), 300).await.unwrap();
        for ctx in [&root, &f.alice, &f.bob] {
            let rpc = payload(f.handler.handle_approvals_list(json!({"id": control.as_str()}), ctx).await);
            assert_eq!(rpc["count"], 1);
        }
        let line = serde_json::to_string(&WsFrame::event("approval.created", json!({"id": card.id.as_str()}))).unwrap();
        for ctx in [&root, &f.alice, &f.bob] {
            let (fresh, department) = fresh_reader(&f.home, ctx).unwrap();
            assert!(!ApprovalVisibility::load(&f.home, &card, &fresh).may_read(&card, &fresh, department.as_deref()));
            // approvals.get / approvals.list by id
            let by_id = payload(f.handler.handle_approvals_list(json!({"id": card.id.as_str()}), ctx).await);
            assert_eq!(by_id["count"], 0);
            // the pending list
            let all = payload(f.handler.handle_approvals_list(json!({}), ctx).await);
            assert!(!all.to_string().contains(card.id.as_str()) && !all.to_string().contains("請把本季"), "{all}");
            // live approval events
            let mut gate = crate::handlers::push_filter::PushGate::new(&f.home, ctx, false);
            assert!(gate.filter_live(&line, &f.handler).await.is_none());
        }
    }

    #[tokio::test]
    async fn knowledge_add_source_editor_sees_list_and_push_non_editor_does_not() {
        let f = fixture().await;
        let db = duduclaw_knowledge::schema::open_home(&f.home).unwrap();
        db.execute(
            "INSERT INTO collections (id,slug,name,created_by,created_at,updated_at) VALUES ('c','c','Collection','system','now','now')",
            [],
        ).unwrap();
        db.execute(
            "INSERT INTO collection_acl (collection_id,principal_kind,principal_id,role,granted_by,granted_at) VALUES ('c','user',?1,'editor','system','now')",
            [&f.alice.user_id],
        ).unwrap();
        let broker = crate::approval::ApprovalBroker::open(&f.home).unwrap();
        let id = broker.request(
            "sales",
            crate::knowledge::add_source_approval::ACTION_KIND,
            "Review source",
            json!({"collection_id": "c"}),
            300,
        ).await.unwrap();
        let line = serde_json::to_string(&WsFrame::event(
            "approval.created",
            json!({"id": id.as_str()}),
        )).unwrap();
        // alice and bob are both non-admin Managers with Viewer on `sales`.
        // Only alice holds the collection Editor grant.
        for (ctx, expected) in [(&f.alice, true), (&f.bob, false)] {
            let rpc = payload(f.handler.handle_approvals_list(json!({"id": id.as_str()}), ctx).await);
            assert_eq!(rpc["count"], if expected { 1 } else { 0 });
            let mut gate = crate::handlers::push_filter::PushGate::new(&f.home, ctx, false);
            assert_eq!(gate.filter_live(&line, &f.handler).await.is_some(), expected);
        }
    }
}

#[cfg(test)]
mod admin_ai_tests {
    use super::*;
    use crate::handlers::task_privacy_tests::{fixture, admin, payload};
    use crate::approval::{ApprovalBroker, ApprovalId, ExecutionBinding, DecisionContext, ConversationAudience};

    #[tokio::test]
    async fn admin_ai_other_admin_inbox_hidden_and_proposer_gets_display_only() {
        let f = fixture().await;
        f.handler.set_user_db(Arc::new(UserDb::new(&f.home.join("users.db")).unwrap()),
            Arc::new(JwtConfig::new(b"test-secret-at-least-32-bytes-long!!"))).await;
        let other_admin = admin(&f);
        f.db.update_user(&f.alice.user_id, None, Some(UserRole::Admin), None).unwrap();
        rusqlite::Connection::open(f.home.join("users.db")).unwrap().execute(
            "UPDATE users SET avatar_agent_id='sales', must_change_password=0 WHERE id=?1", [&f.alice.user_id]).unwrap();
        let proposer = f.db.live_user_context(&f.alice.user_id).unwrap().unwrap();
        let broker = ApprovalBroker::open(&f.home).unwrap();
        let id = ApprovalId::new();
        let arguments = json!({"admin_user_id":proposer.user_id, "private_args":"raw-only-value"});
        let body = json!({"admin_user_id":proposer.user_id, "arguments":arguments,
            "name":"admin_settings_propose", "items":[], "admin_name":"Alice", "reason":"確認設定"});
        let binding = ExecutionBinding {
            schema_version:1, run_id:"admin-ai-visibility".into(), run_origin_kind:"ingress".into(),
            actor_principal:"sales".into(), conversation_audience:ConversationAudience::Private,
            decision_context:DecisionContext { channel:"webchat".into(), account_id:"dashboard".into(),
                conversation_id:"webchat:visibility".into(), principal_id:proposer.user_id.clone() },
            task_id:None, task_revision:None, task_snapshot_hash:None,
            payload_hash:crate::approval::payload_hash(&body),
            policy_revision:crate::approval::policy_revision(&f.home, "sales").unwrap(),
            cwd:None, environment_hash:"fixture".into(), file_hashes:Default::default(),
            expires_at:(chrono::Utc::now() + chrono::Duration::seconds(600)).to_rfc3339(),
            resume_handler:"live_only_v1".into(), resume_version:1,
        };
        let principal = duduclaw_core::HumanPrincipal::user(&proposer.user_id).unwrap().to_string();
        let id = crate::on_behalf_of::ON_BEHALF_OF.scope(Some(principal),
            broker.request_admin_ai(id, "sales", body, binding)).await.unwrap();
        let rec = broker.get(&id).await.unwrap().unwrap();
        let line = serde_json::to_string(&WsFrame::event("approval.created", json!({"id":id.as_str()}))).unwrap();
        let prepared = std::sync::Arc::new(crate::handlers::push_filter::PreparedPush::prepare(f.home.clone(), line).await.unwrap());
        for (ctx, allowed) in [(&proposer, true), (&other_admin, false), (&f.bob, false)] {
            let list = payload(f.handler.handle_approvals_list(json!({"id":id.as_str()}), ctx).await);
            assert_eq!(list["count"], if allowed {1} else {0});
            let all = payload(f.handler.handle_approvals_list(json!({}), ctx).await);
            assert_eq!(all.to_string().contains(id.as_str()), allowed);
            let mut gate = crate::handlers::push_filter::PushGate::new(&f.home, ctx, false);
            assert_eq!(gate.filter_prepared(prepared.clone()).await.is_some(), allowed);
            if allowed {
                assert_eq!(list["approvals"][0]["payload"], crate::admin_ai::card::confirmation_display(&rec));
                assert!(list["approvals"][0]["binding"].is_null());
                assert!(!list.to_string().contains("raw-only-value"));
            } else {
                let frame = f.handler.handle_approvals_decide(json!({"id":id.as_str(), "approve":false}), ctx).await;
                assert!(matches!(frame, WsFrame::Response { ok:false, .. }));
            }
        }
        let frame = f.handler.handle_approvals_decide(json!({"id":id.as_str(), "approve":false,
            "expected_digest":crate::approval::decision_digest_at(&f.home, &rec)}), &proposer).await;
        assert!(matches!(frame, WsFrame::Response { ok:true, .. }));
        assert_eq!(broker.get(&id).await.unwrap().unwrap().status, crate::approval::ApprovalStatus::Denied);
        let result = json!({"outcome":"voided", "reason":"denied", "completed":0,
            "not_executed":0, "message":"已取消", "items":[]});
        assert!(broker.set_execution_result_once(&id, &result).await.unwrap());
        let decided = broker.get(&id).await.unwrap().unwrap();
        for params in [json!({"id":id.as_str()}),
            json!({"status":"decided", "action_kind":crate::admin_ai::card::ACTION_KIND, "limit":1})] {
            let frame = if params.get("id").is_some() {
                f.handler.handle_approvals_get(params.clone(), &proposer).await
            } else { f.handler.handle_approvals_list(params.clone(), &proposer).await };
            let view = payload(frame);
            assert_eq!(view["count"], 1);
            assert_eq!(view["approvals"][0]["execution_result"], result);
            assert_eq!(view["approvals"][0]["decided_at"], json!(decided.decided_at));
            assert_eq!(view["approvals"][0]["may_decide"], true);
            let proposer_name = f.db.get_user(&proposer.user_id).unwrap().unwrap().display_name;
            assert_eq!(view["approvals"][0]["decided_by_display"], format!("{proposer_name}（儀表板）"));
            assert!(!view.to_string().contains(&proposer.user_id));
            let hidden = payload(f.handler.handle_approvals_list(params, &other_admin).await);
            assert_eq!(hidden["count"], 0);
        }

    }
}

#[cfg(test)]
#[path = "approval_visibility_owner_tests.rs"]
mod owner_tests;
