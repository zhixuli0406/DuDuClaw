//! Runtime-independent model authorization. No dispatch, mutation, or fallback.
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use duduclaw_auth::model_tier_caps::MemberModelCaps;
use duduclaw_auth::model_tier_epoch::AuthorityEpoch;
use duduclaw_core::types::Role;
use sha2::{Digest, Sha256};

use super::{caps, ModelTierConfig, TierConfigUnreadable, TierLevel};

/// Call-site context never changes authorization. Every runtime must pass its
/// final model ID (including any provider qualifier or actual `local:` prefix).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TierSite {
    Primary,
    FallbackHop(u8),
    ModelLayer,
    TeamRole(Role),
    Utility,
    DirectApi,
    TaskSandbox,
    Isolation,
}

/// Closed refusal set shared by dispatch and configuration writers. Details
/// contain validated tier IDs/labels, never database or filesystem errors.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub enum TierRefusal {
    CapsUnreadable,
    AuthorityRecoveryRequired,
    ConfigUnreadable,
    UnknownLevel,
    Exceeded { cap: TierLevel, level: TierLevel },
    ExceededRedacted,
}

impl serde::Serialize for TierRefusal {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let value = match self {
            Self::Exceeded { cap, level } if super::disclosure::may_disclose(cap) =>
                serde_json::json!({"Exceeded": {"cap": cap, "level": level}}),
            Self::Exceeded { .. } | Self::ExceededRedacted => serde_json::json!("ExceededRedacted"),
            Self::CapsUnreadable => serde_json::json!("CapsUnreadable"),
            Self::AuthorityRecoveryRequired => serde_json::json!("AuthorityRecoveryRequired"),
            Self::ConfigUnreadable => serde_json::json!("ConfigUnreadable"),
            Self::UnknownLevel => serde_json::json!("UnknownLevel"),
        };
        serde::Serialize::serialize(&value, serializer)
    }
}

impl TierRefusal {
    pub fn recovery_action(&self) -> Option<&'static str> {
        matches!(self, Self::AuthorityRecoveryRequired).then_some(duduclaw_auth::model_tier_epoch::RESET_ACTION)
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::CapsUnreadable => "model_tier_caps_unreadable",
            Self::AuthorityRecoveryRequired => duduclaw_auth::model_tier_epoch::RECOVERY_CODE,
            Self::ConfigUnreadable => "model_tier_config_unreadable",
            Self::UnknownLevel => "model_tier_unknown_level",
            Self::Exceeded { .. } | Self::ExceededRedacted => "model_tier_exceeded",
        }
    }
}

impl TierRefusal {
    pub fn user_text(&self, language: Option<&str>) -> String {
        if matches!(self, Self::ExceededRedacted)
            || matches!(self, Self::Exceeded { cap, .. } if !super::disclosure::may_disclose(cap)) {
            return match language.unwrap_or("zh-TW") {
                "en" => "This model is not permitted. Choose an allowed model or contact your administrator.",
                "ja" | "ja-JP" => "このモデルは利用できません。利用可能なモデルを選ぶか、管理者に連絡してください。",
                _ => "無法使用這個模型，請改選可用模型，或聯絡管理員。",
            }.into();
        }
        match (language.unwrap_or("zh-TW"), self) {
            ("en", Self::Exceeded { cap, level }) => format!("This AI's model exceeds your permitted tier (limit: {}; model: {}). Choose an allowed model in AI settings or contact your administrator.", cap.label, level.label),
            ("ja" | "ja-JP", Self::Exceeded { cap, level }) => format!("この AI のモデルは利用可能な等級を超えています（上限：{}、モデル：{}）。AI 設定で範囲内のモデルを選ぶか、管理者に連絡してください。", cap.label, level.label),
            (_, Self::Exceeded { cap, level }) => format!("這位 AI 設定的模型超過你可使用的等級（上限：{}，此模型：{}）。請到 AI 設定改選範圍內的模型，或請管理員調整。", cap.label, level.label),
            ("en", _) => "Model tier settings could not be verified. This AI's reply is paused. Please contact your administrator.".into(),
            ("ja" | "ja-JP", _) => "モデル等級の設定を確認できないため、この AI の応答を停止しました。管理者に連絡してください。".into(),
            (_, Self::AuthorityRecoveryRequired) => "模型等級授權狀態需要復原，已暫停回覆。請管理員執行 model_tiers.authority.reset。".into(),
            _ => "模型等級設定無法讀取，已暫停這位 AI 的回覆，請通知管理員。".into(),
        }
    }

    pub(crate) fn into_error(self) -> String {
        crate::entry_gate::background_refusal(&crate::entry_gate::EntryRefusal::ModelTier(self))
    }
}

impl std::fmt::Display for TierRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.user_text(None))
    }
}
impl std::error::Error for TierRefusal {}

fn has_caps(members: &[MemberModelCaps]) -> bool {
    members.iter().any(|caps| caps.user_cap.is_some() || caps.department_cap.is_some())
}

fn strictest(members: &[MemberModelCaps], config: &ModelTierConfig) -> Result<Option<usize>, TierRefusal> {
    let mut best: Option<usize> = None;
    for member in members {
        // P2 validates BOTH references, even if a stricter cap already wins.
        if let Some(id) = member.effective_cap(|id| config.level_index(id)).map_err(|_| TierRefusal::UnknownLevel)? {
            let rank = config.level_index(&id).ok_or(TierRefusal::UnknownLevel)?;
            best = Some(best.map_or(rank, |old| old.min(rank)));
        }
    }
    Ok(best)
}

fn check_level(config: &ModelTierConfig, cap: Option<usize>, model: &str) -> Result<(), TierRefusal> {
    if let Some(cap) = cap {
        let level = config.effective_level(model);
        if level > cap {
            return Err(TierRefusal::Exceeded {
                cap: config.levels()[cap].clone(), level: config.levels()[level].clone(),
            });
        }
    }
    Ok(())
}

/// Pure decision over trusted snapshots; no I/O and no cache. `members` must
/// contain every active, non-Admin Owner's ceilings, as read by `require`.
/// Read errors remain explicit inputs. Uncapped agents do not need tier config.
pub fn evaluate(
    members: Result<&[MemberModelCaps], TierRefusal>,
    model: &str,
    config: Result<&ModelTierConfig, TierConfigUnreadable>,
) -> Result<(), TierRefusal> {
    let members = members?;
    if !has_caps(members) { return Ok(()); }
    let config = config.map_err(|_| TierRefusal::ConfigUnreadable)?;
    check_level(config, strictest(members, config)?, model)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CacheKey {
    generation: AuthorityEpoch,
    modified: SystemTime,
    len: u64,
    hash: [u8; 32],
}

struct CachedCap {
    key: CacheKey,
    members: Vec<MemberModelCaps>,
    config: ModelTierConfig,
    cap: Option<usize>,
}

type CapCache = Mutex<HashMap<(PathBuf, String), CachedCap>>;
static CACHE: OnceLock<CapCache> = OnceLock::new();
const MAX_CACHE_ENTRIES: usize = 1024;

fn cache() -> &'static CapCache { CACHE.get_or_init(|| Mutex::new(HashMap::new())) }

fn read_config(home: &Path, generation: Option<AuthorityEpoch>) -> Result<(String, Option<CacheKey>), TierRefusal> {
    let mut file = std::fs::File::open(home.join("config.toml")).map_err(|_| TierRefusal::ConfigUnreadable)?;
    let before = file.metadata().ok().and_then(|m| Some((m.modified().ok()?, m.len())));
    let mut raw = String::new();
    file.read_to_string(&mut raw).map_err(|_| TierRefusal::ConfigUnreadable)?;
    let after = file.metadata().ok().and_then(|m| Some((m.modified().ok()?, m.len())));
    // Metadata is an optimization only. If it cannot be read or changes during
    // the read, evaluate the actual bytes without consulting/storing a cache.
    let key = generation.zip(before).filter(|(_, before)| Some(*before) == after)
        .map(|(generation, (modified, len))| CacheKey {
            generation, modified, len, hash: Sha256::digest(raw.as_bytes()).into(),
        });
    Ok((raw, key))
}

/// A decision for one exact agent/model/site. 217-P4 dispatch hooks MUST keep
/// this permit and call `revalidate()` immediately before handing that model to
/// the runtime/CLI (after any await, queue, fallback or model substitution).
/// A substituted model requires a new permit. This is a point-in-time check,
/// not a lease covering later asynchronous work or the lifetime of a request.
///
/// Config writes must use config_commit's tier writer. Out-of-band file edits
/// (including seeded models.toml prices) require quiescing dispatch first;
/// they are read on the next require(), but cannot publish this managed epoch.
#[must_use = "call revalidate immediately before runtime/CLI delivery"]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierPermit {
    epoch: Option<AuthorityEpoch>,
    home: PathBuf,
    agent_id: Option<String>,
    model: String,
    site: TierSite,
    parents: Vec<TierPermit>,
}

impl TierPermit {
    pub(crate) fn scope<F: std::future::Future>(self, future: F) -> impl std::future::Future<Output = F::Output> {
        // Only a successful require() with no employee ancestry is host work.
        // A utility label alone never grants a HostCallPermit.
        let host = self.agent_id.is_none() && self.parents.is_empty();
        let check: std::sync::Arc<dyn Fn() -> Result<(), String> + Send + Sync> =
            std::sync::Arc::new(move || self.revalidate().map_err(TierRefusal::into_error));
        let future = Box::pin(future);
        async move {
            if host {
                // SAFETY: require() resolved the identity and all initiating owners.
                let permit = unsafe { duduclaw_core::model_handoff::HostCallPermit::at_trusted_host_boundary(check) };
                permit.scope(future).await
            } else {
                // SAFETY: this closure owns the exact selected TierPermit.
                let permit = unsafe { duduclaw_core::model_handoff::Check::from_tier_permit(check) };
                duduclaw_core::model_handoff::scope(permit, future).await
            }
        }
    }

    pub(crate) fn retain(&mut self, permit: TierPermit) { self.parents.push(permit); }

    pub fn epoch(&self) -> Option<&AuthorityEpoch> { self.epoch.as_ref() }
    pub fn model(&self) -> &str { &self.model }
    pub fn agent_id(&self) -> Option<&str> { self.agent_id.as_deref() }
    pub fn site(&self) -> TierSite { self.site }

    /// Recheck the authority state, including database absence. Creating or
    /// removing a database invalidates an employee's previously issued permit.
    pub fn revalidate(&self) -> Result<(), TierRefusal> {
        for parent in &self.parents { parent.revalidate()?; }
        if self.agent_id.is_some() {
            if caps::epoch(&self.home)? != self.epoch { return Err(TierRefusal::CapsUnreadable); }
        }
        Ok(())
    }
}

/// Read-only entry point. `None` is exclusively for jobs with no agent and
/// never opens either policy store. All other decisions are bracketed by the
/// SAME monotonic epoch, covering tier config, caps and Owner bindings.
/// No retry or sequential partial reread can turn a stale snapshot into a grant.
/// Owner rows are still read on cache hits; only ceiling/config is cached.
pub fn require(home: &Path, agent_id: Option<&str>, model: &str, site: TierSite) -> Result<TierPermit, TierRefusal> {
    let check = |id| {
        #[cfg(test)]
        { require_consistent(home, id, model, site, |_| {}) }
        #[cfg(not(test))]
        { require_consistent(home, id, model, site) }
    };
    let mut permit = check(agent_id)?;
    let mut subjects = super::owner_subjects();
    subjects.extend(crate::autonomous_runtime::model_subjects(home).map_err(|_| TierRefusal::CapsUnreadable)?);
    subjects.sort();
    subjects.dedup();
    for parent in &subjects {
        if Some(parent.as_str()) != agent_id {
            permit.parents.push(check(Some(parent))?);
        }
    }
    Ok(permit)
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadPoint { Owners, Config, Decision, Verified }

fn require_consistent(
    home: &Path,
    agent_id: Option<&str>,
    model: &str,
    site: TierSite,
    #[cfg(test)] mut after_read: impl FnMut(ReadPoint),
) -> Result<TierPermit, TierRefusal> {
    let mut permit = TierPermit { epoch: None, home: home.to_owned(),
        agent_id: agent_id.map(str::to_owned), model: model.to_owned(), site, parents: Vec::new() };
    let Some(agent_id) = agent_id else { return Ok(permit); };
    if !duduclaw_core::is_valid_agent_id(agent_id) { return Err(TierRefusal::CapsUnreadable); }
    let epoch = caps::epoch(home)?;
    permit.epoch = epoch.clone();
    let address = (home.to_path_buf(), agent_id.to_owned());
    let owners = caps::read(home, agent_id)?;
    #[cfg(test)]
    after_read(ReadPoint::Owners);
    let snapshot = if has_caps(&owners.members) {
        let (raw, key) = read_config(home, epoch)?;
        let cached = key.as_ref().and_then(|key| {
            let cache = cache().lock().ok()?;
            let entry = cache.get(&address)?;
            (entry.key == *key && entry.members == owners.members)
                .then(|| (entry.config.clone(), entry.cap))
        });
        let (config, cap) = match cached {
            Some(value) => value,
            None => {
                let config = ModelTierConfig::from_config_text(home, &raw)
                    .map_err(|_| TierRefusal::ConfigUnreadable)?;
                let cap = strictest(&owners.members, &config)?;
                (config, cap)
            }
        };
        #[cfg(test)]
        after_read(ReadPoint::Config);
        Some((key, config, cap))
    } else {
        None
    };
    let result = match &snapshot {
        Some((_, config, cap)) => check_level(config, *cap, model),
        None => Ok(()),
    };
    #[cfg(test)]
    after_read(ReadPoint::Decision);
    permit.revalidate()?;
    #[cfg(test)]
    after_read(ReadPoint::Verified);
    if let Some((Some(key), config, cap)) = snapshot {
        if !config.seeded() {
            if let Ok(mut cache) = cache().lock() {
                if cache.len() >= MAX_CACHE_ENTRIES { cache.clear(); }
                cache.insert(address, CachedCap { key, members: owners.members, config, cap });
            }
        }
    }
    result.map(|()| permit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use duduclaw_auth::model_tier_caps::CapScope;
    use duduclaw_auth::{AccessLevel, UserContext, UserDb};
    use rusqlite::{params, Connection};

    const CONFIG: &str = "[model_tiers]\nlevels=[{id='basic',label='基本'},{id='standard',label='標準'},{id='advanced',label='進階'}]\n[model_tiers.assign]\ncheap='basic'\nmedium='standard'\nexpensive='advanced'\n'other/cheap'='advanced'\n";

    struct Fixture {
        // Close DB connections before removing the directory on Windows.
        db: UserDb,
        home: crate::fs_safe::GatewayTestHome,
    }
    impl Fixture {
        fn new() -> Self {
            let home = crate::fs_safe::gateway_private_test_home();
            let db = UserDb::new(&home.path().join("users.db")).unwrap();
            std::fs::write(home.path().join("config.toml"), CONFIG).unwrap();
            Self { db, home }
        }
        fn path(&self) -> &Path { self.home.path() }
        fn conn(&self) -> Connection { Connection::open(self.path().join("users.db")).unwrap() }
        fn user(&self, id: &str, role: &str) {
            self.conn().execute("INSERT INTO users(id,email,display_name,password_hash,role,status,created_at,updated_at)
                VALUES(?1,?2,?1,'unused-test-hash',?3,'active','now','now')",
                params![id, format!("{id}@test.invalid"), role]).unwrap();
        }
        fn bind(&self, id: &str, agent: &str, access: AccessLevel) {
            self.db.bind_agent(id, agent, access).unwrap();
        }
        fn owner(&self, id: &str, role: &str) {
            self.user(id, role);
            self.bind(id, "agent", AccessLevel::Owner);
        }
        fn cap(&self, scope: CapScope, subject: &str, level: &str) {
            self.db.set_model_tier_cap(&UserContext::admin_fallback(), scope, subject, level, || Ok(())).unwrap();
        }
        fn capped() -> Self {
            let fixture = Self::new();
            fixture.owner("member", "employee");
            fixture.cap(CapScope::User, "member", "basic");
            fixture
        }
        fn check(&self, model: &str) -> Result<(), TierRefusal> {
            require(self.path(), Some("agent"), model, TierSite::Primary).and_then(|p| p.revalidate())
        }
        fn config(&self, raw: &str) { std::fs::write(self.path().join("config.toml"), raw).unwrap(); }
        fn cached_key(&self) -> CacheKey {
            cache().lock().unwrap().get(&(self.path().to_owned(), "agent".into())).unwrap().key.clone()
        }
    }

    fn exceeded(result: Result<(), TierRefusal>, cap_id: &str, level_id: &str) {
        match result {
            Err(TierRefusal::Exceeded { cap, level }) => {
                assert_eq!(cap.id, cap_id);
                assert_eq!(level.id, level_id);
            }
            other => panic!("expected tier refusal, got {other:?}"),
        }
    }

    #[test]
    fn no_agent_passes() {
        let home = tempfile::tempdir().unwrap();
        let missing = home.path().join("absent");
        assert_eq!(require(&missing, None, "unknown", TierSite::Utility).and_then(|p| p.revalidate()), Ok(()));
        assert!(!missing.exists());
    }

    #[test]
    fn company_agent_without_member_owner_passes() {
        let f = Fixture::new();
        f.config("broken [");
        assert_eq!(f.check("unknown"), Ok(()));
        for (id, access) in [("viewer", AccessLevel::Viewer), ("operator", AccessLevel::Operator)] {
            f.user(id, "employee");
            f.bind(id, "agent", access);
            f.cap(CapScope::User, id, "basic");
        }
        assert_eq!(f.check("unknown"), Ok(()));
    }

    #[test]
    fn admin_owner_ignored() {
        let f = Fixture::new();
        f.owner("admin", "admin");
        f.cap(CapScope::User, "admin", "missing");
        f.config("broken [");
        assert_eq!(f.check("unknown"), Ok(()));
        f.config(CONFIG);
        f.owner("member", "employee");
        f.cap(CapScope::User, "member", "standard");
        // An Admin alongside a member never exempts that member's ceiling.
        exceeded(f.check("expensive"), "standard", "advanced");
    }

    #[test]
    fn inactive_owner_ignored() {
        let f = Fixture::new();
        for status in ["suspended", "offboarded"] {
            f.owner(status, "employee");
            f.cap(CapScope::User, status, "missing");
            f.conn().execute("UPDATE users SET status=?1 WHERE id=?1", [status]).unwrap();
        }
        f.config("broken [");
        assert_eq!(f.check("unknown"), Ok(()));
    }

    #[test]
    fn multiple_owners_strictest() {
        let f = Fixture::new();
        for (id, role, cap) in [("a", "employee", Some("standard")),
            ("b", "manager", Some("basic")), ("c", "employee", None)] {
            f.owner(id, role);
            if let Some(cap) = cap { f.cap(CapScope::User, id, cap); }
        }
        assert_eq!(f.check("cheap"), Ok(()));
        exceeded(f.check("medium"), "basic", "standard");
    }

    #[test]
    fn user_and_department_strictest() {
        let f = Fixture::capped();
        f.db.set_department("member", Some("sales")).unwrap();
        for (user, department) in [("standard", "basic"), ("basic", "standard")] {
            f.cap(CapScope::User, "member", user);
            f.cap(CapScope::Department, "sales", department);
            exceeded(f.check("medium"), "basic", "standard");
            assert_eq!(f.check("cheap"), Ok(()));
        }
        f.db.clear_model_tier_cap(&UserContext::admin_fallback(), CapScope::User, "member").unwrap();
        exceeded(f.check("expensive"), "standard", "advanced");
    }

    #[test]
    fn no_caps_skips_tier_config() {
        let f = Fixture::new();
        f.owner("member", "employee");
        f.owner("manager", "manager");
        f.config("broken [");
        assert_eq!(f.check("expensive"), Ok(()));
        std::fs::remove_file(f.path().join("config.toml")).unwrap();
        assert_eq!(f.check("unknown"), Ok(()));
    }

    #[test]
    fn missing_users_db_passes_without_creating_it() {
        let home = tempfile::tempdir().unwrap();
        for config in [None, Some("[model_tiers]\nlevels=[]"), Some("broken [")] {
            if let Some(config) = config { std::fs::write(home.path().join("config.toml"), config).unwrap(); }
            let permit = require(home.path(), Some("agent"), "unknown", TierSite::Primary).unwrap();
            assert!(permit.epoch().is_none());
            permit.revalidate().unwrap();
        }
        assert!(caps::read(home.path(), "agent").unwrap().members.is_empty());
        assert!(!home.path().join("users.db").exists(), "gate must not create a database");
        assert_eq!(require(home.path(), Some("../agent"), "unknown", TierSite::Primary), Err(TierRefusal::CapsUnreadable));
    }

    #[test]
    fn missing_users_db_permit_refuses_database_appearance() {
        for corrupt in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let permit = require(home.path(), Some("agent"), "unknown", TierSite::Primary).unwrap();
            if corrupt { std::fs::write(home.path().join("users.db"), "not a database").unwrap(); }
            else { UserDb::new(&home.path().join("users.db")).unwrap(); }
            assert!(permit.revalidate().is_err());
        }
    }

    #[test]
    fn users_db_unreadable_denies() {
        let home = tempfile::tempdir().unwrap();
        let check = || require(home.path(), Some("agent"), "local:test", TierSite::Primary).and_then(|p| p.revalidate());
        std::fs::write(home.path().join("users.db"), "not a database").unwrap();
        assert!(matches!(check(), Err(TierRefusal::CapsUnreadable | TierRefusal::AuthorityRecoveryRequired)));
    }

    #[test]
    fn existing_users_db_without_owners_still_requires_valid_schema() {
        for table in ["users", "user_agent_bindings", "model_tier_caps", "auth_meta"] {
            let f = Fixture::new();
            f.conn().execute_batch(&format!("DROP TABLE {table}")).unwrap();
            assert!(f.check("unknown").is_err(), "{table}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn dangling_users_db_symlink_is_not_an_absent_database() {
        let home = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(home.path().join("missing.db"), home.path().join("users.db")).unwrap();
        assert_eq!(require(home.path(), Some("agent"), "unknown", TierSite::Primary), Err(TierRefusal::CapsUnreadable));
        assert!(!home.path().join("missing.db").exists());
    }

    #[test]
    fn tier_config_unreadable_denies_when_capped() {
        let f = Fixture::capped();
        for raw in ["[", "[model_tiers]\nlevels=[]\nassign={}", "model_tiers=false"] {
            f.config(raw);
            assert_eq!(f.check("local:test"), Err(TierRefusal::ConfigUnreadable));
        }
        std::fs::remove_file(f.path().join("config.toml")).unwrap();
        assert_eq!(f.check("cheap"), Err(TierRefusal::ConfigUnreadable));
    }

    #[test]
    fn unknown_cap_level_denies() {
        let f = Fixture::capped();
        f.db.set_department("member", Some("sales")).unwrap();
        f.cap(CapScope::Department, "sales", "deleted");
        // Even the known, stricter personal cap cannot hide a dangling one.
        assert_eq!(f.check("cheap"), Err(TierRefusal::UnknownLevel));
        assert_eq!(f.check("local:test"), Err(TierRefusal::UnknownLevel));
        f.db.clear_model_tier_cap(&UserContext::admin_fallback(), CapScope::Department, "sales").unwrap();
        f.owner("z-later-owner", "employee");
        f.cap(CapScope::User, "z-later-owner", "deleted");
        assert_eq!(f.check("cheap"), Err(TierRefusal::UnknownLevel));
    }

    #[test]
    fn cache_invalidates_on_authority_epoch() {
        let f = Fixture::capped();
        f.cap(CapScope::User, "member", "advanced");
        assert_eq!(f.check("expensive"), Ok(()));
        let before = f.cached_key();
        f.cap(CapScope::User, "member", "basic");
        exceeded(f.check("expensive"), "basic", "advanced");
        assert!(f.cached_key().generation.counter > before.generation.counter);
        f.cap(CapScope::User, "member", "advanced");
        assert_eq!(f.check("expensive"), Ok(()));
        f.owner("second", "manager");
        f.cap(CapScope::User, "second", "basic");
        exceeded(f.check("expensive"), "basic", "advanced");
    }

    #[test]
    fn cache_invalidates_on_config_change() {
        let f = Fixture::capped();
        assert_eq!(f.check("cheap"), Ok(()));
        let before = f.cached_key();
        // Same length and mtime: the content hash must invalidate the grant.
        let changed = CONFIG.replace("cheap='basic'", "cheap='advanced'")
            .replace("expensive='advanced'", "expensive='basic'");
        assert_eq!(changed.len(), CONFIG.len());
        f.config(&changed);
        let file = std::fs::File::options().write(true).open(f.path().join("config.toml")).unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(before.modified)).unwrap();
        exceeded(f.check("cheap"), "basic", "advanced");
        let after = f.cached_key();
        assert_eq!((before.modified, before.len, before.generation), (after.modified, after.len, after.generation));
        assert_ne!(before.hash, after.hash);
        // Removing a referenced level also invalidates a populated cache.
        f.config("[model_tiers]\nlevels=[{id='advanced',label='進階'}]\nassign={}");
        assert_eq!(f.check("cheap"), Err(TierRefusal::UnknownLevel));
    }

    fn publish_config(f: &Fixture, text: &str) {
        let conn = f.conn();
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        let fence = duduclaw_auth::model_tier_epoch::begin_config(&conn).unwrap();
        conn.execute_batch("COMMIT; BEGIN IMMEDIATE").unwrap();
        f.config(text);
        duduclaw_auth::model_tier_epoch::finish_config(&conn, fence).unwrap();
        conn.execute_batch("COMMIT").unwrap();
    }

    #[test]
    fn authority_changes_after_each_read_deny_at_delivery() {
        // Includes both old tail windows: after config was checked, and after
        // the last authority check but before the caller hands off the model.
        for point in [ReadPoint::Owners, ReadPoint::Config, ReadPoint::Decision, ReadPoint::Verified] {
            for config_change in [false, true] {
                for warm_cache in [false, true] {
                    let f = Fixture::capped();
                    if !config_change { f.cap(CapScope::User, "member", "standard"); }
                    if warm_cache { assert_eq!(f.check("cheap"), Ok(())); }
                    let mut injections = 0;
                    let result = require_consistent(f.path(), Some("agent"), "cheap", TierSite::Primary, |at| {
                        if at == point {
                            injections += 1;
                            if config_change {
                                publish_config(&f, &CONFIG.replace("cheap='basic'", "cheap='advanced'"));
                            } else {
                                f.cap(CapScope::User, "member", "basic");
                            }
                        }
                    });
                    if point == ReadPoint::Verified {
                        let permit = result.unwrap();
                        assert_eq!(permit.revalidate(), Err(TierRefusal::CapsUnreadable));
                    } else {
                        assert_eq!(result, Err(TierRefusal::CapsUnreadable));
                    }
                    assert_eq!(injections, 1, "no retries with a stale snapshot");
                }
            }
        }
    }

    #[test]
    fn permit_revalidates_uncapped_and_owner_exemptions() {
        for existing_owner in [false, true] {
            let f = Fixture::new();
            f.user("member", "employee");
            if existing_owner {
                f.bind("member", "agent", AccessLevel::Owner);
            } else {
                f.cap(CapScope::User, "member", "basic");
            }
            let permit = require(f.path(), Some("agent"), "expensive", TierSite::Primary).unwrap();
            assert_eq!(permit.revalidate(), Ok(()));
            if existing_owner { f.cap(CapScope::User, "member", "basic"); }
            else { f.bind("member", "agent", AccessLevel::Owner); }
            assert_eq!(permit.revalidate(), Err(TierRefusal::CapsUnreadable));
        }
    }

    #[test]
    fn epoch_read_failure_denies_require_and_permit() {
        for value in [None, Some("-1"), Some("'invalid'"), Some("1.5"), Some("1")] {
            let f = Fixture::capped();
            let permit = require(f.path(), Some("agent"), "cheap", TierSite::Primary).unwrap();
            match value {
                Some(value) => f.conn().execute_batch(&format!(
                    "UPDATE auth_meta SET value={value} WHERE key='model_tier_authority_epoch'")).unwrap(),
                None => { f.conn().execute("DELETE FROM auth_meta WHERE key='model_tier_authority_epoch'", []).unwrap(); }
            }
            assert_eq!(permit.revalidate(), Err(TierRefusal::AuthorityRecoveryRequired));
            assert_eq!(f.check("cheap"), Err(TierRefusal::AuthorityRecoveryRequired));
        }
    }

    #[test]
    fn missing_authority_reinitialized_by_writer_invalidates_old_permits() {
        for missing in ["DELETE FROM auth_meta WHERE key='model_tier_authority_epoch'; DELETE FROM model_tier_authority",
            "DELETE FROM auth_meta; DELETE FROM model_tier_authority"] {
            let f = Fixture::capped();
            let permit = require(f.path(), Some("agent"), "cheap", TierSite::Primary).unwrap();
            let before = permit.epoch().unwrap().clone();
            f.conn().execute_batch(missing).unwrap();
            assert_eq!(permit.revalidate(), Err(TierRefusal::AuthorityRecoveryRequired));
            assert_eq!(f.check("cheap"), Err(TierRefusal::AuthorityRecoveryRequired));
            // A normal Owner writer recovers the authority; reads never do.
            f.bind("member", "agent", AccessLevel::Owner);
            let after = duduclaw_auth::model_tier_epoch::read(&f.conn()).unwrap();
            assert_ne!(after.incarnation, before.incarnation);
            assert_eq!(permit.revalidate(), Err(TierRefusal::CapsUnreadable));
            assert_eq!(f.check("cheap"), Ok(()));
            assert_ne!(f.cached_key().generation.incarnation, before.incarnation);
        }
    }

    #[test]
    fn incarnation_mismatch_denies_revalidate_and_invalidates_cache() {
        let f = Fixture::capped();
        let permit = require(f.path(), Some("agent"), "cheap", TierSite::Primary).unwrap();
        let before = f.cached_key();
        let new_id = if permit.epoch().unwrap().incarnation == "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" {
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
        } else { "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" };
        f.conn().execute("UPDATE model_tier_authority SET incarnation=?1", [new_id]).unwrap();
        assert_eq!(permit.revalidate(), Err(TierRefusal::CapsUnreadable));
        assert_eq!(f.check("cheap"), Ok(()));
        let after = f.cached_key();
        assert_eq!(before.generation.counter, after.generation.counter);
        assert_ne!(before.generation.incarnation, after.generation.incarnation);
    }

    #[test]
    fn seeded_and_no_agent_permits_follow_epoch_contract() {
        let f = Fixture::capped();
        f.config("");
        let permit = require(f.path(), Some("agent"), "local:test", TierSite::Utility).unwrap();
        publish_config(&f, CONFIG);
        assert_eq!(permit.revalidate(), Err(TierRefusal::CapsUnreadable));
        let absent = f.path().join("absent");
        let permit = require(&absent, None, "unknown", TierSite::Utility).unwrap();
        assert_eq!(permit.epoch(), None);
        assert_eq!(permit.revalidate(), Ok(()));
        assert!(!absent.exists());
    }

    #[test]
    fn cached_grants_do_not_mask_store_failures() {
        for table in ["users", "user_agent_bindings", "model_tier_caps"] {
            let f = Fixture::capped();
            assert_eq!(f.check("cheap"), Ok(()));
            f.conn().execute_batch(&format!("PRAGMA foreign_keys=OFF; DROP TABLE {table};")).unwrap();
            assert_eq!(f.check("cheap"), Err(TierRefusal::CapsUnreadable), "{table}");
        }
        let f = Fixture::capped();
        assert_eq!(f.check("cheap"), Ok(()));
        f.config("broken [");
        assert_eq!(f.check("cheap"), Err(TierRefusal::ConfigUnreadable));
    }

    #[test]
    fn cache_checks_each_model_agent_and_home() {
        let f = Fixture::capped();
        assert_eq!(f.check("cheap"), Ok(()));
        let key = f.cached_key();
        assert_eq!(f.check("cheap"), Ok(()));
        assert_eq!(f.cached_key(), key);
        exceeded(f.check("expensive"), "basic", "advanced");
        assert_eq!(require(f.path(), Some("other-agent"), "expensive", TierSite::Primary).and_then(|p| p.revalidate()), Ok(()));
        let other = Fixture::capped();
        other.cap(CapScope::User, "member", "advanced");
        assert_eq!(other.check("expensive"), Ok(()));
        exceeded(f.check("expensive"), "basic", "advanced");
    }

    #[test]
    fn raw_cap_writes_also_bump_authority_epoch() {
        let f = Fixture::capped();
        f.cap(CapScope::User, "member", "advanced");
        assert_eq!(f.check("expensive"), Ok(()));
        let generation = f.cached_key().generation;
        f.conn().execute("UPDATE model_tier_caps SET level_id='basic'", []).unwrap();
        assert!(caps::epoch(f.path()).unwrap().unwrap().counter > generation.counter);
        exceeded(f.check("expensive"), "basic", "advanced");
    }

    #[test]
    fn seeded_config_tracks_price_override_changes() {
        let f = Fixture::capped();
        f.config("");
        let prices = |price| format!("[[models]]\nid='custom'\nprovider='test'\ncontext_window=1\nmax_output_tokens=1\ninput_mc=0\noutput_mc={price}\n");
        std::fs::write(f.path().join("models.toml"), prices(1)).unwrap();
        assert_eq!(f.check("test/custom"), Ok(()));
        std::fs::write(f.path().join("models.toml"), prices(3_000_000)).unwrap();
        exceeded(f.check("test/custom"), "basic", "advanced");
        std::fs::write(f.path().join("models.toml"), "broken [").unwrap();
        assert_eq!(f.check("test/custom"), Err(TierRefusal::ConfigUnreadable));
    }

    #[test]
    fn invalid_owner_identity_denies() {
        for update in ["UPDATE users SET role='unknown'", "UPDATE users SET status='unknown'",
            "PRAGMA foreign_keys=OFF; UPDATE user_agent_bindings SET user_id='missing'",
            "UPDATE user_agent_bindings SET access_level='unknown'"] {
            let f = Fixture::capped();
            assert_eq!(f.check("cheap"), Ok(()));
            f.conn().execute_batch(update).unwrap();
            assert_eq!(f.check("cheap"), Err(TierRefusal::CapsUnreadable), "{update}");
        }
    }

    #[test]
    fn binding_ids_are_exact_and_invalid_agent_ids_deny() {
        let f = Fixture::capped();
        f.bind("member", "員工🐾", AccessLevel::Owner);
        for id in ["agent-extra", "AGENT", "agent_01", &"a".repeat(64)] {
            assert_eq!(require(f.path(), Some(id), "expensive", TierSite::Primary).and_then(|p| p.revalidate()), Ok(()));
        }
        for id in ["", " ", " agent", "agent\n", "../agent", "agent/child", "agent\\child",
            "аgent", "ａｇｅｎｔ", "員工", "員工🐾", &"a".repeat(65)] {
            assert_eq!(require(f.path(), Some(id), "cheap", TierSite::Primary).and_then(|p| p.revalidate()), Err(TierRefusal::CapsUnreadable), "{id:?}");
        }
    }

    #[test]
    fn every_site_uses_same_gate() {
        let f = Fixture::capped();
        let mut sites = vec![TierSite::Primary, TierSite::FallbackHop(0), TierSite::FallbackHop(u8::MAX),
            TierSite::ModelLayer, TierSite::Utility, TierSite::DirectApi, TierSite::TaskSandbox, TierSite::Isolation];
        sites.extend(Role::ALL.iter().copied().map(TierSite::TeamRole));
        for site in sites {
            assert_eq!(require(f.path(), Some("agent"), "cheap", site).and_then(|p| p.revalidate()), Ok(()));
            exceeded(require(f.path(), Some("agent"), "expensive", site).and_then(|p| p.revalidate()), "basic", "advanced");
        }
    }

    #[test]
    fn pure_gate_exhaustive_cap_and_model_matrix() {
        let home = tempfile::tempdir().unwrap();
        let config = ModelTierConfig::from_config_text(home.path(), CONFIG).unwrap();
        let levels = [None, Some("basic"), Some("standard"), Some("advanced")];
        let mut members = Vec::new();
        for user in levels {
            for department in levels {
                members.push(MemberModelCaps { user_cap: user.map(str::to_owned), department_cap: department.map(str::to_owned) });
            }
        }
        for first in &members {
            for second in &members {
                let owners = [first.clone(), second.clone()];
                let cap = [first.user_cap.as_deref(), first.department_cap.as_deref(),
                    second.user_cap.as_deref(), second.department_cap.as_deref()]
                    .into_iter().flatten().map(|id| levels.iter().position(|level| *level == Some(id)).unwrap() - 1).min();
                for (model, rank) in [("cheap", 0), ("medium", 1), ("expensive", 2), ("unknown", 2),
                    ("local:any", 0), ("provider/local:any", 2), ("compat:vendor/cheap", 0),
                    ("compat:other/cheap", 2), ("vendor/cheap", 0)] {
                    let result = evaluate(Ok(&owners), model, Ok(&config));
                    if let Some(cap) = cap.filter(|cap| rank > *cap) {
                        exceeded(result, &config.levels()[cap].id, &config.levels()[rank].id);
                    } else {
                        assert_eq!(result, Ok(()), "{owners:?}: {model}");
                    }
                }
            }
        }
    }

    #[test]
    fn pure_gate_handles_every_supported_tier_count() {
        for count in 1..=6 {
            let levels: Vec<_> = (0..count).map(|i| TierLevel { id: format!("tier-{i}"), label: format!("Tier {i}") }).collect();
            let assign = (0..count).map(|i| (format!("model-{i}"), format!("tier-{i}"))).collect();
            let config = ModelTierConfig::new(levels, assign).unwrap();
            for cap in 0..count {
                let owners = [MemberModelCaps { user_cap: Some(format!("tier-{cap}")), department_cap: None }];
                for rank in 0..count {
                    assert_eq!(evaluate(Ok(&owners), &format!("model-{rank}"), Ok(&config)).is_ok(), rank <= cap);
                }
                assert_eq!(evaluate(Ok(&owners), "unknown", Ok(&config)).is_ok(), cap == count - 1);
                assert_eq!(evaluate(Ok(&owners), "local:unknown", Ok(&config)), Ok(()));
            }
        }
    }

    #[test]
    fn pure_gate_preserves_read_errors_and_uncapped_exemption() {
        assert_eq!(evaluate(Err(TierRefusal::CapsUnreadable), "cheap", Err(TierConfigUnreadable)), Err(TierRefusal::CapsUnreadable));
        assert_eq!(evaluate(Ok(&[]), "unknown", Err(TierConfigUnreadable)), Ok(()));
        let owners = [MemberModelCaps { user_cap: Some("basic".into()), department_cap: None }];
        assert_eq!(evaluate(Ok(&owners), "local:test", Err(TierConfigUnreadable)), Err(TierRefusal::ConfigUnreadable));
    }

    #[test]
    fn refusal_codes_and_messages_are_closed() {
        for (refusal, code) in [(TierRefusal::CapsUnreadable, "model_tier_caps_unreadable"),
            (TierRefusal::ConfigUnreadable, "model_tier_config_unreadable"),
            (TierRefusal::UnknownLevel, "model_tier_unknown_level")] {
            assert_eq!(refusal.code(), code);
            assert_eq!(refusal.to_string(), "模型等級設定無法讀取，已暫停這位 AI 的回覆，請通知管理員。");
        }
        let refusal = TierRefusal::Exceeded { cap: TierLevel { id: "basic".into(), label: "基本".into() },
            level: TierLevel { id: "advanced".into(), label: "進階".into() } };
        assert_eq!(refusal.code(), "model_tier_exceeded");
        assert_eq!(refusal.to_string(), "無法使用這個模型，請改選可用模型，或聯絡管理員。");
    }
}
