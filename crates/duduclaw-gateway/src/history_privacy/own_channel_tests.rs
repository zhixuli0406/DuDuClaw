use super::*;
use duduclaw_auth::UserRole;
use rusqlite::{Connection, params};

const CREATED: &str = "2026-12-01T01:00:00+00:00";
const VERIFIED: &str = "2026-12-02T01:00:00.123456+00:00";
const DM_VERIFIED: &str = "2026-12-02T02:00:00+00:00";

fn fixture() -> (tempfile::TempDir, Connection, UserContext) {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("config.toml"), "[people]\n").unwrap();
    let db = Connection::open(home.path().join("users.db")).unwrap();
    db.execute_batch("CREATE TABLE users(id TEXT PRIMARY KEY,status TEXT,must_change_password INTEGER);
        CREATE TABLE channel_identities(user_id TEXT,channel TEXT,channel_user_id TEXT,
            verified INTEGER,created_at TEXT,verified_at INTEGER);
        CREATE TABLE verified_googlechat_dms(account_id TEXT,space_id TEXT,user_id TEXT,
            principal_id TEXT,verified_at TEXT);
        INSERT INTO users VALUES ('viewer','active',0),('other','active',0);").unwrap();
    let mut user = UserContext::admin_fallback();
    user.user_id = "viewer".into();
    user.role = UserRole::Employee;
    (home, db, user)
}

fn clear_config_path(config_path: &Path) {
    match std::fs::symlink_metadata(config_path) {
        Ok(metadata) if metadata.file_type().is_dir() => std::fs::remove_dir_all(config_path).unwrap(),
        Ok(_) => std::fs::remove_file(config_path).unwrap(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("failed to inspect config path: {error}"),
    }
}

fn bind(db: &Connection, channel: &str, sender: &str) {
    let verified = chrono::DateTime::parse_from_rfc3339(VERIFIED).unwrap().timestamp_micros();
    db.execute("INSERT INTO channel_identities VALUES ('viewer',?1,?2,1,?3,?4)",
        params![channel, sender, CREATED, verified]).unwrap();
}

fn dm(db: &Connection) {
    bind(db, "googlechat", "users/123");
    db.execute("INSERT INTO verified_googlechat_dms VALUES ('bot','spaces/AAA','viewer','users/123',?1)",
        [DM_VERIFIED]).unwrap();
}

fn classify_in(home: &Path, user: &UserContext, id: &str) -> Class {
    OwnChannels::load(home, user).unwrap()
        .classify(id, Some(&SessionOrigin::of_kind(OriginKind::Channel)))
}

#[test]
fn four_channels_and_agent_buckets_use_verified_cutoff() {
    let (home, db, user) = fixture();
    for (channel, sender) in [("telegram", "123"), ("line", "U123"), ("slack", "U456")] {
        bind(&db, channel, sender);
        for suffix in ["", "#agent:sales"] {
            assert_eq!(classify_in(home.path(), &user, &format!("{channel}:{sender}{suffix}")),
                Class::OwnChannel { channel: channel.into(), since: VERIFIED.into() });
        }
    }
    dm(&db);
    for id in ["googlechat:spaces/AAA", "googlechat:spaces/AAA#agent:sales",
        "googlechat:spaces/AAA:thread:spaces/AAA/threads/one",
        "googlechat:spaces/AAA:thread:spaces/AAA/threads/one#agent:sales"] {
        assert_eq!(classify_in(home.path(), &user, id),
            Class::OwnChannel { channel: "googlechat".into(), since: DM_VERIFIED.into() });
    }
    db.execute("UPDATE verified_googlechat_dms SET verified_at=?1", [CREATED]).unwrap();
    assert_eq!(classify_in(home.path(), &user, "googlechat:spaces/AAA"),
        Class::OwnChannel { channel: "googlechat".into(), since: VERIFIED.into() });
}

#[test]
fn session_roots_only_include_verified_supported_exact_destinations() {
    let (home, db, user) = fixture();
    for (channel, sender) in [("telegram", "123"), ("telegram", "12%"),
        ("line", "U_123"), ("line", "U123"), ("slack", "U456"),
        ("slack", "group:C123"), ("discord", "123")] {
        bind(&db, channel, sender);
    }
    dm(&db);
    assert_eq!(OwnChannels::load(home.path(), &user).unwrap().session_roots(),
        ["googlechat:spaces/AAA", "line:U123", "slack:U456", "telegram:123"]);
}

#[test]
fn groups_discord_and_nonexact_or_malformed_ids_never_match_even_if_bound() {
    let (home, db, user) = fixture();
    for (channel, sender) in [("telegram", "123"), ("telegram", "-100123"),
        ("line", "U123"), ("line", "C123"), ("line", "R123"), ("slack", "U456"),
        ("slack", "group:C123"), ("slack", "C123"), ("discord", "123")] {
        bind(&db, channel, sender);
    }
    dm(&db);
    for id in ["telegram:-100123", "telegram:-100123:7", "line:C123", "line:R123",
        "slack:group:C123", "slack:C123", "discord:123", "telegram:1234", "line:U1234",
        "slack:U4567", "telegramX:123", "prefixtelegram:123", "telegram:123#agent:",
        "telegram:123#agent:sales#agent:hr", "telegram:123#agent:sales#conv:2",
        "googlechat:spaces/AAAX", "googlechat:spaces/AAA:thread:spaces/BBB/threads/one",
        "googlechat:spaces/AAA#agent:", "googlechat:spaces/AAA:thread:"] {
        assert!(!matches!(classify_in(home.path(), &user, id), Class::OwnChannel { .. }), "{id}");
    }
}

#[test]
fn origin_and_verified_binding_are_required() {
    let (home, db, user) = fixture();
    assert!(matches!(classify_in(home.path(), &user, "telegram:123"), Class::External { .. }));
    bind(&db, "telegram", "123");
    let channels = OwnChannels::load(home.path(), &user).unwrap();
    for kind in [OriginKind::Internal, OriginKind::Unknown, OriginKind::WebchatVisitor,
        OriginKind::PublicVisitor] {
        assert!(!matches!(channels.classify("telegram:123", Some(&SessionOrigin::of_kind(kind))),
            Class::OwnChannel { .. }));
    }
    assert_eq!(channels.classify("telegram:123", None), Class::Hidden);
    assert_eq!(channels.classify("webchat:mine", Some(&SessionOrigin::webchat_user("viewer"))), Class::Own);
    db.execute("UPDATE channel_identities SET verified=0", []).unwrap();
    assert!(matches!(classify_in(home.path(), &user, "telegram:123"), Class::External { .. }));
    dm(&db);
    db.execute("UPDATE channel_identities SET verified=0 WHERE channel='googlechat'", []).unwrap();
    assert!(matches!(classify_in(home.path(), &user, "googlechat:spaces/AAA"), Class::External { .. }));
}

#[test]
fn disabled_accounts_password_changes_and_member_keys_never_upgrade() {
    let (home, db, mut user) = fixture();
    bind(&db, "telegram", "123");
    for status in ["suspended", "offboarded", "unknown"] {
        db.execute("UPDATE users SET status=?1 WHERE id='viewer'", [status]).unwrap();
        assert!(matches!(classify_in(home.path(), &user, "telegram:123"), Class::External { .. }));
    }
    db.execute("UPDATE users SET status='active',must_change_password=1 WHERE id='viewer'", []).unwrap();
    assert!(matches!(classify_in(home.path(), &user, "telegram:123"), Class::External { .. }));
    db.execute("UPDATE users SET must_change_password=0", []).unwrap();
    user.must_change_password = true;
    assert!(matches!(classify_in(home.path(), &user, "telegram:123"), Class::External { .. }));
    user.must_change_password = false;
    user.member_key_id = Some("member-key".into());
    assert!(matches!(classify_in(home.path(), &user, "telegram:123"), Class::External { .. }));
    assert!(!super::super::key_class_allowed(&user,
        &Class::OwnChannel { channel: "telegram".into(), since: VERIFIED.into() }));
}

#[test]
fn configuration_defaults_on_only_when_readable_and_valid() {
    let (home, db, user) = fixture();
    bind(&db, "telegram", "123");
    let config_path = home.path().join("config.toml");
    for (raw, expected) in [("", true), ("[people]", true),
        ("[people]\nown_channel_history=true", true),
        ("[people]\nown_channel_history=false", false),
        ("[people]\nown_channel_history='true'", false),
        ("[people]\nown_channel_history=1", false), ("people=false", false),
        ("people=[]", false), ("broken=[", false)] {
        clear_config_path(&config_path);
        std::fs::write(&config_path, raw).unwrap();
        assert_eq!(own_channel_configured(home.path()), expected, "{raw}");
        assert_eq!(matches!(classify_in(home.path(), &user, "telegram:123"), Class::OwnChannel { .. }), expected, "{raw}");
    }
    clear_config_path(&config_path);
    assert!(!own_channel_configured(home.path()));
    assert!(matches!(classify_in(home.path(), &user, "telegram:123"), Class::External { .. }));
    clear_config_path(&config_path);
    std::fs::write(&config_path, "[people]\n").unwrap();
    assert!(own_channel_configured(home.path()));
    assert!(matches!(classify_in(home.path(), &user, "telegram:123"), Class::OwnChannel { .. }));
    clear_config_path(&config_path);
    std::fs::write(&config_path, [0xff, 0xfe]).unwrap();
    assert!(!own_channel_configured(home.path()));
    assert!(matches!(classify_in(home.path(), &user, "telegram:123"), Class::External { .. }));
    clear_config_path(&config_path);
    std::fs::create_dir(&config_path).unwrap();
    assert!(!own_channel_configured(home.path()));
    assert!(matches!(classify_in(home.path(), &user, "telegram:123"), Class::External { .. }));
}

#[cfg(unix)]
#[test]
fn missing_config_symlink_is_not_treated_as_absent_config() {
    use std::os::unix::fs::symlink;

    let (home, _, _) = fixture();
    let config_path = home.path().join("config.toml");
    clear_config_path(&config_path);
    symlink(home.path().join("missing-target"), &config_path).unwrap();
    assert!(!own_channel_configured(home.path()));
}

#[test]
fn every_load_and_response_recheck_observe_binding_changes() {
    let (home, db, user) = fixture();
    bind(&db, "telegram", "123");
    let initial = OwnChannels::load(home.path(), &user).unwrap();
    initial.recheck(home.path(), &user).unwrap();
    db.execute("UPDATE channel_identities SET user_id='other'", []).unwrap();
    assert!(initial.recheck(home.path(), &user).is_err());
    assert!(matches!(classify_in(home.path(), &user, "telegram:123"), Class::External { .. }));
    db.execute("UPDATE channel_identities SET user_id='viewer',verified_at=verified_at+1", []).unwrap();
    assert!(initial.recheck(home.path(), &user).is_err());
    let rebound = OwnChannels::load(home.path(), &user).unwrap();
    let config_path = home.path().join("config.toml");
    clear_config_path(&config_path);
    std::fs::write(config_path, "[people]\nown_channel_history=false").unwrap();
    assert!(rebound.recheck(home.path(), &user).is_err());
}

#[test]
fn legacy_cutoff_and_read_errors_fail_closed() {
    let (home, db, user) = fixture();
    bind(&db, "telegram", "123");
    db.execute("UPDATE channel_identities SET verified_at=NULL", []).unwrap();
    assert_eq!(classify_in(home.path(), &user, "telegram:123"),
        Class::OwnChannel { channel: "telegram".into(), since: CREATED.into() });
    db.execute("UPDATE channel_identities SET created_at='invalid'", []).unwrap();
    assert!(OwnChannels::load(home.path(), &user).is_err());
    db.execute("UPDATE channel_identities SET verified_at=9223372036854775807", []).unwrap();
    assert!(OwnChannels::load(home.path(), &user).is_err());
    db.execute("DROP TABLE verified_googlechat_dms", []).unwrap();
    assert!(OwnChannels::load(home.path(), &user).is_err());
    drop(db);
    std::fs::remove_file(home.path().join("users.db")).unwrap();
    assert!(OwnChannels::load(home.path(), &user).is_err());
    assert!(!home.path().join("users.db").exists());
}
