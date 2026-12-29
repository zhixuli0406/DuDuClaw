use super::*;
use crate::member_notifications::{self as inbox, Source, Target};
use rusqlite::{Connection, params};
use store::Outcome;

fn config() -> Config {
    Config {
        base: url::Url::parse("https://dashboard.test/team/").unwrap(),
        public_key: "test-public-key".into(),
        signing_key: EncodingKey::from_ec_der(&[]),
        cleanup_key: hmac::Key::new(hmac::HMAC_SHA256, b"synthetic-cleanup-key"),
    }
}

fn identity<'a>(tenant: &'a str, member: &'a str, session: &'a str) -> Identity<'a> {
    Identity { tenant, member, session, epoch: 1, department: Some("sales") }
}

fn record(conn: &Connection, tenant: &str, member: &str, now: i64) -> String {
    inbox::send(
        conn, &Target { tenant, recipient: member, department: Some("sales") }, "admin",
        &uuid::Uuid::new_v4().to_string(),
        &Source { agent: "sales".into(), id: "test-conversation".into(), generation: "first".into() },
        &chrono::DateTime::from_timestamp(now, 0).unwrap().to_rfc3339(),
    ).unwrap().unwrap().id
}

fn keys(device: &str) -> DeviceKeys {
    DeviceKeys {
        endpoint: format!("https://web.push.apple.com/synthetic-{device}"),
        p256dh: vec![4; 65], auth: vec![1; 16],
    }
}

struct Reserved {
    id: String,
    attempt: String,
    proof: CleanupProof,
}

fn reserve(conn: &mut Connection, who: &Identity<'_>, config: &Config) -> Reserved {
    let attempt = uuid::Uuid::new_v4().to_string();
    let (id, proof) = store::reserve(conn, who, config, &attempt).unwrap().unwrap();
    Reserved { id, attempt, proof }
}

fn activate(conn: &Connection, inbox: &Connection, who: &Identity<'_>, config: &Config, device: &Reserved, now: i64) -> bool {
    store::activate(conn, inbox, who, config, &device.id, &device.attempt, &keys(&device.id), now + 1000).unwrap()
}

fn provision(home: &Path) -> Config {
    let root = crate::fs_safe::SafeDir::open_nofollow(home, false).unwrap();
    let dir = root.private_child_dir("web-push", true).unwrap().unwrap();
    let group = openssl::ec::EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).unwrap();
    let key = PKey::from_ec_key(openssl::ec::EcKey::generate(&group).unwrap()).unwrap();
    #[cfg(not(windows))]
    assert!(dir.create_file_new(VAPID_FILE, &key.private_key_to_pem_pkcs8().unwrap()).unwrap());
    #[cfg(windows)]
    dir.create_protected_file_new(VAPID_FILE, &key.private_key_to_pem_pkcs8().unwrap()).unwrap();
    std::fs::write(home.join("config.toml"), "[dashboard]\npublic_url = \"https://dashboard.test/team/\"\n").unwrap();
    Config::load(home).unwrap()
}

#[test]
fn web_push_requires_opt_in_and_keeps_member_tenant_and_device_separate() {
    assert!(serde_json::from_value::<Request>(json!({
        "action":"reserve", "attempt": uuid::Uuid::new_v4(), "proof":"caller-chosen",
    })).is_err());
    let now = chrono::Utc::now().timestamp();
    let mut db = Connection::open_in_memory().unwrap();
    let members = Connection::open_in_memory().unwrap();
    store::schema(&db).unwrap();
    inbox::migrate(&members).unwrap();
    let config = config();
    record(&members, "local", "member", now);
    let who = identity("local", "member", "login");
    let phone = reserve(&mut db, &who, &config);
    let wrong = identity("local", "other", "login");
    let foreign = identity("foreign", "member", "login");
    let another_login = identity("local", "member", "replacement-login");
    for bad in [&wrong, &foreign, &another_login] {
        assert!(!activate(&db, &members, bad, &config, &phone, now));
        // An independently authorized identity can use its own namespace,
        // but neither the original device nor its cleanup capability is shared.
        let (other_id, other_proof) =
            store::reserve(&mut db, bad, &config, &phone.attempt).unwrap().unwrap();
        assert_ne!(other_id, phone.id);
        assert_ne!(other_proof.encode(), phone.proof.encode());
        let (retry_id, retry_proof) =
            store::reserve(&mut db, bad, &config, &phone.attempt).unwrap().unwrap();
        assert_eq!(retry_id, other_id);
        assert_eq!(retry_proof.encode(), other_proof.encode());
        assert!(!store::active(&db, bad, &config, &phone.id).unwrap());
    }
    store::scan(&mut db, &members, "local", &config, now).unwrap();
    assert!(store::next_batch(&db, "local", now).unwrap().is_empty());
    let tablet = reserve(&mut db, &who, &config);
    assert!(phone.proof.encode() != tablet.proof.encode());
    assert!(CleanupProof::parse(&phone.proof.encode()).is_some());
    assert!(CleanupProof::parse("correct-proof").is_none());
    let reserved: (Option<String>, i64) = db.query_row(
        "SELECT endpoint,length(proof_hash) FROM web_push_devices WHERE id=?1",
        [&phone.id], |r| Ok((r.get(0)?, r.get(1)?)),
    ).unwrap();
    assert_eq!(reserved, (None, 32));
    let id = record(&members, "local", "member", now);
    assert!(!store::activate(&db, &members, &who, &config, &phone.id, &tablet.attempt, &keys(&phone.id), now + 1000).unwrap());
    assert!(activate(&db, &members, &who, &config, &phone, now));
    assert!(!store::activate(&db, &members, &who, &config, &phone.id, &phone.attempt, &keys("replacement"), now + 1000).unwrap());
    assert!(store::reserve(&mut db, &who, &config, &phone.attempt).unwrap().is_none());
    store::scan(&mut db, &members, "local", &config, now).unwrap();
    assert!(store::next_batch(&db, "local", now).unwrap().is_empty(), "no pre-consent backfill: {id}");
    assert!(activate(&db, &members, &who, &config, &tablet, now));
    assert!(store::active(&db, &who, &config, &phone.id).unwrap());
    assert!(!store::active(&db, &another_login, &config, &phone.id).unwrap());

    let id = record(&members, "local", "member", now);
    record(&members, "local", "other", now);
    record(&members, "foreign", "member", now);
    let read = record(&members, "local", "member", now);
    members.execute("UPDATE member_notifications SET first_read_at=written_at WHERE id=?1", [&read]).unwrap();
    let canceled = record(&members, "local", "member", now);
    inbox::cancel(&members, "local", "admin", &canceled, "synthetic-receipt").unwrap();
    store::scan(&mut db, &members, "foreign", &config, now).unwrap();
    store::scan(&mut db, &members, "local", &config, now).unwrap();
    let jobs = store::next_batch(&db, "local", now).unwrap();
    assert_eq!(jobs.len(), 2);
    assert!(jobs.iter().all(|job| job.id == id));
    assert!(store::next_batch(&db, "foreign", now).unwrap().is_empty());
    let tablet_job = jobs.iter().find(|job| job.device == tablet.id).unwrap();
    db.execute("UPDATE web_push_devices SET epoch=epoch+1 WHERE id=?1", [&tablet.id]).unwrap();
    assert!(!store::claim(&mut db, "local", tablet_job, &config, now).unwrap());

    store::revoke(&db, "foreign", config.base.as_str(), &phone.id, &phone.proof).unwrap();
    store::revoke(&db, "local", "https://dashboard.test/team2/", &phone.id, &phone.proof).unwrap();
    store::revoke(&db, "local", config.base.as_str(), &phone.id, &tablet.proof).unwrap();
    assert!(store::active(&db, &who, &config, &phone.id).unwrap());
    for _ in 0..2 {
        store::revoke(&db, "local", config.base.as_str(), &phone.id, &phone.proof).unwrap();
    }
    let phone_job = jobs.iter().find(|job| job.device == phone.id).unwrap();
    assert!(!store::claim(&mut db, "local", phone_job, &config, now).unwrap());
    assert!(!activate(&db, &members, &who, &config, &phone, now));
    let cleared: bool = db.query_row(
        "SELECT endpoint IS NULL AND p256dh IS NULL AND auth IS NULL FROM web_push_devices WHERE id=?1",
        [&phone.id], |r| r.get(0),
    ).unwrap();
    assert!(cleared);
    let jobs = store::next_batch(&db, "local", now).unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].device, tablet.id);
}

#[test]
fn web_push_reopens_outbox_and_retries_uncertain_attempt_with_same_receipt() {
    let now = chrono::Utc::now().timestamp();
    let home = crate::fs_safe::gateway_test_home();
    let config = provision(home.path());
    let mut conn = store::open(home.path()).unwrap();
    let members = Connection::open_in_memory().unwrap();
    inbox::migrate(&members).unwrap();
    let who = identity("local", "member", "login");
    let phone = reserve(&mut conn, &who, &config);
    assert!(activate(&conn, &members, &who, &config, &phone, now));
    let id = record(&members, "local", "member", now);
    store::scan(&mut conn, &members, "local", &config, now).unwrap();
    let first = store::next_batch(&conn, "local", now).unwrap().pop().unwrap();
    assert!(store::claim(&mut conn, "local", &first, &config, now).unwrap());
    assert!(!store::claim(&mut conn, "local", &first, &config, now).unwrap());
    // Synthetic provider accepted the request, then the process died before
    // the receipt write. The second transport attempt must keep the same key.
    let mut provider_receipts = vec![(first.id, first.device)];
    drop(conn);

    let mut conn = store::open(home.path()).unwrap();
    store::recover(&conn, "local", now + 30).unwrap();
    store::scan(&mut conn, &members, "local", &config, now + 30).unwrap();
    let retried = store::next_batch(&conn, "local", now + 30).unwrap().pop().unwrap();
    assert_eq!((retried.id.as_str(), retried.device.as_str(), retried.attempts), (id.as_str(), phone.id.as_str(), 1));
    let last: String = conn.query_row("SELECT last_result FROM web_push_receipts WHERE notification=?1", [&id], |r| r.get(0)).unwrap();
    assert_eq!(last, "unknown");
    assert!(store::claim(&mut conn, "local", &retried, &config, now + 30).unwrap());
    // Claim won. A provider result for this in-flight attempt can still be
    // recorded, but future attempts must respect the committed revocation.
    let revoker = store::open(home.path()).unwrap();
    store::revoke(&revoker, "local", config.base.as_str(), &phone.id, &phone.proof).unwrap();
    provider_receipts.push((retried.id.clone(), retried.device.clone()));
    assert_eq!(provider_receipts[0], provider_receipts[1]);
    store::complete(&mut conn, "local", &retried, chrono::DateTime::from_timestamp(now + 31, 0).unwrap(), Outcome::Accepted).unwrap();
    // A replay from the start of the same cursor cannot replace the receipt.
    conn.execute("UPDATE web_push_cursor SET sequence=0 WHERE tenant='local'", []).unwrap();
    store::scan(&mut conn, &members, "local", &config, now + 31).unwrap();
    assert!(store::next_batch(&conn, "local", now + 31).unwrap().is_empty());
    let receipt: (i64, String) = conn.query_row(
        "SELECT attempts,state FROM web_push_receipts WHERE tenant=?1 AND notification=?2 AND device=?3",
        params!["local", id, phone.id], |row| Ok((row.get(0)?, row.get(1)?)),
    ).unwrap();
    assert_eq!(receipt, (2, "accepted".into()));
}

#[test]
fn web_push_reserve_retries_same_capability_without_using_extra_capacity() {
    let home = crate::fs_safe::gateway_test_home();
    let config = provision(home.path());
    let mut left = store::open(home.path()).unwrap();
    let mut right = store::open(home.path()).unwrap();
    for conn in [&left, &right] {
        conn.busy_timeout(Duration::from_secs(1)).unwrap();
    }
    let who = identity("local", "member", "login");
    let attempt = uuid::Uuid::new_v4().to_string();
    let start = std::sync::Barrier::new(2);
    let (first, second) = std::thread::scope(|scope| {
        let first = scope.spawn(|| {
            start.wait();
            store::reserve(&mut left, &who, &config, &attempt).unwrap().unwrap()
        });
        let second = scope.spawn(|| {
            start.wait();
            store::reserve(&mut right, &who, &config, &attempt).unwrap().unwrap()
        });
        (first.join().unwrap(), second.join().unwrap())
    });
    assert_eq!(first.0, second.0);
    assert!(first.1.encode() == second.1.encode());
    drop((left, right));

    let mut db = store::open(home.path()).unwrap();
    let same = store::reserve(&mut db, &who, &Config::load(home.path()).unwrap(), &attempt).unwrap().unwrap();
    assert_eq!(same.0, first.0);
    assert!(same.1.encode() == first.1.encode());
    for _ in 1..10 {
        reserve(&mut db, &who, &config);
    }
    let extra = uuid::Uuid::new_v4().to_string();
    assert!(store::reserve(&mut db, &who, &config, &extra).unwrap().is_none());
    assert_eq!(store::reserve(&mut db, &who, &config, &attempt).unwrap().unwrap().0, same.0);
    db.execute("UPDATE web_push_devices SET expires=unixepoch() WHERE id=?1", [&same.0]).unwrap();
    assert!(store::reserve(&mut db, &who, &config, &attempt).unwrap().is_none());
    assert!(store::reserve(&mut db, &who, &config, &extra).unwrap().is_some());
}

#[test]
fn web_push_reserve_namespaces_attempts_and_preserves_legacy_bindings() {
    let mut db = Connection::open_in_memory().unwrap();
    store::schema(&db).unwrap();
    let inbox = Connection::open_in_memory().unwrap();
    inbox::migrate(&inbox).unwrap();
    let settings = config();
    let who = identity("local", "member", "login");
    let original = reserve(&mut db, &who, &settings);
    db.execute("UPDATE web_push_attempts SET attempt=?1 WHERE device=?2",
        params![original.attempt, original.id]).unwrap();
    let now = chrono::Utc::now().timestamp();
    let (id, proof) = store::reserve(&mut db, &who, &settings, &original.attempt).unwrap().unwrap();
    assert_eq!(id, original.id);
    assert!(proof.encode() == original.proof.encode());

    let mut different_base = config();
    different_base.base = url::Url::parse("https://dashboard.test/other/").unwrap();
    let mut different_vapid = config();
    different_vapid.public_key = "different-public-key".into();
    for (other, config) in [
        (identity("other-tenant", "member", "login"), &settings),
        (identity("local", "other-member", "login"), &settings),
        (identity("local", "member", "other-login"), &settings),
        (Identity { epoch: who.epoch + 1, ..identity("local", "member", "login") }, &settings),
        (Identity { department: None, ..identity("local", "member", "login") }, &settings),
        (identity("local", "member", "login"), &different_base),
        (identity("local", "member", "login"), &different_vapid),
    ] {
        let (id, proof) = store::reserve(&mut db, &other, config, &original.attempt).unwrap().unwrap();
        assert_ne!(id, original.id);
        assert!(proof.encode() != original.proof.encode());
        let (recovered, same_proof) = store::reserve(&mut db, &other, config, &original.attempt).unwrap().unwrap();
        assert_eq!(recovered, id);
        assert!(same_proof.encode() == proof.encode());
        assert!(!activate(&db, &inbox, &other, config, &original, now));
        let other_device = Reserved { id, attempt: original.attempt.clone(), proof };
        assert!(activate(&db, &inbox, &other, config, &other_device, now));
        store::revoke(&db, other.tenant, config.base.as_str(), &other_device.id, &original.proof).unwrap();
        assert!(store::active(&db, &other, config, &other_device.id).unwrap());
    }
    assert!(activate(&db, &inbox, &who, &settings, &original, now));
}

#[test]
fn web_push_retirement_fences_late_reserve_activate_and_claim_after_reopen() {
    let home = crate::fs_safe::gateway_test_home();
    let config = provision(home.path());
    let inbox = Connection::open_in_memory().unwrap();
    inbox::migrate(&inbox).unwrap();
    let mut db = store::open(home.path()).unwrap();
    let old = identity("local", "member", "old-login");
    let other = identity("local", "member", "new-login");
    let old_phone = reserve(&mut db, &old, &config);
    let pending = reserve(&mut db, &old, &config);
    let new_phone = reserve(&mut db, &other, &config);
    let now = chrono::Utc::now().timestamp();
    assert!(activate(&db, &inbox, &old, &config, &old_phone, now));
    assert!(activate(&db, &inbox, &other, &config, &new_phone, now));
    let item = record(&inbox, old.tenant, old.member, now);
    store::scan(&mut db, &inbox, old.tenant, &config, now).unwrap();
    let work = store::next_batch(&db, old.tenant, now).unwrap();
    let job = work.iter().find(|job| job.id == item && job.device == old_phone.id).unwrap();
    assert!(store::claim(&mut db, old.tenant, job, &config, now).unwrap());

    assert!(!store::revoke(&db, old.tenant, config.base.as_str(), &old_phone.id, &new_phone.proof).unwrap());
    store::retire(&mut db, &old, config.base.as_str()).unwrap();
    // This result can still arrive for the pre-retirement network attempt.
    store::complete(&mut db, old.tenant, job, chrono::DateTime::from_timestamp(now, 0).unwrap(), store::Outcome::Accepted).unwrap();
    drop(db);

    let mut db = store::open(home.path()).unwrap();
    store::retire(&mut db, &old, config.base.as_str()).unwrap();
    assert!(store::reserve(&mut db, &old, &config, &uuid::Uuid::new_v4().to_string()).unwrap().is_none());
    assert!(store::reserve(&mut db, &old, &config, &pending.attempt).unwrap().is_none());
    assert!(!activate(&db, &inbox, &old, &config, &pending, now));
    assert!(!store::claim(&mut db, old.tenant, job, &config, now).unwrap());
    assert!(store::delivery_device(&db, old.tenant, config.base.as_str(), &config.public_key, &old_phone.id, &old_phone.proof).unwrap().is_none());
    assert!(store::revoke(&db, old.tenant, config.base.as_str(), &old_phone.id, &old_phone.proof).unwrap());
    assert!(store::revoke(&db, old.tenant, config.base.as_str(), &old_phone.id, &old_phone.proof).unwrap());
    assert!(store::retired_device(&db, old.tenant, config.base.as_str(), &old_phone.id, &old_phone.proof).unwrap());
    assert!(!store::retired_device(&db, old.tenant, config.base.as_str(), &old_phone.id, &new_phone.proof).unwrap());
    assert!(store::active(&db, &other, &config, &new_phone.id).unwrap());
    assert!(store::delivery_device(&db, other.tenant, config.base.as_str(), &config.public_key, &new_phone.id, &new_phone.proof).unwrap().is_some());
    let next_epoch = Identity { epoch: old.epoch + 1, ..identity("local", "member", "old-login") };
    assert!(store::reserve(&mut db, &next_epoch, &config, &pending.attempt).unwrap().is_some());
}

#[cfg(unix)]
#[test]
fn web_push_private_store_rejects_readable_db_sidecars_and_vapid_file() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    let home = crate::fs_safe::gateway_test_home();
    provision(home.path());
    let dir = home.path().join("web-push");
    let db = dir.join("web-push.db");
    let key = dir.join(VAPID_FILE);
    let conn = store::open(home.path()).unwrap();
    assert_eq!(std::fs::metadata(&db).unwrap().mode() & 0o777, 0o600);
    let secure_delete: i64 = conn.pragma_query_value(None, "secure_delete", |r| r.get(0)).unwrap();
    assert_eq!(secure_delete, 1);
    drop(conn);
    let mode = |path: &Path, bits| std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap();
    mode(&db, 0o640);
    assert!(store::open(home.path()).is_err());
    for special in [0o1600, 0o2600, 0o4600] {
        mode(&db, special);
        assert!(store::open(home.path()).is_err(), "db special bits {special:o} must be refused");
    }
    mode(&db, 0o600);
    mode(&dir, 0o1700);
    assert!(store::open(home.path()).is_err());
    assert!(Config::load(home.path()).is_err());
    mode(&dir, 0o700);
    for suffix in ["-journal", "-wal", "-shm"] {
        let sidecar = dir.join(format!("web-push.db{suffix}"));
        std::fs::File::create(&sidecar).unwrap();
        mode(&sidecar, 0o644);
        assert!(store::open(home.path()).is_err());
        std::fs::remove_file(&sidecar).unwrap();
        symlink(&key, &sidecar).unwrap();
        assert!(store::open(home.path()).is_err());
        std::fs::remove_file(&sidecar).unwrap();
    }
    mode(&key, 0o640);
    assert!(Config::load(home.path()).is_err());
    for special in [0o1600, 0o2600, 0o4600] {
        mode(&key, special);
        assert!(Config::load(home.path()).is_err(), "key special bits {special:o} must be refused");
    }
    mode(&key, 0o600);
    let linked = dir.join("key-link");
    std::fs::hard_link(&key, &linked).unwrap();
    assert!(Config::load(home.path()).is_err());
    std::fs::remove_file(&linked).unwrap();
    let conn = store::open(home.path()).unwrap();
    conn.pragma_update(None, "journal_mode", "WAL").unwrap();
    drop(conn);
    assert!(store::open(home.path()).is_err());
}

#[test]
fn web_push_accepts_only_exact_configured_https_origin() {
    let config = config();
    let mut headers = HeaderMap::new();
    headers.insert(header::ORIGIN, HeaderValue::from_static("https://dashboard.test"));
    headers.insert("x-duduclaw-csrf", HeaderValue::from_static("1"));
    assert!(exact_origin(&headers, &config.base));
    for other in [
        "https://dashboard.test.foreign.test", "https://dashboard.test:8443",
        "http://dashboard.test", "null",
    ] {
        headers.insert(header::ORIGIN, HeaderValue::from_static(other));
        assert!(!exact_origin(&headers, &config.base));
    }
}

#[test]
fn web_push_vapid_token_survives_restart_and_is_scoped_to_audience() {
    let home = crate::fs_safe::gateway_test_home();
    let config = provision(home.path());
    let now = chrono::Utc::now().timestamp();
    let mut job = store::Job {
        id: uuid::Uuid::new_v4().to_string(), device: uuid::Uuid::new_v4().to_string(),
        member: "member".into(), session: "login".into(), epoch: 1, department: None,
        expires: now + 900, attempts: 0, keys: keys("valid-test-generation"),
    };
    let first = {
        let mut outbox = store::open(home.path()).unwrap();
        transport::authorization(&mut outbox, &config, &job, now).unwrap()
    };
    let mut outbox = store::open(home.path()).unwrap();
    let reused = transport::authorization(&mut outbox, &config, &job, now + 3600).unwrap();
    // Compare without emitting credential values in a failing assertion.
    assert!(first.is_sensitive() && reused.is_sensitive() && first == reused);
    let renewed = transport::authorization(&mut outbox, &config, &job, now + 5400).unwrap();
    assert!(renewed != first);
    job.keys.endpoint = "https://fcm.googleapis.com/fcm/send/synthetic-token-generation".into();
    let different_audience = transport::authorization(&mut outbox, &config, &job, now + 5400).unwrap();
    assert!(different_audience != renewed);
}

#[test]
fn web_push_vapid_cache_prunes_expired_and_other_signing_authority() {
    let mut db = Connection::open_in_memory().unwrap();
    store::schema(&db).unwrap();
    let mut config = config();
    let authority = "https://dashboard.test";
    let next_subject = "https://new-dashboard.test";
    let now = 1_750_000_000;
    let a = "https://web.push.apple.com";
    let b = "https://fcm.googleapis.com";
    let first = store::vapid(&mut db, a, &config, authority, now, |_| Ok("a-first".into())).unwrap();
    let reuse = store::vapid(&mut db, a, &config, authority, now + 5399, |_| panic!("premature refresh")).unwrap();
    assert_eq!(first, reuse);
    let other = store::vapid(&mut db, b, &config, authority, now, |_| Ok("b-first".into())).unwrap();
    assert_ne!(first, other);
    let next = store::vapid(&mut db, a, &config, authority, now + 5400, |_| Ok("a-refreshed".into())).unwrap();
    assert_ne!(next, first);

    let count = |conn: &Connection| conn.query_row("SELECT count(*) FROM web_push_vapid", [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(count(&db), 2);
    config.public_key = "rotated-key".into();
    assert_eq!(store::vapid(&mut db, a, &config, authority, now + 5500, |_| Ok("new-key".into())).unwrap(), "new-key");
    assert_eq!(count(&db), 1);
    store::vapid(&mut db, b, &config, authority, now + 5500, |_| Ok("b-new-key".into())).unwrap();
    assert_eq!(store::vapid(&mut db, a, &config, next_subject, now + 5600, |_| Ok("new-subject".into())).unwrap(), "new-subject");
    assert_eq!(count(&db), 1);
    assert_eq!(store::vapid(&mut db, a, &config, next_subject, now + 12800, |expires| {
        assert_eq!(expires, now + 20000);
        Ok("after-expiry".into())
    }).unwrap(), "after-expiry");
    assert_eq!(count(&db), 1);
}

#[test]
fn web_push_config_fence_refuses_writer_contention_and_published_change() {
    let home = crate::fs_safe::gateway_test_home();
    let home = home.path();
    let config = provision(home);
    let path = home.join("config.toml");
    let reader = config.lock_current(home).unwrap();
    assert!(duduclaw_core::fs_lock::lock_exclusive_within(&path, Duration::ZERO).is_err());
    drop(reader);
    duduclaw_core::with_file_lock(&path, || {
        assert!(config.lock_current(home).is_err());
        std::fs::write(&path, "[dashboard]\npublic_url = \"https://dashboard.test/new-team/\"\n")
    }).unwrap();
    assert!(config.lock_current(home).is_err());
    assert!(Config::load(home).unwrap().lock_current(home).is_ok());
}

#[tokio::test]
async fn web_push_fences_dns_and_send_using_live_inbox_and_device() {
    use crate::{session::SessionManager, session_origin::SessionOrigin};
    use duduclaw_auth::{AccessLevel, UserRole};
    use std::{cell::Cell, collections::HashMap};
    use tokio::sync::{RwLock, oneshot};

    let home = crate::fs_safe::gateway_test_home();
    let home = home.path();
    let config = provision(home);
    crate::team_edition::record(home, duduclaw_core::EditionProfile::Enterprise);
    let users = Arc::new(UserDb::new(&home.join("users.db")).unwrap());
    let member = users.create_user("push-test@test.invalid", "Test", "synthetic-password", UserRole::Employee).unwrap();
    users.bind_agent(&member.id, "sales", AccessLevel::Operator).unwrap();
    let agents = home.join("agents");
    crate::trigger_route::tests::write_agent(&agents, "sales", "Sales", "@sales", "specialist", "");
    let mut registry = duduclaw_agent::AgentRegistry::new(agents);
    registry.scan().await.unwrap();
    let sessions = Arc::new(SessionManager::new(&home.join("sessions.db")).unwrap());
    let (events, _) = tokio::sync::broadcast::channel(16);
    let rc = ReplyContext::new(Arc::new(RwLock::new(registry)), home.into(), sessions.clone(),
        Arc::new(RwLock::new(HashMap::new())), events);
    let source_id = format!("webchat:webchat:{}:push#agent:sales", crate::webchat::webchat_owner_tag(&member.id));
    sessions.get_or_create_with_origin(&source_id, "sales", &SessionOrigin::webchat_user(&member.id)).await.unwrap();
    let tenant = users.isolation_tenant_id().unwrap();
    let session = uuid::Uuid::new_v4().to_string();
    let who = Identity { tenant: &tenant, member: &member.id, session: &session, epoch: member.credential_epoch, department: None };
    let target = Target { tenant: &tenant, recipient: &member.id, department: None };
    let now = chrono::Utc::now().timestamp();
    let mut outbox = store::open(home).unwrap();
    let device = reserve(&mut outbox, &who, &config);
    {
        let inbox = sessions.acquire().await;
        assert!(activate(&outbox, &inbox, &who, &config, &device, now));
        let generation = inbox.query_row("SELECT created_at FROM sessions WHERE id=?1", [&source_id], |r| r.get(0)).unwrap();
        let source = Source { agent: "sales".into(), id: source_id, generation };
        for stamp in 0..4 {
            let written = chrono::DateTime::from_timestamp(now - stamp, 0).unwrap().to_rfc3339();
            inbox::send(&inbox, &target, "admin", &uuid::Uuid::new_v4().to_string(), &source, &written).unwrap().unwrap();
        }
        store::scan(&mut outbox, &inbox, &tenant, &config, now).unwrap();
    }
    let jobs = store::next_batch(&outbox, &tenant, now).unwrap();
    let [baseline, read, withdrawn, revoked] = jobs.as_slice() else { panic!("expected four jobs"); };
    let dns = Cell::new(0);
    let sent = Cell::new(0);
    let resolver = |_| {
        dns.set(dns.get() + 1);
        std::future::ready(Ok(()))
    };
    let transport = |_| {
        sent.set(sent.get() + 1);
        std::future::ready(Outcome::Accepted)
    };
    process_job(&rc, &users, &mut outbox, &tenant, &config, baseline, resolver, transport).await.unwrap();
    assert_eq!((dns.get(), sent.get()), (1, 1));

    sessions.acquire().await.execute(
        "UPDATE member_notifications SET first_read_at=written_at WHERE id=?1", [&read.id],
    ).unwrap();
    process_job(&rc, &users, &mut outbox, &tenant, &config, read, resolver, transport).await.unwrap();
    assert_eq!((dns.get(), sent.get()), (1, 1), "reading before admission stops DNS");

    process_job(&rc, &users, &mut outbox, &tenant, &config, withdrawn, |_| async {
        dns.set(dns.get() + 1);
        let inbox = sessions.acquire().await;
        assert!(inbox::cancel(&inbox, &tenant, "admin", &withdrawn.id, "test-cancellation").unwrap().is_some());
        Ok(())
    }, transport).await.unwrap();
    assert_eq!((dns.get(), sent.get()), (2, 1), "withdrawal during preparation stops transport");

    let (ready, reached) = oneshot::channel();
    let (release, resumed) = oneshot::channel();
    let send = process_job(&rc, &users, &mut outbox, &tenant, &config, revoked,
        |_| async {
            dns.set(dns.get() + 1);
            ready.send(()).unwrap();
            resumed.await.unwrap();
            Ok(())
        }, transport);
    let revoke = async {
        reached.await.unwrap();
        let other = store::open(home).unwrap();
        store::revoke(&other, &tenant, config.base.as_str(), &device.id, &device.proof).unwrap();
        release.send(()).unwrap();
    };
    let (result, ()) = tokio::join!(send, revoke);
    result.unwrap();
    assert_eq!((dns.get(), sent.get()), (3, 1), "revocation during preparation stops transport");
}

#[test]
fn web_push_delivery_failure_only_for_confirmed_committed_current_device() {
    use crate::autopilot_store::delivery_failures::{self, WEB_PUSH};

    let home = crate::fs_safe::gateway_test_home();
    let config = provision(home.path());
    let mut conn = store::open(home.path()).unwrap();
    let members = Connection::open_in_memory().unwrap();
    inbox::migrate(&members).unwrap();
    let now = chrono::Utc::now().timestamp();
    let who = identity("local", "member", "login");
    let phone = reserve(&mut conn, &who, &config);
    assert!(activate(&conn, &members, &who, &config, &phone, now));
    let instant = |time| chrono::DateTime::from_timestamp(time, 0).unwrap();

    for (delta, outcome) in [
        (0, Outcome::Accepted),
        (1, Outcome::Rejected),
        (2, Outcome::Retry(60)),
        (3, Outcome::Expired),
        (4, Outcome::Unknown),
        (5, Outcome::ConfirmedRejection),
    ] {
        let at = now + delta;
        let id = record(&members, "local", "member", at);
        store::scan(&mut conn, &members, "local", &config, at).unwrap();
        let job = store::next_batch(&conn, "local", at).unwrap().into_iter().find(|job| job.id == id).unwrap();
        assert!(store::claim(&mut conn, "local", &job, &config, at).unwrap());
        store::complete(&mut conn, "local", &job, instant(at), outcome).unwrap();
        store::complete(&mut conn, "local", &job, instant(at), outcome).unwrap();
        assert_eq!(delivery_failures::pending(&conn, WEB_PUSH).unwrap().len(),
            usize::from(outcome == Outcome::ConfirmedRejection));
    }

    let retried = store::next_batch(&conn, "local", now + 30).unwrap().pop().unwrap();
    assert!(store::claim(&mut conn, "local", &retried, &config, now + 30).unwrap());
    store::complete(&mut conn, "local", &retried, instant(now + 30), Outcome::ConfirmedRejection).unwrap();
    drop(conn);

    let conn = store::open(home.path()).unwrap();
    let events = delivery_failures::pending(&conn, WEB_PUSH).unwrap();
    assert_eq!(events.len(), 1, "later refusal cannot erase prior delivery uncertainty");
    let (notification, device) = delivery_failures::receipt(&conn, WEB_PUSH, &events[0].id).unwrap().unwrap();
    assert_ne!(notification, retried.id);
    assert_eq!(device, phone.id);
    assert!(store::failed_device(&conn, "local", &notification, &device, &config, now + 31).unwrap().is_some());
    assert!(store::failed_device(&conn, "foreign", &notification, &device, &config, now + 31).unwrap().is_none());
    delivery_failures::ack(&conn, &events[0]).unwrap();
    assert!(delivery_failures::pending(&conn, WEB_PUSH).unwrap().is_empty());
    assert!(delivery_failures::receipt(&conn, WEB_PUSH, &events[0].id).unwrap().is_some());
    store::revoke(&conn, "local", config.base.as_str(), &phone.id, &phone.proof).unwrap();
    assert!(store::failed_device(&conn, "local", &notification, &device, &config, now + 31).unwrap().is_none());
}

#[test]
fn web_push_delivery_failure_does_not_promote_revoked_expired_or_recovered_attempts() {
    use crate::autopilot_store::delivery_failures::{self, WEB_PUSH};

    for (case, state) in [
        ("revoked", "failed"),
        ("expired", "expired"),
        ("gone", "canceled"),
        ("recovered", "unknown"),
    ] {
        let home = crate::fs_safe::gateway_test_home();
        let config = provision(home.path());
        let mut conn = store::open(home.path()).unwrap();
        let members = Connection::open_in_memory().unwrap();
        inbox::migrate(&members).unwrap();
        let now = chrono::Utc::now().timestamp();
        let who = identity("local", "member", "login");
        let phone = reserve(&mut conn, &who, &config);
        assert!(activate(&conn, &members, &who, &config, &phone, now));
        let id = record(&members, "local", "member", now);
        store::scan(&mut conn, &members, "local", &config, now).unwrap();
        let mut job = store::next_batch(&conn, "local", now).unwrap().pop().unwrap();
        assert!(store::claim(&mut conn, "local", &job, &config, now).unwrap());
        let mut at = now;
        let mut outcome = Outcome::ConfirmedRejection;
        match case {
            "revoked" => {
                store::revoke(&conn, "local", config.base.as_str(), &phone.id, &phone.proof).unwrap();
            }
            "expired" => at = job.expires,
            "gone" => outcome = Outcome::Gone,
            "recovered" => {
                drop(conn);
                conn = store::open(home.path()).unwrap();
                at = now + 31;
                store::recover(&conn, "local", at).unwrap();
                job = store::next_batch(&conn, "local", at).unwrap().pop().unwrap();
                assert_eq!(job.id, id);
                assert!(store::claim(&mut conn, "local", &job, &config, at).unwrap());
            }
            _ => unreachable!(),
        }
        store::complete(&mut conn, "local", &job, chrono::DateTime::from_timestamp(at, 0).unwrap(), outcome).unwrap();
        let actual: String = conn.query_row(
            "SELECT state FROM web_push_receipts WHERE tenant='local' AND notification=?1 AND device=?2",
            params![id, phone.id], |row| row.get(0),
        ).unwrap();
        assert_eq!(actual, state, "{case}");
        assert!(delivery_failures::pending(&conn, WEB_PUSH).unwrap().is_empty(), "{case}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn web_push_rejects_macos_extended_acl_on_dir_key_and_db() {
    let home = crate::fs_safe::gateway_test_home();
    provision(home.path());
    drop(store::open(home.path()).unwrap());
    let dir = home.path().join("web-push");
    let key = dir.join(VAPID_FILE);
    let db = dir.join("web-push.db");

    for (target, check_config, check_store) in [(&dir, true, true), (&key, true, false), (&db, false, true)] {
        assert!(std::process::Command::new("/bin/chmod")
            .args(["+a", "everyone allow read"])
            .arg(target)
            .status()
            .unwrap()
            .success());
        if check_config {
            assert!(Config::load(home.path()).is_err(), "ACL on {} must fail Config::load", target.display());
        }
        if check_store {
            assert!(store::open(home.path()).is_err(), "ACL on {} must fail store::open", target.display());
            assert!(store::read(home.path()).is_err(), "ACL on {} must fail store::read", target.display());
        }
        assert!(std::process::Command::new("/bin/chmod")
            .arg("-N")
            .arg(target)
            .status()
            .unwrap()
            .success());
        assert!(Config::load(home.path()).is_ok());
        assert!(store::open(home.path()).is_ok());
    }
}

#[tokio::test]
async fn web_push_unauth_verify_and_revoke_rate_limit_before_db_or_lock() {
    use crate::{
        auth::AuthManager,
        handlers::MethodHandler,
        session::SessionManager,
    };
    use duduclaw_auth::JwtConfig;
    use std::collections::HashMap;
    use tokio::sync::{RwLock, broadcast};

    let home = crate::fs_safe::gateway_test_home();
    let home_path = home.path().to_path_buf();
    provision(&home_path);
    let users = Arc::new(UserDb::new(&home_path.join("users.db")).unwrap());
    drop(store::open(&home_path).unwrap());

    let jwt = Arc::new(JwtConfig::new(b"web-push-unauth-rate-limit-test-secret-32b"));
    let handler = MethodHandler::new(home_path.clone()).await;
    let (tx, _) = broadcast::channel(4);
    let (event_tx, _) = broadcast::channel(4);
    let state = AppState {
        auth: AuthManager::new(None),
        handler: Arc::new(handler),
        tx,
        event_tx,
        prepared_events: Default::default(),
        user_db: users,
        jwt_config: jwt,
        otp_delivery: Arc::new(crate::otp_delivery::ConfigOtpDeliverer::new(
            home_path.clone(),
            reqwest::Client::new(),
        )),
        home_dir: home_path.clone(),
    };
    let registry = duduclaw_agent::AgentRegistry::new(home_path.join("agents"));
    let sessions = Arc::new(SessionManager::new(&home_path.join("sessions.db")).unwrap());
    let (events, _) = broadcast::channel(4);
    let rc = ReplyContext::new(
        Arc::new(RwLock::new(registry)),
        home_path.clone(),
        sessions,
        Arc::new(RwLock::new(HashMap::new())),
        events,
    );

    let mut headers = HeaderMap::new();
    headers.insert(header::ORIGIN, HeaderValue::from_static("https://dashboard.test"));
    headers.insert("x-duduclaw-csrf", HeaderValue::from_static("1"));
    let valid_proof = CleanupProof(zeroize::Zeroizing::new([7u8; 32])).encode();

    // Hold config.toml.lock exclusively: forged Verify must return active=false
    // without touching config.toml.lock, and exceeding the per-IP budget must
    // return 429 Too Many Requests before opening any DB or lock.
    let _exclusive_lock = duduclaw_core::fs_lock::lock_exclusive_within(
        &home_path.join("config.toml"),
        Duration::ZERO,
    )
    .unwrap();

    let verify_peer: std::net::SocketAddr = "198.51.100.77:40000".parse().unwrap();
    for _ in 0..UNAUTH_RATE_MAX {
        let req = Request::Verify {
            id: uuid::Uuid::new_v4().to_string(),
            proof: valid_proof.clone(),
            scope: "/team/".into(),
        };
        let res = update(&state, &rc, verify_peer, &headers, req).await.unwrap();
        assert_eq!(res, json!({ "active": false }));
    }
    let over_verify = update(
        &state,
        &rc,
        verify_peer,
        &headers,
        Request::Verify {
            id: uuid::Uuid::new_v4().to_string(),
            proof: valid_proof.clone(),
            scope: "/team/".into(),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(over_verify, StatusCode::TOO_MANY_REQUESTS);

    let revoke_peer: std::net::SocketAddr = "198.51.100.78:40001".parse().unwrap();
    for _ in 0..UNAUTH_RATE_MAX {
        let req = Request::Revoke {
            id: uuid::Uuid::new_v4().to_string(),
            proof: valid_proof.clone(),
            scope: "/team/".into(),
        };
        let res = update(&state, &rc, revoke_peer, &headers, req).await.unwrap();
        assert_eq!(res, json!({ "confirmed": false, "session_retired": false }));
    }
    let over_revoke = update(
        &state,
        &rc,
        revoke_peer,
        &headers,
        Request::Revoke {
            id: uuid::Uuid::new_v4().to_string(),
            proof: valid_proof,
            scope: "/team/".into(),
        },
    )
    .await
    .unwrap_err();
    assert_eq!(over_revoke, StatusCode::TOO_MANY_REQUESTS);
}
