//! Explicit, transport-scoped inbound grants and an offline upgrade transaction.

use crate::channel_reply::ReplyContext;
use crate::googlechat_identity::{self, LinkedChatAccounts};
use crate::handlers::config_commit::{read_regular_config, replace_owner_only};
use duduclaw_auth::{AccessLevel, UserDb, UserStatus};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};

const STORE: &str = "channel-routes-v1.json";
const MAX_ROUTES: usize = 4096;
const MAX_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
struct Subject {
    channel: String,
    account: String,
    conversation: String,
    sender: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    subject: Subject,
    user: String,
    agent: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    binding: Binding,
    incarnation: u64,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    request: String,
    revision: u64,
    rolled_back: Option<u64>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Store {
    revision: u64,
    grants: Vec<Grant>,
    receipts: BTreeMap<String, Receipt>,
    previous: Option<(String, Vec<Grant>)>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    operation: String,
    bindings: Vec<Binding>,
}

pub const SETUP_NOTICE: &str = "此對話尚未開通 AI 回覆，請聯絡管理員確認通道綁定。";

fn fingerprint<T: Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_vec(value)
        .map(|bytes| hex::encode(Sha256::digest(bytes)))
        .map_err(|_| "cannot encode route revision".into())
}

fn read_store(home: &Path) -> Result<Store, String> {
    let directory = crate::fs_safe::SafeDir::open_nofollow(home, false)
        .map_err(|_| "cannot open routing home")?;
    let Some(raw) = directory
        .read_bytes_checked(STORE, MAX_BYTES, true)
        .map_err(|_| "cannot read routing store")?
    else {
        return Ok(Store::default());
    };
    let store = serde_json::from_slice(&raw).map_err(|_| "invalid routing store")?;
    if !valid_store(&store) {
        return Err("invalid routing store".into());
    }
    Ok(store)
}

fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn valid_store(store: &Store) -> bool {
    let mut generations = BTreeSet::new();
    if !valid_grants(&store.grants, store.revision)
        || store
            .grants
            .iter()
            .any(|grant| grant.incarnation != store.revision)
        || store.receipts.iter().any(|(operation, receipt)| {
            !duduclaw_core::is_valid_agent_id(operation)
                || !valid_digest(&receipt.request)
                || !(1..=store.revision).contains(&receipt.revision)
                || !generations.insert(receipt.revision)
                || receipt.rolled_back.is_some_and(|revision| {
                    receipt.revision.checked_add(1) != Some(revision)
                        || revision > store.revision
                        || !generations.insert(revision)
                })
        })
        || u64::try_from(generations.len()).ok() != Some(store.revision)
    {
        return false;
    }
    match &store.previous {
        Some((operation, grants)) => store.receipts.get(operation).is_some_and(|receipt| {
            receipt.revision == store.revision
                && receipt.rolled_back.is_none()
                && valid_grants(grants, store.revision - 1)
                && grants
                    .iter()
                    .all(|grant| grant.incarnation == store.revision - 1)
        }),
        None => {
            store.revision == 0
                || store
                    .receipts
                    .values()
                    .any(|receipt| receipt.rolled_back == Some(store.revision))
        }
    }
}

fn valid_grants(grants: &[Grant], revision: u64) -> bool {
    grants.len() <= MAX_ROUTES
        && grants.iter().all(|grant| {
            grant.incarnation > 0 && grant.incarnation <= revision && valid_binding(&grant.binding)
        })
        && grants
            .iter()
            .map(|grant| &grant.binding.subject)
            .collect::<BTreeSet<_>>()
            .len()
            == grants.len()
}

fn write_store(home: &Path, store: &Store) -> Result<(), String> {
    let json = serde_json::to_string_pretty(store).map_err(|_| "cannot encode routing store")?;
    if json.len() as u64 > MAX_BYTES {
        return Err("routing store limit exceeded".into());
    }
    replace_owner_only(&home.join(STORE), &json).map_err(|_| "cannot publish routing store")?;
    #[cfg(unix)]
    std::fs::File::open(home)
        .and_then(|dir| dir.sync_all())
        .map_err(|_| "routing store durability could not be confirmed; retry the same operation")?;
    Ok(())
}

fn valid_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn valid_binding(binding: &Binding) -> bool {
    let key = &binding.subject;
    crate::channel_settings::VALID_CHANNEL_TYPES.contains(&key.channel.as_str())
        && valid_identifier(&key.account)
        && valid_identifier(&key.conversation)
        && key
            .conversation
            .split_once(':')
            .is_some_and(|(channel, rest)| {
                if channel != key.channel || rest.is_empty() {
                    return false;
                }
                let numeric =
                    |id: &str| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit());
                match channel {
                    "telegram" => {
                        let (chat, topic) = rest
                            .split_once(':')
                            .map_or((rest, None), |(chat, topic)| (chat, Some(topic)));
                        numeric(chat.strip_prefix('-').unwrap_or(chat)) && topic.is_none_or(numeric)
                    }
                    "discord" => numeric(rest.strip_prefix("thread:").unwrap_or(rest)),
                    "googlechat" => rest
                        .strip_prefix("spaces/")
                        .is_some_and(|space| !space.is_empty()),
                    _ => true,
                }
            })
        && valid_identifier(&key.sender)
        && valid_identifier(&binding.user)
        && duduclaw_core::is_valid_agent_id(&binding.agent)
}

fn read_plan(path: &Path) -> Result<Plan, String> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| "cannot read routing plan")?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return Err("cannot read routing plan".into());
    }
    let data = read_regular_config(path).map_err(|_| "cannot read routing plan")?;
    let plan: Plan = serde_json::from_str(&data).map_err(|_| "invalid routing plan")?;
    if !duduclaw_core::is_valid_agent_id(&plan.operation)
        || plan.bindings.len() > MAX_ROUTES
        || plan.bindings.iter().any(|entry| !valid_binding(entry))
        || plan
            .bindings
            .iter()
            .map(|entry| &entry.subject)
            .collect::<BTreeSet<_>>()
            .len()
            != plan.bindings.len()
    {
        return Err("invalid or duplicate route entries".into());
    }
    Ok(plan)
}

fn account_authorized(
    home: &Path,
    db: &UserDb,
    binding: &Binding,
    google_accounts: &OnceCell<Result<LinkedChatAccounts, String>>,
) -> Result<bool, String> {
    let key = &binding.subject;
    let verified = db.find_verified_user_id_by_channel(&key.channel, &key.sender)?;
    if verified.as_deref() != Some(binding.user.as_str()) {
        return Ok(false);
    }
    if key.channel == googlechat_identity::CHANNEL
        && !google_accounts
            .get_or_init(|| LinkedChatAccounts::load(home))
            .as_ref()
            .is_ok_and(|accounts| accounts.confirm_manual(db, &key.sender, &binding.user).is_ok())
    {
        return Ok(false);
    }
    let Some(user) = db.get_user(&binding.user)? else {
        return Ok(false);
    };
    if user.status != UserStatus::Active || user.must_change_password {
        return Ok(false);
    }
    if db
        .recorded_personal_agent_owner(&binding.agent)?
        .is_some_and(|owner| owner != binding.user)
    {
        return Ok(false);
    }
    Ok(db
        .check_agent_access(&binding.user, &binding.agent)?
        .is_some_and(|level| level.at_least(AccessLevel::Operator)))
}

pub(crate) fn active_profile(home: &Path, id: &str) -> Result<bool, String> {
    let seat = duduclaw_core::agent_seats::resolve_agent_seat(home, id)
        .map_err(|_| "cannot read employee profile")?;
    let Some(seat) = seat.filter(|seat| seat.name.as_deref() == Some(id)) else {
        return Ok(false);
    };
    let path = home.join("agents").join(seat.id).join("agent.toml");
    let raw = read_regular_config(&path).map_err(|_| "cannot read employee profile")?;
    let parsed: toml::Table = raw.parse().map_err(|_| "invalid employee profile")?;
    Ok(parsed
        .get("agent")
        .and_then(|agent| agent.get("status"))
        .and_then(toml::Value::as_str)
        == Some("active"))
}

fn assessed(
    home: &Path,
    db: &UserDb,
    plan: &Plan,
    store: &Store,
    google_accounts: &OnceCell<Result<LinkedChatAccounts, String>>,
) -> Result<(String, Vec<usize>), String> {
    let generation = db.acl_generation()?;
    let mut blocked = Vec::new();
    for (index, binding) in plan.bindings.iter().enumerate() {
        if !account_authorized(home, db, binding, google_accounts)?
            || !active_profile(home, &binding.agent)?
            || crate::machine_employee::restriction_known(home, &binding.agent) != Some(false)
        {
            blocked.push(index);
        }
    }
    if generation != db.acl_generation()? {
        return Err("identity policy changed; preview again".into());
    }
    let token = fingerprint(&(plan, store.revision, generation, &blocked))?;
    Ok((token, blocked))
}

fn plan_changes(plan: &Plan, store: &Store) -> serde_json::Value {
    let old: BTreeMap<_, _> = store
        .grants
        .iter()
        .map(|grant| (&grant.binding.subject, &grant.binding))
        .collect();
    let new: BTreeMap<_, _> = plan
        .bindings
        .iter()
        .map(|binding| (&binding.subject, binding))
        .collect();
    let added = new
        .keys()
        .filter(|subject| !old.contains_key(*subject))
        .count();
    let removed = old
        .keys()
        .filter(|subject| !new.contains_key(*subject))
        .count();
    let updated = new
        .iter()
        .filter(|(subject, binding)| old.get(*subject).is_some_and(|old| old != *binding))
        .count();
    serde_json::json!({"added": added, "removed": removed, "updated": updated})
}

/// Read-only pre-upgrade operation. Works on a v1.88 data copy with no running
/// candidate gateway and never echoes route principals or credentials.
pub fn preview(home: &Path, plan: Option<&Path>) -> Result<serde_json::Value, String> {
    let store = read_store(home)?;
    let inventory = crate::handlers::channel_route_upgrade::offline_inventory(home)?;
    let db = if plan.is_some() || !store.grants.is_empty() {
        Some(
            crate::decision_notify::open_user_db_read_only(home)?
                .ok_or("identity database is missing")?,
        )
    } else {
        None
    };
    let google_accounts = OnceCell::new();
    let mut eligible = 0;
    if let Some(db) = &db {
        for grant in &store.grants {
            if account_authorized(home, db, &grant.binding, &google_accounts)?
                && active_profile(home, &grant.binding.agent)?
                && crate::machine_employee::restriction_known(home, &grant.binding.agent)
                    == Some(false)
            {
                eligible += 1;
            }
        }
    }
    let assessment = match plan {
        Some(path) => {
            let plan = read_plan(path)?;
            let db = db.as_ref().ok_or("identity database is missing")?;
            let (token, blocked) = assessed(home, db, &plan, &store, &google_accounts)?;
            Some(serde_json::json!({
                "preview_digest": token, "blocked_rows": blocked, "proposed_routes": plan.bindings.len(),
                "changes": plan_changes(&plan, &store),
            }))
        }
        None => None,
    };
    Ok(serde_json::json!({
        "schema_version": 1, "revision": store.revision, "current_routes": store.grants.len(),
        "current_eligible_routes": eligible, "current_ineligible_routes": store.grants.len() - eligible,
        "legacy_sources": inventory, "plan": assessment,
    }))
}

fn receipt(operation: &str, row: &Receipt, current_revision: u64) -> serde_json::Value {
    let state = if row.rolled_back.is_some() {
        "rolled_back"
    } else if row.revision == current_revision {
        "current"
    } else {
        "superseded"
    };
    serde_json::json!({
        "operation": operation, "applied_revision": row.revision, "rolled_back_revision": row.rolled_back,
        "state": state, "current_revision": current_revision,
    })
}

/// Apply one complete route snapshot. The previous route table and receipt
/// are atomically published in the same file; the legacy stores are untouched.
pub fn apply(home: &Path, path: &Path, preview_digest: &str) -> Result<serde_json::Value, String> {
    if !valid_digest(preview_digest) {
        return Err("invalid preview digest".into());
    }
    let plan = read_plan(path)?;
    let request = fingerprint(&(&plan, preview_digest))?;
    // Both manifest writers and profile lifecycle writers share this pinned
    // authority resource. Never acquire a replaceable path-based sidecar.
    let authority = duduclaw_core::authority_coordinator::AuthorityCoordinator::new(home);
    let _authority = authority
        .write()
        .map_err(|_| "cannot lock routing authority")?;
    let mut store = read_store(home)?;
    if let Some(previous) = store.receipts.get(&plan.operation) {
        return if previous.request == request {
            Ok(receipt(&plan.operation, previous, store.revision))
        } else {
            Err("operation id already used for another routing plan".into())
        };
    }
    let _google_identity = if plan
        .bindings
        .iter()
        .any(|row| row.subject.channel == googlechat_identity::CHANNEL)
    {
        googlechat_identity::lock_route_evidence(home)?
    } else {
        None
    };
    // Fence identity writers that predate the routing manifest. Holding an
    // SQLite reserved write transaction still admits the assessment readers.
    let mut identity = duduclaw_core::private_sqlite::open(
        home,
        "users.db",
        duduclaw_core::private_sqlite::Access::ReadWrite,
    )
    .map_err(|_| "cannot lock identity database")?
    .ok_or("identity database is missing")?;
    let _identity_transaction = identity
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| "identity database busy; retry the reviewed plan")?;
    let db = crate::decision_notify::open_user_db_read_only(home)?
        .ok_or("identity database is missing")?;
    let (expected, blocked) = assessed(home, &db, &plan, &store, &OnceCell::new())?;
    if expected != preview_digest || !blocked.is_empty() {
        return Err("routing plan changed or has blocked rows; preview again".into());
    }
    let next = store
        .revision
        .checked_add(1)
        .ok_or("routing revision exhausted")?;
    let previous = std::mem::replace(
        &mut store.grants,
        plan.bindings
            .into_iter()
            .map(|binding| Grant {
                binding,
                incarnation: next,
            })
            .collect(),
    );
    store.previous = Some((plan.operation.clone(), previous));
    store.revision = next;
    let row = Receipt {
        request,
        revision: next,
        rolled_back: None,
    };
    let response = receipt(&plan.operation, &row, next);
    store.receipts.insert(plan.operation, row);
    write_store(home, &store)?;
    Ok(response)
}

/// Restore the immediately preceding state only while the named operation
/// is current. A new incarnation invalidates deliveries held across rollback.
pub fn rollback(
    home: &Path,
    operation: &str,
    expected_revision: u64,
) -> Result<serde_json::Value, String> {
    if !duduclaw_core::is_valid_agent_id(operation) || expected_revision == 0 {
        return Err("invalid routing operation".into());
    }
    let authority = duduclaw_core::authority_coordinator::AuthorityCoordinator::new(home);
    let _authority = authority
        .write()
        .map_err(|_| "cannot lock routing authority")?;
    let mut store = read_store(home)?;
    let row = store
        .receipts
        .get_mut(operation)
        .ok_or("unknown routing operation")?;
    if row.revision != expected_revision {
        return Err("unexpected routing operation revision".into());
    }
    if row.rolled_back.is_some() {
        return Ok(receipt(operation, row, store.revision));
    }
    if store.revision != expected_revision {
        return Err("newer route settings would be overwritten".into());
    }
    let (_, mut grants) = store
        .previous
        .take()
        .filter(|(id, _)| id == operation)
        .ok_or("routing backup is unavailable")?;
    let next = store
        .revision
        .checked_add(1)
        .ok_or("routing revision exhausted")?;
    // Rollback restores routing only. Current non-operational, absent or
    // revoked bindings are still denied by live admission.
    for grant in &mut grants {
        grant.incarnation = next;
    }
    store.grants = grants;
    store.revision = next;
    row.rolled_back = Some(next);
    let response = receipt(operation, row, next);
    write_store(home, &store)?;
    Ok(response)
}

pub(crate) fn references_agent(home: &Path, id: &str) -> Result<bool, String> {
    read_store(home).map(|store| store.grants.iter().any(|grant| grant.binding.agent == id))
}

#[derive(Clone)]
pub(crate) struct InboundRoute(Grant, u64, Subject, Option<String>);

impl InboundRoute {
    /// Supplied by the authenticated provider adapter. The event identifies a
    /// delivery operation, and does not change the grant or session identity.
    pub(crate) fn with_provider_event(mut self, event: Option<String>) -> Self {
        self.3 = event;
        self
    }

    pub(crate) fn provider_event(&self) -> Option<String> {
        self.3.clone()
    }

    pub(crate) fn account(&self) -> &str {
        &self.0.binding.subject.account
    }
    pub(crate) fn scoped_takeover_person(&self) -> &str {
        &self.0.binding.user
    }
    pub(crate) fn same_owner(&self, other: &Self) -> bool {
        self.0.binding.user == other.0.binding.user && self.agent() == other.agent()
    }
    pub(crate) fn agent(&self) -> &str {
        &self.0.binding.agent
    }
    pub(crate) fn revision(&self) -> u64 {
        self.0.incarnation
    }
    pub(crate) fn stamp(&self) -> String {
        format!("{}:{}", self.revision(), self.1)
    }
    pub(crate) fn matches(
        &self,
        channel: &str,
        account: &str,
        conversation: &str,
        sender: &str,
    ) -> bool {
        let subject = &self.0.binding.subject;
        subject.channel == channel
            && subject.account == account
            && subject.conversation == conversation
            && subject.sender == sender
    }
    /// Compare the actual turn coordinates with the provider identity supplied
    /// by the adapter at admission, independently of the loaded grant.
    pub(crate) fn matches_turn(&self, conversation: &str, sender: &str) -> bool {
        let verified = &self.2;
        conversation == verified.conversation
            && sender == verified.sender
            && conversation
                .split_once(':')
                .is_some_and(|(channel, _)| channel == verified.channel)
            && self.matches(&verified.channel, &verified.account, conversation, sender)
            && crate::approval::CURRENT_TRUSTED_REPLY_TARGET
                .try_with(|target| {
                    target.as_ref().is_none_or(|target| {
                        target.context.channel == verified.channel
                            && target.context.account_id == verified.account
                            && target.context.principal_id == verified.sender
                    })
                })
                .unwrap_or(true)
    }
    pub(crate) fn matches_reply_session(&self, session: &str, sender: &str) -> bool {
        sender == self.2.sender && self.covers_session(session)
    }

    pub(crate) fn covers_session(&self, session: &str) -> bool {
        session == self.2.conversation
            || session == crate::trigger_route::called_session(&self.2.conversation, self.agent())
            || session == self.session_id()
    }

    /// One local history per provider subject and grant incarnation. The ACL
    /// epoch can invalidate a live operation without moving unrelated history.
    pub(crate) fn session_id(&self) -> String {
        let key = crate::channel_ingress::digest(&[
            "channel-session-v1", &self.owner_digest(), &self.revision().to_string(),
        ]);
        format!("{}:route:{key}", self.2.channel)
    }

    pub(crate) fn conversation(&self) -> &str {
        &self.2.conversation
    }

    pub(crate) fn transport_subject(&self) -> (&str, &str, &str, &str) {
        (&self.2.channel, &self.2.account, &self.2.conversation, &self.2.sender)
    }

    pub(crate) fn owner_digest(&self) -> String {
        // The binding consists exclusively of strings and has a stable field order.
        fingerprint(&self.0.binding).expect("route binding serializes")
    }
    pub(crate) async fn allows_session(&self, ctx: &ReplyContext, session: &str) -> bool {
        if !self.covers_session(session) {
            return false;
        }
        ctx.session_manager
            .session_matches_inbound_route(&self.session_id(), self.agent(), &self.owner_digest())
            .await
            .unwrap_or(false)
    }
    pub(crate) async fn open_turn_session(
        &self,
        ctx: &ReplyContext,
        session: &str,
    ) -> Option<crate::session::Session> {
        if !self.covers_session(session) {
            return None;
        }
        if !self.current(ctx).await {
            return None;
        }
        ctx.session_manager
            .prepare_inbound_session(&ctx.home_dir, &self.session_id(), self)
            .await
            .ok()
    }

    pub(crate) async fn prepare_session(&self, ctx: &ReplyContext, session: &str) -> bool {
        self.open_turn_session(ctx, session).await.is_some()
    }

    pub(crate) async fn session_current(
        &self,
        ctx: &ReplyContext,
        session: &str,
        generation: &str,
    ) -> bool {
        self.covers_session(session)
            && self.current(ctx).await
            && crate::session_origin::store::inbound_generation_matches(
                &ctx.home_dir,
                &self.session_id(),
                self.agent(),
                &self.owner_digest(),
                generation,
            )
    }

    pub(crate) async fn current(&self, ctx: &ReplyContext) -> bool {
        let binding = &self.2;
        admit(
            ctx,
            &binding.channel,
            &binding.account,
            &binding.conversation,
            &binding.sender,
        )
        .await
        .is_some_and(|route| route.0 == self.0 && route.1 == self.1)
    }
}

/// Reconstruct a live route only from a previously stored gateway witness.
pub(crate) fn restore_scheduled_route(
    home: &Path, channel: &str, account: &str, conversation: &str, sender: &str,
    stamp: &str, owner: &str,
) -> Option<InboundRoute> {
    let key = Subject {
        channel: channel.into(), account: account.into(),
        conversation: conversation.into(), sender: sender.into(),
    };
    let (grant, generation) = read_admission(home, &key)?;
    let route = InboundRoute(grant, generation, key, None);
    (route.stamp() == stamp && route.owner_digest() == owner).then_some(route)
}

fn read_admission(home: &Path, key: &Subject) -> Option<(Grant, u64)> {
    let db = crate::decision_notify::open_user_db_read_only(home)
        .ok()
        .flatten()?;
    let generation = db.acl_generation().ok()?;
    let grants = read_store(home).ok()?.grants;
    let grant = match grants.iter().find(|grant| &grant.binding.subject == key) {
        Some(grant) => grant.clone(),
        None => discord_threads::inherited(home, key, grants)?,
    };
    if !account_authorized(home, &db, &grant.binding, &OnceCell::new()).ok()?
        || !active_profile(home, &grant.binding.agent).ok()?
        || crate::machine_employee::restriction_known(home, &grant.binding.agent) != Some(false)
        || duduclaw_auth::acl::personal_restriction().is_some_and(|restriction| {
            restriction.denies(&grant.binding.user, &grant.binding.agent)
        })
        || db.acl_generation().ok()? != generation
    {
        return None;
    }
    Some((grant, generation))
}

struct RouteDeliveryLease {
    home: std::path::PathBuf,
    route: InboundRoute,
    session: Option<(String, Option<String>)>,
}

impl std::fmt::Debug for RouteDeliveryLease {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("RouteDeliveryLease")
    }
}

impl duduclaw_llm::CcrDeliveryLease for RouteDeliveryLease {
    fn still_valid(&self) -> bool {
        self.session.as_ref().is_none_or(|(session, generation)| {
            session_witness(&self.home, &self.route, session)
                .is_some_and(|live| &live == generation)
        }) && read_admission(&self.home, &self.route.2)
            .is_some_and(|route| route.0 == self.route.0 && route.1 == self.route.1)
    }
}

pub(crate) fn delivery_lease(home: &Path) -> duduclaw_llm::CcrDeliveryGuards {
    let mut guards = duduclaw_llm::CcrDeliveryGuards::default();
    if let Some(route) = scoped_route().flatten() {
        guards.push(std::sync::Arc::new(RouteDeliveryLease {
            home: home.into(),
            route,
            session: None,
        }));
    }
    guards
}

pub(crate) fn session_delivery_lease(
    home: &Path,
    route: InboundRoute,
    session: &str,
    generation: &str,
) -> duduclaw_llm::CcrDeliveryGuards {
    let mut guards = duduclaw_llm::CcrDeliveryGuards::default();
    let session = if route.covers_session(session) { route.session_id() } else { String::new() };
    guards.push(std::sync::Arc::new(RouteDeliveryLease {
        home: home.into(),
        route,
        session: Some((session, Some(generation.into()))),
    }));
    guards
}

// The outer Option is the authorization verdict; the inner Option is the
// observed generation. A missing row is safe to answer without creating it.
fn session_witness(home: &Path, route: &InboundRoute, session: &str) -> Option<Option<String>> {
    let conn = crate::session_origin::store::open_existing_sessions(
        home, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ).ok()?;
    match crate::session_origin::store::inbound_identity(&conn, session).ok()? {
        None => Some(None),
        Some((agent, generation, owner))
            if agent == route.agent() && owner.as_deref() == Some(route.owner_digest().as_str()) =>
        {
            Some(Some(generation))
        }
        _ => None,
    }
}

/// Read-only delivery fence for a host routing response, including when a
/// conversation has not started. Never prepare, archive or claim a session.
pub(crate) async fn route_notice_lease(
    ctx: &ReplyContext, route: &InboundRoute, session: &str,
) -> Option<duduclaw_llm::CcrDeliveryGuards> {
    if !route.covers_session(session) {
        return None;
    }
    let home = ctx.home_dir.clone();
    let route = route.clone();
    let session = route.session_id();
    tokio::task::spawn_blocking(move || {
        let generation = session_witness(&home, &route, &session)?;
        let mut guards = duduclaw_llm::CcrDeliveryGuards::default();
        guards.push(std::sync::Arc::new(RouteDeliveryLease {
            home, route, session: Some((session, generation)),
        }));
        Some(guards)
    }).await.ok().flatten()
}

/// Called only with the adapter's verified provider identity and conversation.
/// A public display name, allowlist or legacy default is never an input.
pub(crate) async fn admit(
    ctx: &ReplyContext,
    channel: &str,
    account: &str,
    conversation: &str,
    sender: &str,
) -> Option<InboundRoute> {
    if !valid_identifier(account) || !valid_identifier(conversation) || !valid_identifier(sender) {
        return None;
    }
    let home = ctx.home_dir.clone();
    let key = Subject {
        channel: channel.into(),
        account: account.into(),
        conversation: conversation.into(),
        sender: sender.into(),
    };
    let lookup = key.clone();
    let (grant, generation) = tokio::task::spawn_blocking(move || read_admission(&home, &lookup))
        .await
        .ok()
        .flatten()?;
    let route = InboundRoute(grant, generation, key, None);
    let registry = ctx.registry.read().await;
    let agent = registry.get(route.agent())?;
    (agent.config.agent.status.is_operational() && !crate::machine_employee::requires_admin(agent))
        .then_some(route)
}

#[async_trait::async_trait]
pub(crate) trait LiveTransportCheck: Send + Sync {
    async fn valid(&self) -> bool;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DiscordGoalBinding {
    route_stamp: String,
    generation: String,
}

/// Status updates are owned by one admitted turn. Detached refresh tasks wait
/// for the reply pipeline to bind its actual session generation.
pub(crate) struct TurnStatus {
    ctx: std::sync::Arc<ReplyContext>,
    route: Option<InboundRoute>,
    session: String,
    sender: String,
    discord_scope: Option<crate::discord::StatusAccess>,
    authority: duduclaw_mcp_boundary::io_authority::CapturedAuthority,
    ordinary: duduclaw_llm::CcrDeliveryGuards,
    generation: tokio::sync::watch::Sender<Option<String>>,
    goal_nonce: std::sync::OnceLock<String>,
}

impl TurnStatus {
    pub(crate) async fn new(
        ctx: std::sync::Arc<ReplyContext>,
        route: Option<InboundRoute>,
        session: &str,
        sender: &str,
        discord_scope: Option<crate::discord::StatusAccess>,
    ) -> std::sync::Arc<Self> {
        let ordinary = match route.clone() {
            Some(route) => crate::session::routed_takeover::ordinary_delivery_lease(
                &ctx.home_dir, route,
            ).await,
            None => duduclaw_llm::CcrDeliveryGuards::default(),
        };
        std::sync::Arc::new(Self {
            ctx, route, session: session.into(), sender: sender.into(), discord_scope,
            authority: duduclaw_mcp_boundary::io_authority::capture(),
            ordinary, generation: tokio::sync::watch::channel(None).0,
            goal_nonce: std::sync::OnceLock::new(),
        })
    }

    pub(crate) async fn scope<F: std::future::Future>(
        self: &std::sync::Arc<Self>,
        future: F,
    ) -> F::Output {
        ACTIVE_TURN_STATUS.scope(self.clone(), Box::pin(future)).await
    }

    pub(crate) async fn transport<F: std::future::Future>(
        self: &std::sync::Arc<Self>,
        request: F,
    ) -> F::Output {
        self.authority.scope(check_transport(self.clone(), request)).await
    }

    /// Cleanup is limited by the caller to IDs returned for this turn's
    /// transient messages. Route revocation must not leave those messages
    /// visible, but the original isolation authority still governs the I/O.
    pub(crate) async fn cleanup<F: std::future::Future>(&self, request: F) -> F::Output {
        self.authority.scope(request).await
    }

    pub(crate) fn active_discord_goal(session: &str) -> Option<std::sync::Arc<Self>> {
        ACTIVE_TURN_STATUS.try_with(|status| {
            status.discord_goal_binding(session).map(|_| status.clone())
        }).ok().flatten()
    }

    pub(crate) fn discord_goal_binding(&self, session: &str) -> Option<DiscordGoalBinding> {
        let route = self.route.as_ref()?;
        if self.discord_scope.is_none() || route.session_id() != session {
            return None;
        }
        Some(DiscordGoalBinding {
            route_stamp: route.stamp(),
            generation: self.generation.borrow().clone()?,
        })
    }

    pub(crate) fn bind_discord_goal(&self, session: &str, binding: &DiscordGoalBinding) -> bool {
        if self.discord_scope.is_none()
            || !self.route.as_ref().is_some_and(|route| {
                route.session_id() == session && route.stamp() == binding.route_stamp
            })
        {
            return false;
        }
        self.bind_generation(&binding.generation);
        self.discord_goal_binding(session).as_ref() == Some(binding)
    }

    fn bind_generation(&self, generation: &str) {
        self.generation.send_if_modified(|bound| {
            if bound.is_some() {
                return false;
            }
            *bound = Some(generation.to_owned());
            true
        });
    }

    pub(crate) fn remember_goal_nonce(&self, nonce: String) {
        let _ = self.goal_nonce.set(nonce);
    }

    pub(crate) fn goal_nonce(&self) -> Option<&str> {
        self.goal_nonce.get().map(String::as_str)
    }

    pub(crate) fn discord_goal_sender(&self) -> Option<&str> {
        self.discord_scope.as_ref().map(|_| self.sender.as_str())
    }

    pub(crate) fn discord_goal_source(&self) -> Option<(&str, Option<&str>)> {
        let access = self.discord_scope.as_ref()?;
        Some(access.goal_source())
    }

    pub(crate) async fn mint_discord_goal_proof(&self) -> Result<String, String> {
        if !self.valid().await {
            return Err("channel goal authority changed before proof creation".into());
        }
        let route = self.route.clone().ok_or("channel route unavailable")?;
        let binding = self.discord_goal_binding(&route.session_id())
            .ok_or("channel session unavailable")?;
        let home = self.ctx.home_dir.clone();
        let authority = self.authority.clone();
        tokio::task::spawn_blocking(move || {
            authority.run(|| {
                authority.verify().map_err(|error| error.to_string())?;
                crate::recipient_guard::origin::mint_discord_goal(&home, &route, &binding.generation)
            })
        }).await.map_err(|error| error.to_string())?
    }

    /// Keep the route writers and conversation reset out of the actual local task commit.
    /// Model and network operations must already have completed before reaching this point.
    pub(crate) fn commit_discord_goal<T>(
        &self, publish: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let route = self.route.as_ref().ok_or("channel route unavailable")?;
        let session = route.session_id();
        let binding = self.discord_goal_binding(&session).ok_or("channel session unavailable")?;
        commit_local(&self.ctx.home_dir, route, || {
            crate::session_origin::store::commit_inbound_generation(
                &self.ctx.home_dir, &session, route.agent(), &route.owner_digest(), &binding.generation,
                || {
                    self.authority.verify().map_err(|error| error.to_string())?;
                    if !self.ordinary.still_valid_blocking() {
                        return Err("channel goal no longer has the original turn authority".into());
                    }
                    publish()
                },
            )
        })
    }

    pub(crate) async fn wait_until_bound(&self) -> bool {
        if self.route.is_none() {
            return false;
        }
        self.generation.subscribe().wait_for(Option::is_some).await.is_ok()
    }
}

pub(crate) fn bind_turn_status(route: &InboundRoute, session: &str, generation: &str) {
    let _ = ACTIVE_TURN_STATUS.try_with(|status| {
        if status.route.as_ref().is_some_and(|expected| {
            expected.stamp() == route.stamp() && expected.session_id() == session
        }) {
            status.bind_generation(generation);
        }
    });
}

#[async_trait::async_trait]
impl LiveTransportCheck for TurnStatus {
    async fn valid(&self) -> bool {
        if self.authority.verify().is_err() {
            return false;
        }
        let (Some(route), Some(generation)) =
            (&self.route, self.generation.borrow().clone())
        else {
            return false;
        };
        let policy = if let Some(access) = &self.discord_scope {
            let Some(policy) = access.read(&self.ctx, route, &self.session).await else {
                return false;
            };
            Some(policy)
        } else {
            None
        };
        allows_adapter_effect(&self.ctx, Some(route), &self.session, &self.sender, policy.as_ref()).await
            && route.session_current(&self.ctx, &self.session, &generation).await
            && self.ordinary.still_valid().await
    }
}

pub(crate) struct TransportFence {
    source: Option<crate::channel_reply::ReplyDeliveryFence>,
    live: Vec<std::sync::Arc<dyn LiveTransportCheck>>,
}

impl TransportFence {
    pub(crate) async fn valid(&self) -> bool {
        if let Some(source) = &self.source
            && !source.valid().await
        {
            return false;
        }
        for live in &self.live {
            if !live.valid().await {
                if let Some(source) = &self.source {
                    source.refuse();
                }
                return false;
            }
        }
        self.source
            .as_ref()
            .is_none_or(|source| source.latched_valid())
    }
}

tokio::task_local! {
    static ACTIVE_TURN_STATUS: std::sync::Arc<TurnStatus>;
    static CURRENT_ROUTE: Option<InboundRoute>;
    static TRANSPORT_FENCE: Option<crate::channel_reply::ReplyDeliveryFence>;
    static LIVE_TRANSPORT_CHECK: Vec<std::sync::Arc<dyn LiveTransportCheck>>;
}

pub(crate) async fn check_transport<F: std::future::Future>(
    check: std::sync::Arc<dyn LiveTransportCheck>,
    request: F,
) -> F::Output {
    let mut checks = LIVE_TRANSPORT_CHECK.try_with(Clone::clone).unwrap_or_default();
    checks.push(check);
    LIVE_TRANSPORT_CHECK.scope(checks, Box::pin(request)).await
}

/// Copy the reply's existing fence into providers that obtain a token,
/// retry a request, or upload media after their caller has returned a reply.
pub(crate) async fn transport<F: std::future::Future>(
    reply: Option<&crate::channel_reply::GuardedReply>,
    request: F,
) -> F::Output {
    TRANSPORT_FENCE
        .scope(reply.map(|reply| reply.delivery_fence()), Box::pin(request))
        .await
}

pub(crate) fn transport_fence() -> Option<TransportFence> {
    let source = TRANSPORT_FENCE.try_with(Clone::clone).ok().flatten();
    let live = LIVE_TRANSPORT_CHECK.try_with(Clone::clone).unwrap_or_default();
    (source.is_some() || !live.is_empty()).then_some(TransportFence { source, live })
}

pub(crate) async fn before_transport() -> bool {
    match transport_fence() {
        Some(fence) => fence.valid().await,
        None => true,
    }
}

pub(crate) async fn scope<F: std::future::Future>(
    route: Option<InboundRoute>,
    inner: F,
) -> F::Output {
    CURRENT_ROUTE.scope(route, Box::pin(inner)).await
}

pub(crate) async fn guarded<F>(
    ctx: &ReplyContext,
    route: Option<&InboundRoute>,
    account: &str,
    inner: F,
) -> crate::channel_reply::GuardedReply
where
    F: std::future::Future<Output = crate::channel_reply::GuardedReply>,
{
    if route.is_some_and(|route| !valid_identifier(account) || route.account() != account) {
        return crate::channel_reply::GuardedReply::route_refused();
    }
    let mut reply = scope(route.cloned(), inner).await;
    if let Some(route) = route {
        if !route.current(ctx).await {
            reply.refuse_delivery();
            reply.text.clear();
        }
    }
    reply
}

pub(crate) async fn current(ctx: &ReplyContext, route: Option<&InboundRoute>) -> bool {
    match route {
        Some(route) => route.current(ctx).await,
        None => false,
    }
}

/// Read-only common preflight for adapter-owned group history and status writes.
pub(crate) async fn allows_adapter_effect(
    ctx: &ReplyContext,
    route: Option<&InboundRoute>,
    session: &str,
    sender: &str,
    policy: Option<&crate::channel_reply::UserAccessPolicy>,
) -> bool {
    let Some(route) = route else {
        return false;
    };
    if !route.matches_reply_session(session, sender)
        || !route.current(ctx).await
        || !crate::session::routed_takeover::allows_ordinary(&ctx.home_dir, route).await
    {
        return false;
    }
    let refusal = match policy {
        Some(policy) => {
            crate::channel_reply::check_command_access_with_policy(ctx, session, sender, "", policy)
                .await
        }
        None => crate::channel_reply::check_command_access_gate(ctx, session, sender, "").await,
    };
    if refusal.is_some() {
        return false;
    }
    let registry = ctx.registry.read().await;
    crate::entry_gate::resolve_and_check(&ctx.home_dir, &registry, route.agent()).is_ok()
}

pub(crate) async fn media_base(
    ctx: &ReplyContext,
    route: Option<&InboundRoute>,
) -> Option<std::path::PathBuf> {
    let route = route?;
    let conversation = &route.0.binding.subject.conversation;
    let called = crate::trigger_route::called_session(conversation, route.agent());
    if !route.current(ctx).await
        || !route.allows_session(ctx, conversation).await
        || !route.allows_session(ctx, &called).await
    {
        return None;
    }
    ctx.registry
        .read()
        .await
        .get(route.agent())
        .map(|agent| agent.dir.clone())
}

/// Serialize the local publication itself with routing and identity writers.
/// Do not hold these locks while staging bytes or while sending to a provider.
pub(crate) fn commit_local<T>(
    home: &Path,
    route: &InboundRoute,
    publish: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    publish_if_current(home, route, publish)?
        .ok_or_else(|| "channel route changed before publication".into())
}

/// `None` means live admission denied the event before the write. Failures
/// acquiring the publication locks or writing the inbox still request a retry.
pub(crate) fn publish_if_current<T>(
    home: &Path,
    route: &InboundRoute,
    publish: impl FnOnce() -> Result<T, String>,
) -> Result<Option<T>, String> {
    let _authority = duduclaw_core::authority_coordinator::AuthorityCoordinator::new(home)
        .read()
        .map_err(|_| "channel route authority unavailable")?;
    let _google_identity = if route.2.channel == googlechat_identity::CHANNEL {
        googlechat_identity::lock_route_evidence(home)?
    } else {
        None
    };
    let mut connection = duduclaw_core::private_sqlite::open(
        home,
        "users.db",
        duduclaw_core::private_sqlite::Access::ReadWrite,
    )
    .map_err(|_| "channel route identity unavailable")?
    .ok_or("channel route identity unavailable")?;
    let _identity = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| "channel route identity unavailable")?;
    if !read_admission(home, &route.2).is_some_and(|live| live.0 == route.0 && live.1 == route.1) {
        return Ok(None);
    }
    publish().map(Some)
}

pub(crate) fn scoped_route() -> Option<Option<InboundRoute>> {
    CURRENT_ROUTE.try_with(Clone::clone).ok()
}

/// Leave account recovery and decision controls on their own authenticated
/// handler paths. This never classifies a model command as a control.
pub(crate) fn control(text: &str) -> bool {
    crate::channel_decision_route::is_strict_decision(text)
        || crate::chat_commands::parse_takeover(text).is_some()
        || matches!(
            crate::chat_commands::parse_command(text, None),
            Some(crate::chat_commands::ChatCommand::Pair(_))
        )
}

mod control_receipts;
pub(crate) mod discord_threads;
pub(crate) use control_receipts::{CallbackAuthority, ControlOutcome, run_verified_callback};

pub(crate) fn callback_control_kind(text: &str) -> &'static str {
    if crate::channel_decision_route::is_strict_decision(text) {
        "decision"
    } else if crate::chat_commands::parse_takeover(text).is_some() {
        "takeover"
    } else {
        "pair"
    }
}

/// Read redacted pending control receipts from the selected gateway home.
pub fn pending_control_receipts(
    home: &Path,
    event: Option<&str>,
) -> Result<serde_json::Value, String> {
    control_receipts::pending_receipts(home, event)
}

/// Inspect the receipt journal and preview one bounded capacity grant.
pub fn preview_control_receipt_capacity(
    home: &Path,
    include_plan: bool,
) -> Result<serde_json::Value, String> {
    control_receipts::preview_capacity(home, include_plan)
}

/// Apply a reviewed receipt capacity grant while the gateway is offline.
pub fn extend_control_receipt_capacity(
    home: &Path,
    confirm: &str,
) -> Result<serde_json::Value, String> {
    control_receipts::extend_capacity(home, confirm)
}

/// Mark one reviewed receipt reconciled while holding the offline home lock.
pub fn reconcile_control_receipt(
    home: &Path,
    event: &str,
    confirm: &str,
    disposition: &str,
) -> Result<serde_json::Value, String> {
    control_receipts::agree_reconciled(home, event, confirm, disposition)
}

pub(crate) async fn run_verified_text_control(
    ctx: &ReplyContext,
    context: &crate::approval::DecisionContext,
    session: &str,
    scope: crate::decision_notify::DecisionAccessScope<'_>,
    text: &str,
) -> Option<String> {
    if crate::channel_decision_route::is_strict_decision(text) {
        return crate::decision_notify::route_trusted_decision_fastlane_with_scope(
            ctx, context, text, scope,
        )
        .await
        .map(|result| result.unwrap_or_else(|error| format!("⚠ {error}")));
    }
    if let Some(action) = crate::chat_commands::parse_takeover(text) {
        crate::decision_notify::check_trusted_decision_access(ctx, context, scope, text)
            .await
            .ok()?;
        let route = admit(ctx, &context.channel, &context.account_id, session, &context.principal_id).await?;
        let text = crate::session::routed_takeover::command(
            ctx, &route, crate::session::routed_takeover::provider_event(), &action,
        ).await;
        return route.current(ctx).await.then_some(text);
    }
    if matches!(
        crate::chat_commands::parse_command(text, None),
        Some(crate::chat_commands::ChatCommand::Pair(_))
    ) {
        let policy = crate::decision_notify::read_trusted_channel_access(ctx, context, scope)
            .await
            .ok()?;
        return crate::channel_reply::check_user_access_gate_with_policy(
            ctx,
            session,
            &context.principal_id,
            text,
            &policy,
        )
        .await;
    }
    None
}

/// Guidance goes only to an authenticated destination allowed by the
/// adapter's own access policy. It carries no route or identity data.
pub(crate) async fn setup_notice(ctx: &ReplyContext, session: &str, sender: &str) -> bool {
    let Some((channel, _)) = session.split_once(':') else {
        return false;
    };
    !sender.is_empty()
        && sender != "unknown"
        && sender != "anonymous"
        && crate::channel_reply::check_user_access_gate(ctx, session, sender, "")
            .await
            .is_none()
        && crate::trigger_route::allow_direct_reply(
            channel,
            session,
            sender,
            crate::trigger_route::turn::ReplyKind::Refusal,
        )
}

#[cfg(test)]
pub(crate) fn fixture_plan(
    home: &Path,
    operation: &str,
    bindings: &[(&str, &str, &str, &str, &str, &str)],
) -> (std::path::PathBuf, String) {
    let path = home.join("synthetic-route-plan.json");
    let plan = Plan {
        operation: operation.into(),
        bindings: bindings
            .iter()
            .map(
                |&(channel, account, conversation, sender, user, agent)| Binding {
                    subject: Subject {
                        channel: channel.into(),
                        account: account.into(),
                        conversation: conversation.into(),
                        sender: sender.into(),
                    },
                    user: user.into(),
                    agent: agent.into(),
                },
            )
            .collect(),
    };
    std::fs::write(&path, serde_json::to_string(&plan).unwrap()).unwrap();
    let report = preview(home, Some(&path)).unwrap();
    assert_eq!(report["plan"]["blocked_rows"], serde_json::json!([]));
    (
        path,
        report["plan"]["preview_digest"]
            .as_str()
            .unwrap()
            .to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rm246_turn_status_rejects_unbound_rotated_and_revoked_sends() {
        use crate::isolation_http::LiveRequest;

        let (dir, ctx, _runtime, _calls) =
            crate::channel_reply::entry_gate_test_helpers::owned_channel(
                duduclaw_core::types::RuntimeType::Codex,
            ).await;
        let ctx = std::sync::Arc::new(ctx);
        let home = dir.path();
        let db = UserDb::new(&home.join("users.db")).unwrap();
        let user = db.create_user(
            "status-test@example.test", "Status test", "Synthetic-234567",
            duduclaw_auth::UserRole::Employee,
        ).unwrap();
        db.bind_channel_identity(&user.id, "telegram", "42", true).unwrap();
        db.bind_agent(&user.id, "worker", AccessLevel::Operator).unwrap();
        let conversation = "telegram:42";
        let rows = [("telegram", "status-bot", conversation, "42", user.id.as_str(), "worker")];
        let (path, digest) = fixture_plan(home, "turn-status", &rows);
        apply(home, &path, &digest).unwrap();
        let route = admit(&ctx, "telegram", "status-bot", conversation, "42").await.unwrap();
        let session = route.session_id();
        let status = TurnStatus::new(ctx.clone(), Some(route.clone()), conversation, "42", None).await;
        let provider = crate::test_channel_provider::TestChannelProvider::start().await;
        let url = crate::test_channel_provider::url(
            &provider.token, "https://api.telegram.org/sendChatAction",
        );
        let http = reqwest::Client::new();
        let send = || async {
            status.transport(async { http.post(&url).send_authorized().await }).await
        };

        assert!(send().await.is_err());
        assert!(provider.requests().is_empty());

        let first = route.open_turn_session(&ctx, conversation).await.unwrap();
        status.scope(async { bind_turn_status(&route, &session, &first.created_at) }).await;
        assert!(status.wait_until_bound().await);
        assert!(send().await.is_ok());
        assert_eq!(provider.requests().len(), 1);

        ctx.session_manager.clear_routed_history(home, &route, &session, false, false, || Ok(()))
            .await.unwrap().unwrap();
        let replacement = route.open_turn_session(&ctx, conversation).await.unwrap();
        assert_ne!(first.created_at, replacement.created_at);
        status.scope(async { bind_turn_status(&route, &session, &replacement.created_at) }).await;
        assert!(send().await.is_err());

        let fresh = TurnStatus::new(ctx.clone(), Some(route.clone()), conversation, "42", None).await;
        fresh.scope(async { bind_turn_status(&route, &session, &replacement.created_at) }).await;
        assert!(fresh.valid().await);
        db.unbind_channel_identity("telegram", "42").unwrap();
        let denied = fresh.transport(async { http.post(&url).send_authorized().await }).await;
        assert!(denied.is_err());
        assert_eq!(provider.requests().len(), 1);
    }

    #[tokio::test]
    async fn rm246_turn_status_cleanup_requires_the_captured_isolation_authority() {
        use crate::isolation_http::LiveRequest;
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

        let (_dir, ctx, _runtime, _calls) =
            crate::channel_reply::entry_gate_test_helpers::owned_channel(
                duduclaw_core::types::RuntimeType::Codex,
            ).await;
        let live = Arc::new(AtomicBool::new(true));
        let status = duduclaw_mcp_boundary::io_authority::scope(
            crate::isolation_io_test_support::context(live.clone()),
            TurnStatus::new(Arc::new(ctx), None, "telegram:42", "42", None),
        ).await;
        let provider = crate::test_channel_provider::TestChannelProvider::start().await;
        let url = crate::test_channel_provider::url(
            &provider.token, "https://api.telegram.org/deleteMessage",
        );
        let client = reqwest::Client::new();
        assert!(!status.valid().await);
        assert!(status.cleanup(async { client.post(&url).send_authorized().await }).await.is_ok());
        assert_eq!(provider.requests().len(), 1);

        live.store(false, Ordering::SeqCst);
        assert!(status.cleanup(async { client.post(&url).send_authorized().await }).await.is_err());
        assert_eq!(provider.requests().len(), 1);
    }

    #[tokio::test]
    async fn rm246_googlechat_identity_conflict_blocks_plan_and_held_route() {
        use crate::googlechat_identity::test_support::{link_google, set_derivation};
        use duduclaw_llm::CcrDeliveryLease;

        let (dir, ctx, _runtime, _calls) =
            crate::channel_reply::entry_gate_test_helpers::owned_channel(
                duduclaw_core::types::RuntimeType::Codex,
            )
            .await;
        let home = dir.path();
        let db = UserDb::new(&home.join("users.db")).unwrap();
        let alice = db
            .create_user(
                "route-alice@example.test",
                "Alice",
                "Synthetic-234567",
                duduclaw_auth::UserRole::Employee,
            )
            .unwrap()
            .id;
        let bob = db
            .create_user(
                "route-bob@example.test",
                "Bob",
                "Synthetic-234567",
                duduclaw_auth::UserRole::Employee,
            )
            .unwrap()
            .id;
        db.bind_channel_identity(&alice, "googlechat", "users/42", true)
            .unwrap();
        db.bind_channel_identity(&bob, "googlechat", "users/43", true)
            .unwrap();
        for user in [&alice, &bob] {
            db.bind_agent(user, "worker", AccessLevel::Operator)
                .unwrap();
        }

        set_derivation(home, true);
        link_google(home, &[(&alice, "42", "connected")]);
        let conversation = "googlechat:spaces/DM1";
        let rows = [
            (
                "googlechat",
                "bot-a",
                conversation,
                "users/42",
                alice.as_str(),
                "worker",
            ),
            (
                "googlechat",
                "bot-b",
                conversation,
                "users/43",
                bob.as_str(),
                "worker",
            ),
        ];
        let (path, digest) = fixture_plan(home, "initial-identity-check", &rows);
        apply(home, &path, &digest).unwrap();
        let (path, reviewed) = fixture_plan(home, "recheck-identity", &rows);
        let route = admit(&ctx, "googlechat", "bot-a", conversation, "users/42")
            .await
            .unwrap();
        let other = admit(&ctx, "googlechat", "bot-b", conversation, "users/43")
            .await
            .unwrap();
        assert!(
            admit(&ctx, "googlechat", "bot-b", conversation, "users/42")
                .await
                .is_none()
        );
        let delivery = RouteDeliveryLease {
            home: home.into(),
            route: route.clone(),
            session: None,
        };
        assert!(delivery.still_valid());

        // Identity evidence changes independently of users.db ACL and the manifest.
        let manifest = std::fs::read(home.join(STORE)).unwrap();
        let generation = db.acl_generation().unwrap();
        link_google(home, &[(&bob, "42", "connected")]);
        assert_eq!(db.acl_generation().unwrap(), generation);
        let result = preview(home, Some(&path)).unwrap();
        assert_eq!(result["plan"]["blocked_rows"], serde_json::json!([0]));
        assert_eq!(result["current_eligible_routes"], 1);
        assert!(apply(home, &path, &reviewed).is_err());
        assert_eq!(std::fs::read(home.join(STORE)).unwrap(), manifest);
        assert!(!route.current(&ctx).await);
        assert!(other.current(&ctx).await);
        assert!(!delivery.still_valid());

        let marker = home.join("fixture-published");
        let write = || std::fs::write(&marker, "synthetic").map_err(|e| e.to_string());
        assert_eq!(publish_if_current(home, &route, write).unwrap(), None);
        assert!(!marker.exists());
        assert!(commit_local(home, &route, write).is_err());
        assert!(!marker.exists());

        // With derivation disabled the original exact manual grants apply.
        set_derivation(home, false);
        assert!(route.current(&ctx).await);
        assert!(delivery.still_valid());
        commit_local(home, &route, write).unwrap();
        assert!(marker.is_file());
    }

    #[tokio::test]
    async fn rm246_googlechat_identity_unreadable_or_google_only_cannot_authorize_route() {
        use crate::googlechat_identity::test_support::{link_google, set_derivation};

        let (dir, ctx, _runtime, _calls) =
            crate::channel_reply::entry_gate_test_helpers::owned_channel(
                duduclaw_core::types::RuntimeType::Codex,
            )
            .await;
        let home = dir.path();
        let db = UserDb::new(&home.join("users.db")).unwrap();
        let user = db
            .create_user(
                "route-member@example.test",
                "Member",
                "Synthetic-234567",
                duduclaw_auth::UserRole::Employee,
            )
            .unwrap()
            .id;
        db.bind_channel_identity(&user, "googlechat", "users/42", true)
            .unwrap();
        db.bind_agent(&user, "worker", AccessLevel::Operator)
            .unwrap();
        set_derivation(home, true);
        link_google(home, &[(&user, "42", "connected")]);
        let session = "googlechat:spaces/DM2";
        let row = (
            "googlechat",
            "bot-a",
            session,
            "users/42",
            user.as_str(),
            "worker",
        );
        let (path, digest) = fixture_plan(home, "known-manual", &[row]);
        apply(home, &path, &digest).unwrap();
        let route = admit(&ctx, "googlechat", "bot-a", session, "users/42")
            .await
            .unwrap();
        let (path, reviewed) = fixture_plan(home, "new-reviewed-plan", &[row]);

        std::fs::write(crate::person_credentials::path(home), "invalid-json").unwrap();
        assert_eq!(
            preview(home, Some(&path)).unwrap()["plan"]["blocked_rows"],
            serde_json::json!([0])
        );
        assert!(apply(home, &path, &reviewed).is_err());
        assert!(!route.current(&ctx).await);
        assert_eq!(
            publish_if_current(home, &route, || panic!(
                "unreadable identity cannot publish"
            ))
            .unwrap(),
            None::<()>,
        );

        // Turning the feature off ignores even an unreadable credential store.
        set_derivation(home, false);
        assert!(route.current(&ctx).await);
        std::fs::write(
            home.join("config.toml"),
            "[google]\nchat_identity_from_account = 'malformed'\n",
        )
        .unwrap();
        assert!(!route.current(&ctx).await);
        set_derivation(home, true);
        link_google(home, &[(&user, "42", "connected")]);
        db.unbind_channel_identity("googlechat", "users/42")
            .unwrap();
        assert_eq!(
            googlechat_identity::verified_user_id(home, &db, "googlechat", "users/42")
                .unwrap()
                .as_deref(),
            Some(user.as_str()),
        );
        assert_eq!(
            preview(home, Some(&path)).unwrap()["plan"]["blocked_rows"],
            serde_json::json!([0])
        );
        assert!(
            admit(&ctx, "googlechat", "bot-a", session, "users/42")
                .await
                .is_none()
        );
        assert!(apply(home, &path, &reviewed).is_err());
    }

    #[tokio::test]
    async fn rm246_routed_history_reset_needs_current_authority_and_preserves_foreign_rows() {
        use crate::channel_reply::entry_gate_test_helpers::{bind_fixture_channel_route, owned_channel};
        use crate::session::RoutedHistoryChange;
        use std::cell::Cell;

        let (home, ctx, _runtime, _calls) =
            owned_channel(duduclaw_core::types::RuntimeType::Codex).await;
        let conversation = "googlechat:spaces/S:thread:spaces/S/threads/T";
        bind_fixture_channel_route(home.path(), "googlechat", "bot-a", conversation, "users/42", "worker");
        let route = admit(&ctx, "googlechat", "bot-a", conversation, "users/42").await.unwrap();
        let bucket = crate::trigger_route::called_session(conversation, "worker");
        ctx.session_manager.get_or_create(conversation, "main").await.unwrap();
        let effects = Cell::new(0);
        let increment = || { effects.set(effects.get() + 1); Ok(()) };

        assert_eq!(
            ctx.session_manager.clear_routed_history(
                home.path(), &route, conversation, false, false, increment,
            ).await.unwrap().unwrap(),
            RoutedHistoryChange::Cleared,
        );
        assert_eq!(effects.get(), 1);
        assert!(ctx.session_manager.get_or_create(conversation, "main").await.is_ok());

        route.open_turn_session(&ctx, &bucket).await.unwrap();
        assert_eq!(
            ctx.session_manager.clear_routed_history(
                home.path(), &route, &bucket, false, true, increment,
            ).await.unwrap().unwrap(),
            RoutedHistoryChange::Cleared,
        );
        assert!(ctx.session_manager.turn_generation(&route.session_id()).await.unwrap().is_none());
        assert!(ctx.session_manager.get_or_create(conversation, "main").await.is_ok());
        assert_eq!(effects.get(), 2);

        UserDb::new(&home.path().join("users.db")).unwrap()
            .unbind_channel_identity("googlechat", "users/42").unwrap();
        assert!(ctx.session_manager.clear_routed_history(
            home.path(), &route, &bucket, false, true, increment,
        ).await.is_err());
        assert_eq!(effects.get(), 2);
    }

    #[tokio::test]
    async fn rm246_offline_plan_retry_conflict_rollback_and_revocation() {
        let (home, ctx, _runtime, _calls) =
            crate::channel_reply::entry_gate_test_helpers::owned_channel(
                duduclaw_core::types::RuntimeType::Codex,
            )
            .await;
        let db = UserDb::new(&home.path().join("users.db")).unwrap();
        let user = db
            .create_user(
                "synthetic@example.test",
                "Synthetic",
                "Synthetic-234567",
                duduclaw_auth::UserRole::Employee,
            )
            .unwrap();
        for employee in ["worker", "main"] {
            db.bind_agent(&user.id, employee, AccessLevel::Operator)
                .unwrap();
        }
        db.bind_channel_identity(&user.id, "telegram", "42", true)
            .unwrap();
        let row = (
            "telegram",
            "test-bot",
            "telegram:42",
            "42",
            user.id.as_str(),
            "worker",
        );
        let (path, digest) = fixture_plan(home.path(), "first", &[row]);
        let first_plan = home.path().join("first.json");
        std::fs::copy(&path, &first_plan).unwrap();
        let first_digest = digest.clone();
        assert!(!home.path().join(STORE).exists());
        let first = apply(home.path(), &path, &digest).unwrap();
        assert_eq!(first["state"], "current");
        assert_eq!(apply(home.path(), &path, &digest).unwrap(), first);
        assert!(apply(home.path(), &path, &"0".repeat(64)).is_err());
        let held = admit(&ctx, "telegram", "test-bot", "telegram:42", "42")
            .await
            .unwrap();
        assert!(
            admit(&ctx, "telegram", "other-bot", "telegram:42", "42")
                .await
                .is_none()
        );
        assert!(
            admit(&ctx, "telegram", "test-bot", "telegram:42:9", "42")
                .await
                .is_none()
        );
        let (path, pending) = fixture_plan(
            home.path(),
            "second",
            &[(row.0, row.1, row.2, row.3, row.4, "main")],
        );
        db.unbind_channel_identity("telegram", "42").unwrap();
        assert!(!held.current(&ctx).await);
        assert_eq!(
            preview(home.path(), Some(&path)).unwrap()["plan"]["blocked_rows"],
            serde_json::json!([0])
        );
        assert!(apply(home.path(), &path, &pending).is_err());
        db.bind_channel_identity(&user.id, "telegram", "42", true)
            .unwrap();
        assert!(!held.current(&ctx).await);
        assert!(apply(home.path(), &path, &pending).is_err());
        let digest = preview(home.path(), Some(&path)).unwrap()["plan"]["preview_digest"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            apply(home.path(), &path, &digest).unwrap()["applied_revision"],
            2
        );
        let superseded = apply(home.path(), &first_plan, &first_digest).unwrap();
        assert_eq!(superseded["state"], "superseded");
        assert_eq!(superseded["current_revision"], 2);
        assert_eq!(
            admit(&ctx, "telegram", "test-bot", "telegram:42", "42")
                .await
                .unwrap()
                .agent(),
            "main"
        );
        assert!(rollback(home.path(), "first", 1).is_err());
        let reverted = rollback(home.path(), "second", 2).unwrap();
        assert_eq!(reverted["state"], "rolled_back");
        assert_eq!(reverted["rolled_back_revision"], 3);
        assert_eq!(rollback(home.path(), "second", 2).unwrap(), reverted);
        assert_eq!(apply(home.path(), &path, &digest).unwrap(), reverted);
        assert_eq!(
            admit(&ctx, "telegram", "test-bot", "telegram:42", "42")
                .await
                .unwrap()
                .agent(),
            "worker"
        );
        assert!(!held.current(&ctx).await);
        let path = home.path().join(STORE);
        let valid: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        for (pointer, invalid) in [
            ("/grants/0/unexpected", serde_json::json!(true)),
            ("/receipts/second/unexpected", serde_json::json!(true)),
            ("/receipts/second/request", serde_json::json!("bad digest")),
            ("/receipts/second/rolled_back", serde_json::json!(2)),
            ("/receipts/second/revision", serde_json::json!(0)),
            ("/receipts/bad key", valid["receipts"]["first"].clone()),
        ] {
            let mut value = valid.clone();
            let (parent, field) = pointer.rsplit_once('/').unwrap();
            value.pointer_mut(parent).unwrap()[field] = invalid;
            std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
            assert!(read_store(home.path()).is_err(), "{pointer}");
        }
        std::fs::write(home.path().join(STORE), "{").unwrap();
        assert!(
            admit(&ctx, "telegram", "test-bot", "telegram:42", "42")
                .await
                .is_none()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn rm246_verified_control_runs_past_two_seconds_once_without_the_receiver() {
        let home = tempfile::tempdir().unwrap();
        let (completed, done) = tokio::sync::oneshot::channel();
        assert_eq!(
            run_verified_callback(
                home.path(),
                "teams",
                "app:tenant",
                "chat",
                "human",
                "event",
                "decision",
                async { CallbackAuthority::Current },
                async {
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                    completed.send(()).unwrap();
                    ControlOutcome::Finished
                }
            )
            .await,
            Ok(())
        );
        assert!(
            run_verified_callback(
                home.path(),
                "teams",
                "",
                "chat",
                "human",
                "event",
                "decision",
                async { CallbackAuthority::Current },
                async {
                    panic!("unverified control reached the executor");
                }
            )
            .await
            .is_err()
        );
        assert_eq!(
            run_verified_callback(
                home.path(),
                "teams",
                "app:tenant",
                "chat",
                "human",
                "event",
                "decision",
                async { CallbackAuthority::Current },
                async {
                    panic!("provider retry executed the control twice");
                }
            )
            .await,
            Ok(())
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(4), done)
                .await
                .unwrap()
                .is_ok()
        );
    }
}
