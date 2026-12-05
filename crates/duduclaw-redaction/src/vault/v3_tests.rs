//! v3 storage compatibility tests. All values and keys are synthetic fixtures.

use super::*;
use tempfile::TempDir;

const TOKEN: &str = "<REDACT:EMAIL:0123456789abcdef0123456789abcdef>";
const ORIGINAL: &str = "測試@example.invalid";

// Frozen v1.86/v2 layout: deliberately independent of the production v3 DDL.
const V2_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS redaction_mappings (
    token TEXT NOT NULL, original_enc BLOB NOT NULL,
    category TEXT NOT NULL, rule_id TEXT NOT NULL, agent_id TEXT NOT NULL,
    session_id TEXT NOT NULL DEFAULT '', restore_scope TEXT NOT NULL,
    cross_session INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL, reveal_count INTEGER NOT NULL DEFAULT 0,
    last_reveal_at INTEGER, expired_marker INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (token, agent_id, session_id)
);
CREATE INDEX IF NOT EXISTS idx_session ON redaction_mappings(agent_id, session_id);
CREATE INDEX IF NOT EXISTS idx_token ON redaction_mappings(token);
CREATE INDEX IF NOT EXISTS idx_expires ON redaction_mappings(expires_at);
CREATE INDEX IF NOT EXISTS idx_category ON redaction_mappings(category);
CREATE TABLE IF NOT EXISTS vault_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
INSERT OR IGNORE INTO vault_meta VALUES ('schema_version', '2');
INSERT OR IGNORE INTO vault_meta VALUES ('created_at', '123');
"#;

fn legacy_insert(conn: &Connection, root: &[u8; 32], token: &str) -> Vec<u8> {
    let encrypted = CryptoEngine::new(root).unwrap().encrypt(ORIGINAL.as_bytes()).unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO redaction_mappings
         (token, original_enc, category, rule_id, agent_id, session_id, restore_scope,
          cross_session, created_at, expires_at, reveal_count, last_reveal_at)
         VALUES (?1, ?2, 'EMAIL', 'fixture', 'agnes', '', ?3, 1, 123, ?4, 7, 456)",
        params![token, encrypted, serde_json::to_string(&RestoreScope::Owner).unwrap(),
            Utc::now().timestamp() + 3600],
    ).unwrap();
    encrypted
}

// Simulate the released v2 migration branch and named-column lookup. Version
// 3 must not trigger its `version < 2` destructive migration.
fn legacy_migrate(conn: &Connection) {
    let version: String = conn.query_row(
        "SELECT value FROM vault_meta WHERE key='schema_version'", [], |row| row.get(0),
    ).unwrap();
    if version.parse::<i32>().unwrap_or(0) < 2 {
        conn.execute_batch("DROP TABLE redaction_mappings;
            DELETE FROM vault_meta WHERE key='schema_version';").unwrap();
    }
    conn.execute_batch(V2_SQL).unwrap();
}

fn legacy_decrypt(conn: &Connection, root: &[u8; 32], token: &str) -> bool {
    let ciphertext: Vec<u8> = conn.query_row(
        "SELECT original_enc FROM redaction_mappings WHERE token=?1 AND agent_id='agnes'
         AND (session_id='s1' OR cross_session=1) LIMIT 1", [token], |row| row.get(0),
    ).unwrap();
    CryptoEngine::new(root).unwrap().decrypt(&ciphertext)
        .is_ok_and(|plaintext| plaintext == ORIGINAL.as_bytes())
}

fn scalar(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn insert(store: &VaultStore, token: &str, scope: &str, ttl: i64) {
    store.insert_mapping_with_scope(
        token, ORIGINAL, "agnes", None, "EMAIL", "fixture", &RestoreScope::Owner,
        !scope.is_empty(), ttl, scope,
    ).unwrap();
}

#[test]
fn hkdf_matches_independent_sha256_vector_and_rejects_negative_generations() {
    let root = std::array::from_fn(|i| i as u8);
    let derived = key::encryption_key(&root, 1).unwrap();
    // HKDF extract/expand independently calculated with Python hmac/SHA-256.
    let hex: String = derived.iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(hex, "af201d77693ef66f992099b638ef58dacf883dd67d81916d0894d749f3d6d075");
    assert_eq!(*key::encryption_key(&root, 0).unwrap(), root);
    assert_ne!(*derived, root);
    assert!(key::encryption_key(&root, -1).is_err());
    // Positive generations use the same HKDF label with a newly rotated root.
    assert_eq!(key::encryption_key(&root, 2).unwrap(), derived);
    assert_ne!(key::encryption_key(&[42; 32], 2).unwrap(), derived);
}

#[test]
fn v2_file_upgrade_preserves_rows_and_rejects_later_legacy_writes() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("vault.db");
    let keys = tmp.path().join("keys");
    let root = key::load_or_generate("agnes", &keys).unwrap();
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(V2_SQL).unwrap();
    let old_ciphertext = legacy_insert(&conn, &root, TOKEN);
    conn.execute_batch("CREATE INDEX fixture_rule ON redaction_mappings(rule_id);
        CREATE TRIGGER fixture_keep AFTER UPDATE OF reveal_count ON redaction_mappings
        BEGIN SELECT 1; END;").unwrap();
    let rootpage = scalar(&conn, "SELECT rootpage FROM sqlite_master WHERE name='redaction_mappings'");
    drop(conn);

    let store = VaultStore::open(&path, &keys).unwrap();
    let entry = store.lookup_mapping(TOKEN, "agnes", Some("other-session")).unwrap().unwrap();
    assert_eq!(entry.original.as_deref(), Some(ORIGINAL));
    assert_eq!(entry.reveal_count, 7);
    assert_eq!(entry.last_reveal_at, Some(456));
    assert_eq!(entry.created_at, 123);
    {
        let conn = store.conn.lock().unwrap();
        assert_eq!(schema::current_version(&conn).unwrap(), schema::SCHEMA_VERSION);
        assert_eq!(scalar(&conn, "SELECT rootpage FROM sqlite_master WHERE name='redaction_mappings'"), rootpage);
        assert_eq!(scalar(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('fixture_rule','fixture_keep')"), 2);
        let (blob, generation, scope): (Vec<u8>, i64, String) = conn.query_row(
            "SELECT original_enc, key_gen, token_scope FROM redaction_mappings", [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).unwrap();
        assert_ne!(blob, old_ciphertext);
        assert_eq!(scalar(&conn, "SELECT aead_version FROM redaction_mappings"), 1);
        assert_eq!(generation, 0);
        assert_eq!(scope, "");
    }
    insert(&store, "new-v3", "employee", 24);
    // Legacy and HKDF engines coexist in the cache for the very same root.
    for token in [TOKEN, "new-v3"] {
        assert_eq!(store.lookup_mapping(token, "agnes", Some("s1")).unwrap().unwrap()
            .original.as_deref(), Some(ORIGINAL));
    }
    assert_eq!(key::load("agnes", &keys).unwrap(), root);
    drop(store);

    let conn = Connection::open(&path).unwrap();
    legacy_migrate(&conn);
    assert_eq!(schema::current_version(&conn).unwrap(), schema::SCHEMA_VERSION);
    assert!(!legacy_decrypt(&conn, &root, TOKEN));
    // A released binary cannot decrypt AAD-bound ciphertext.
    assert!(!legacy_decrypt(&conn, &root, "new-v3"));
    legacy_insert(&conn, &root, "written-after-downgrade");
    assert_eq!(scalar(&conn, "SELECT key_gen FROM redaction_mappings WHERE token='written-after-downgrade'"), 0);
    assert_eq!(scalar(&conn, "SELECT key_gen FROM redaction_mappings WHERE token='new-v3'"), 1);
    drop(conn);

    // Completion is durable: old binaries must not reintroduce empty AAD.
    assert!(VaultStore::open(&path, &keys).is_err());
    let conn = Connection::open(&path).unwrap();
    assert!(legacy_decrypt(&conn, &root, "written-after-downgrade"));
    conn.execute("DELETE FROM redaction_mappings WHERE token='written-after-downgrade'", []).unwrap();
    drop(conn);
    let store = VaultStore::open(&path, &keys).unwrap();
    for token in ["new-v3", TOKEN] {
        assert_eq!(store.lookup_mapping(token, "agnes", Some("s1")).unwrap().unwrap()
            .original.as_deref(), Some(ORIGINAL));
    }
    assert_eq!(store.stats().unwrap().total, 2);
}

#[test]
fn failed_v2_migration_rolls_back_columns_version_and_data() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("vault.db");
    let keys = tmp.path().join("keys");
    let root = key::load_or_generate("agnes", &keys).unwrap();
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch(V2_SQL).unwrap();
    legacy_insert(&conn, &root, TOKEN);
    // Force a failure at the second ADD COLUMN, after the first succeeded.
    conn.execute_batch("ALTER TABLE redaction_mappings ADD COLUMN token_scope TEXT NOT NULL DEFAULT '';").unwrap();
    assert!(VaultStore::open(&path, &keys).is_err());
    assert_eq!(schema::current_version(&conn).unwrap(), 2);
    assert_eq!(scalar(&conn, "SELECT COUNT(*) FROM pragma_table_info('redaction_mappings') WHERE name='key_gen'"), 0);
    assert_eq!(scalar(&conn, "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('user_supplied','key_rotation')"), 0);
    assert!(legacy_decrypt(&conn, &root, TOKEN));
}

#[test]
fn invalid_or_missing_schema_version_never_rebuilds_data() {
    for version in ["bogus", "0", "-1", "5"] {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(V2_SQL).unwrap();
        legacy_insert(&conn, &[7; 32], TOKEN);
        conn.execute("UPDATE vault_meta SET value=?1 WHERE key='schema_version'", [version]).unwrap();
        assert!(schema::migrate(&conn).is_err());
        assert_eq!(scalar(&conn, "SELECT COUNT(*) FROM redaction_mappings"), 1);
        conn.execute("DELETE FROM vault_meta WHERE key='schema_version'", []).unwrap();
        assert!(schema::migrate(&conn).is_err());
        assert!(legacy_decrypt(&conn, &[7; 32], TOKEN));
    }
}

#[test]
fn organization_lookup_uses_row_owner_key_and_reveal_target() {
    let tmp = TempDir::new().unwrap();
    let store = VaultStore::in_memory(tmp.path().to_path_buf()).unwrap();
    insert(&store, TOKEN, "organization", 24);
    insert(&store, "employee-only", "employee", 24);
    insert(&store, "conversation-only", "", 24);
    let entry = store.lookup_mapping(TOKEN, "bobby", Some("unrelated")).unwrap().unwrap();
    assert_eq!(entry.agent_id, "agnes");
    assert_eq!(entry.original.as_deref(), Some(ORIGINAL));
    assert!(!key::key_path("bobby", tmp.path()).exists());
    for token in ["employee-only", "conversation-only"] {
        assert!(store.lookup_mapping(token, "bobby", None).unwrap().is_none());
    }
    let args = serde_json::json!({"value": TOKEN});
    let receipt = store.mapping_receipt(&args, "bobby", Some("unrelated")).unwrap();
    store.record_reveal(TOKEN, "bobby", Some("unrelated")).unwrap();
    assert_eq!(store.lookup_mapping(TOKEN, "bobby", None).unwrap().unwrap().reveal_count, 1);
    assert_eq!(receipt, store.mapping_receipt(&args, "bobby", Some("unrelated")).unwrap());
    store.conn.lock().unwrap().execute("UPDATE redaction_mappings SET expires_at=0 WHERE token=?1", [TOKEN]).unwrap();
    assert!(store.lookup_mapping(TOKEN, "bobby", None).unwrap().unwrap().original.is_none());
    assert!(store.mapping_receipt(&args, "bobby", Some("unrelated")).is_err());
}

#[test]
fn receipt_binds_generation_and_token_scope() {
    let tmp = TempDir::new().unwrap();
    let store = VaultStore::in_memory(tmp.path().to_path_buf()).unwrap();
    insert(&store, TOKEN, "employee", 24);
    let args = serde_json::json!({"value": TOKEN});
    let receipt = store.mapping_receipt(&args, "agnes", None).unwrap();
    store.conn.lock().unwrap().execute("UPDATE redaction_mappings SET key_gen=0", []).unwrap();
    assert_ne!(receipt, store.mapping_receipt(&args, "agnes", None).unwrap());
    // Generation tampering must not retry decryption with another key.
    assert!(store.lookup_mapping(TOKEN, "agnes", None).is_err());
    store.conn.lock().unwrap().execute("UPDATE redaction_mappings SET key_gen=1, token_scope='organization'", []).unwrap();
    assert_ne!(receipt, store.mapping_receipt(&args, "agnes", None).unwrap());
    store.conn.lock().unwrap().execute("UPDATE redaction_mappings SET key_gen=2", []).unwrap();
    assert!(store.lookup_mapping(TOKEN, "agnes", None).is_err());
    assert!(store.mapping_receipt(&args, "agnes", None).is_err());
    store.conn.lock().unwrap().execute("UPDATE redaction_mappings SET key_gen=1, token_scope='unknown'", []).unwrap();
    assert!(store.lookup_mapping(TOKEN, "agnes", None).is_err());
    assert!(store.mapping_receipt(&args, "agnes", None).is_err());
}

#[test]
fn missing_owner_key_fails_without_generating_replacement() {
    let tmp = TempDir::new().unwrap();
    let store = VaultStore::in_memory(tmp.path().to_path_buf()).unwrap();
    insert(&store, TOKEN, "organization", 24);
    std::fs::remove_file(key::key_path("agnes", tmp.path())).unwrap();
    assert!(store.lookup_mapping(TOKEN, "bobby", None).is_err());
    assert!(!key::key_path("agnes", tmp.path()).exists());
    assert!(!key::key_path("bobby", tmp.path()).exists());
}

#[test]
fn invalid_scope_write_is_rejected_before_key_or_row_creation() {
    let tmp = TempDir::new().unwrap();
    let store = VaultStore::in_memory(tmp.path().to_path_buf()).unwrap();
    for (scope, stable) in [("unknown", true), ("organization", false), ("employee", false)] {
        assert!(store.insert_mapping_with_scope(
            TOKEN, ORIGINAL, "agnes", None, "EMAIL", "fixture", &RestoreScope::Owner,
            stable, 24, scope,
        ).is_err());
    }
    assert_eq!(store.stats().unwrap().total, 0);
    assert!(!key::key_path("agnes", tmp.path()).exists());
}

#[test]
fn gc_removes_expired_provenance_and_keeps_active_rows() {
    let tmp = TempDir::new().unwrap();
    let store = VaultStore::in_memory(tmp.path().to_path_buf()).unwrap();
    insert(&store, "expired", "employee", 0);
    insert(&store, "active", "employee", 24);
    {
        let conn = store.conn.lock().unwrap();
        conn.execute_batch("INSERT INTO user_supplied(token, agent_id, session_id, created_at, expires_at)
            SELECT token, agent_id, 'user-session', created_at, expires_at FROM redaction_mappings;").unwrap();
        assert!(conn.execute_batch("INSERT INTO user_supplied SELECT * FROM user_supplied;").is_err());
        conn.execute_batch("INSERT INTO key_rotation VALUES ('agent:agnes', 2, 123);").unwrap();
    }
    assert_eq!(store.mark_expired().unwrap(), 1);
    assert_eq!(store.mark_expired().unwrap(), 0);
    {
        let conn = store.conn.lock().unwrap();
        assert_eq!(scalar(&conn, "SELECT COUNT(*) FROM user_supplied"), 1);
        assert_eq!(scalar(&conn, "SELECT COUNT(*) FROM user_supplied WHERE token='active'"), 1);
        // Purge must also clean provenance independently of the mark sweep.
        conn.execute_batch("INSERT INTO user_supplied(token, agent_id, session_id, created_at, expires_at) VALUES ('stale', 'agnes', 's2', 0, 1);").unwrap();
    }
    assert_eq!(store.purge_expired(0).unwrap(), 1);
    let conn = store.conn.lock().unwrap();
    assert_eq!(scalar(&conn, "SELECT COUNT(*) FROM user_supplied"), 1);
    assert_eq!(scalar(&conn, "SELECT COUNT(*) FROM key_rotation"), 1);
}

#[test]
fn gc_failure_rolls_back_mapping_changes() {
    let tmp = TempDir::new().unwrap();
    let store = VaultStore::in_memory(tmp.path().to_path_buf()).unwrap();
    insert(&store, TOKEN, "employee", 0);
    store.conn.lock().unwrap().execute_batch("DROP TABLE user_supplied;").unwrap();
    assert!(store.mark_expired().is_err());
    {
        let conn = store.conn.lock().unwrap();
        assert_eq!(scalar(&conn, "SELECT expired_marker FROM redaction_mappings"), 0);
        conn.execute_batch("UPDATE redaction_mappings SET expired_marker=1;").unwrap();
    }
    assert!(store.purge_expired(0).is_err());
    assert_eq!(store.stats().unwrap().total, 1);
}

#[test]
fn mapping_receipt_organization_pins_all_employees_without_reading_keys() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("vault.db");
    let keys = tmp.path().join("keys");
    let store = VaultStore::open(&db, &keys).unwrap();
    for agent in ["alice", "bob"] {
        store.insert_mapping_with_scope(TOKEN, ORIGINAL, agent, None, "EMAIL", agent,
            &RestoreScope::Owner, true, 24, "organization").unwrap();
    }
    let args = serde_json::json!({"value": TOKEN});
    let initial = store.mapping_receipt(&args, "charlie", Some("s1")).unwrap();
    store.record_reveal(TOKEN, "charlie", Some("s1")).unwrap();
    assert_eq!(initial, store.mapping_receipt(&args, "charlie", Some("s1")).unwrap());
    // Cold store and absent owner keys: receipts remain metadata-only.
    drop(store);
    std::fs::remove_file(keys.join("alice.key")).unwrap();
    std::fs::remove_file(keys.join("bob.key")).unwrap();
    let store = VaultStore::open(&db, &keys).unwrap();
    assert_eq!(initial, store.mapping_receipt(&args, "charlie", Some("s1")).unwrap());
    assert!(store.lookup_mapping(TOKEN, "charlie", Some("s1")).is_err());
    assert!(!keys.join("alice.key").exists());
    assert!(!keys.join("bob.key").exists());
    store.conn.lock().unwrap().execute(
        "UPDATE redaction_mappings SET original_enc=?1 WHERE agent_id='bob'", [vec![1u8, 2, 3]]).unwrap();
    let changed = store.mapping_receipt(&args, "charlie", Some("s1")).unwrap();
    assert_ne!(initial, changed);
    store.conn.lock().unwrap().execute("DELETE FROM redaction_mappings WHERE agent_id='bob'", []).unwrap();
    assert_ne!(changed, store.mapping_receipt(&args, "charlie", Some("s1")).unwrap());
}

#[test]
fn mapping_receipt_organization_rejects_genuine_ambiguity_and_invalid_rows() {
    for mutation in [
        "UPDATE redaction_mappings SET token_scope='employee' WHERE agent_id='alice'",
        "UPDATE redaction_mappings SET restore_scope='\"agent\"' WHERE agent_id='bob'",
        "UPDATE redaction_mappings SET category='PERSON' WHERE agent_id='bob'",
        "UPDATE redaction_mappings SET session_id='s1' WHERE agent_id='bob'",
        "UPDATE redaction_mappings SET cross_session=0 WHERE agent_id='bob'",
        "UPDATE redaction_mappings SET key_gen=999 WHERE agent_id='bob'",
        "UPDATE redaction_mappings SET expires_at=1 WHERE agent_id='bob'",
        "UPDATE redaction_mappings SET expired_marker=1 WHERE agent_id='bob'",
        "UPDATE redaction_mappings SET original_enc=zeroblob(65537) WHERE agent_id='bob'",
    ] {
        let tmp = TempDir::new().unwrap();
        let store = VaultStore::in_memory(tmp.path().into()).unwrap();
        for agent in ["alice", "bob"] {
            store.insert_mapping_with_scope(TOKEN, ORIGINAL, agent, None, "EMAIL", "email",
                &RestoreScope::Owner, true, 24, "organization").unwrap();
        }
        store.conn.lock().unwrap().execute(mutation, []).unwrap();
        assert!(store.mapping_receipt(&serde_json::json!({"value": TOKEN}), "alice", Some("s2")).is_err(), "{mutation}");
    }
}

#[test]
fn mapping_receipt_size_limit_does_not_limit_ordinary_restoration() {
    let tmp = TempDir::new().unwrap();
    let store = VaultStore::in_memory(tmp.path().into()).unwrap();
    let original = "x".repeat(70_000);
    store.insert_mapping_with_scope(TOKEN, &original, "alice", None, "EMAIL", "field",
        &RestoreScope::Owner, true, 24, "organization").unwrap();
    assert_eq!(store.lookup_mapping(TOKEN, "bob", None).unwrap().unwrap().original, Some(original));
    assert!(store.mapping_receipt(&serde_json::json!({"value": TOKEN}), "bob", None).is_err());
}
