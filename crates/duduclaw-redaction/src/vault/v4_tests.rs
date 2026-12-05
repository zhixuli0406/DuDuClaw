//! Regression coverage for first-use evidence, authenticated rows and collisions.
use super::*;
use tempfile::TempDir;

fn insert(store: &VaultStore, token: &str, original: &str) {
    store.insert_mapping(token, original, "agnes", Some("s1"), "EMAIL", "email",
        &RestoreScope::Owner, false, 24).unwrap();
}

// Model an on-disk vault written before the one-time AEAD upgrade existed.
fn legacy_row(store: &VaultStore, token: &str, agent: &str, generation: i64) -> Vec<u8> {
    store.insert_mapping(token, token, agent, Some("s1"), "EMAIL", "email",
        &RestoreScope::Owner, false, 24).unwrap();
    let root = store.agent_key(agent).unwrap();
    let engine = CryptoEngine::new(&key::encryption_key(&root, generation).unwrap()).unwrap();
    let blob = engine.encrypt(token.as_bytes()).unwrap();
    let conn = store.conn.lock().unwrap();
    conn.execute("UPDATE redaction_mappings SET original_enc=?1,key_gen=?2,aead_version=0 WHERE token=?3",
        params![blob, generation, token]).unwrap();
    conn.execute("DELETE FROM vault_meta WHERE key='aead_upgrade_version'", []).unwrap();
    blob
}

fn encrypted_rows(conn: &Connection) -> Vec<(String, Vec<u8>, i64)> {
    conn.prepare("SELECT token,original_enc,aead_version FROM redaction_mappings ORDER BY token")
        .unwrap().query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap()
}

#[test]
fn mixed_aead_open_upgrades_all_rows_once_and_rejects_swaps() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("vault.db");
    let keys = tmp.path().join("keys");
    let store = VaultStore::open(&db, &keys).unwrap();
    let legacy = legacy_row(&store, "legacy-root", "agnes", 0);
    legacy_row(&store, "legacy-hkdf", "agnes", 1);
    insert(&store, "modern", "modern");
    let before = encrypted_rows(&store.conn.lock().unwrap());
    drop(store);

    let store = VaultStore::open(&db, &keys).unwrap();
    let upgraded = encrypted_rows(&store.conn.lock().unwrap());
    assert!(upgraded.iter().all(|row| row.2 == 1));
    assert_ne!(before[0].1, upgraded[0].1);
    assert_ne!(before[1].1, upgraded[1].1);
    assert_eq!(before[2], upgraded[2]);
    for token in ["legacy-root", "legacy-hkdf", "modern"] {
        assert_eq!(store.lookup_mapping(token, "agnes", Some("s1")).unwrap().unwrap()
            .original.as_deref(), Some(token));
    }
    assert_eq!(store.conn.lock().unwrap().query_row(
        "SELECT value FROM vault_meta WHERE key='aead_upgrade_version'", [], |r| r.get::<_, String>(0)).unwrap(), "1");
    drop(store);
    let store = VaultStore::open(&db, &keys).unwrap();
    assert_eq!(encrypted_rows(&store.conn.lock().unwrap()), upgraded);
    store.conn.lock().unwrap().execute("UPDATE redaction_mappings SET original_enc=
        (SELECT original_enc FROM redaction_mappings WHERE token='legacy-root') WHERE token='modern'", []).unwrap();
    assert!(store.lookup_mapping("modern", "agnes", Some("s1")).is_err());

    // The attack uses a genuine empty-AAD ciphertext and widens its context.
    store.conn.lock().unwrap().execute("UPDATE redaction_mappings SET original_enc=?1,key_gen=0,
        aead_version=0,session_id='',cross_session=1,token_scope='organization' WHERE token='modern'", [legacy]).unwrap();
    assert!(store.lookup_mapping("modern", "bob", Some("other")).is_err());
    let token = "<REDACT:EMAIL:0123456789abcdef0123456789abcdef>";
    store.conn.lock().unwrap().execute("UPDATE redaction_mappings SET token=?1 WHERE token='modern'", [token]).unwrap();
    assert!(store.mapping_receipt(&serde_json::json!({"value":token}), "bob", Some("other")).is_err());
    let row = store.conn.lock().unwrap().query_row(
        &format!("{ROW_SELECT} WHERE token=?1"), [token], read_row).unwrap();
    assert!(store.decrypt_row(&row).is_err());
    assert!(store.rotate_key("agent:agnes").is_err());
    drop(store);
    assert!(VaultStore::open(&db, &keys).is_err());
}

#[test]
fn aead_upgrade_failure_rolls_back_all_rows_and_completion() {
    for failure in ["missing-key", "corrupt-key", "write-failure", "corrupt-ciphertext"] {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("vault.db");
        let keys = tmp.path().join("keys");
        let store = VaultStore::open(&db, &keys).unwrap();
        legacy_row(&store, "a-first", "agnes", 0);
        legacy_row(&store, "z-last", "bob", 1);
        let bob_path = key::key_path("bob", &keys);
        let bob_root = key::read_secure(&bob_path).unwrap();
        match failure {
            "missing-key" => std::fs::remove_file(&bob_path).unwrap(),
            "corrupt-key" => std::fs::write(&bob_path, b"corrupt").unwrap(),
            "write-failure" => store.conn.lock().unwrap().execute_batch(
                "CREATE TRIGGER fail_upgrade BEFORE UPDATE ON redaction_mappings WHEN OLD.token='z-last'
                 BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;").unwrap(),
            _ => { store.conn.lock().unwrap().execute(
                "UPDATE redaction_mappings SET original_enc=x'01' WHERE token='z-last'", []).unwrap(); }
        }
        let before = encrypted_rows(&store.conn.lock().unwrap());
        drop(store);
        assert!(VaultStore::open(&db, &keys).is_err(), "{failure}");
        let conn = Connection::open(&db).unwrap();
        assert_eq!(encrypted_rows(&conn), before, "{failure}");
        assert_eq!(conn.query_row("SELECT count(*) FROM vault_meta WHERE key='aead_upgrade_version'",
            [], |r| r.get::<_, i64>(0)).unwrap(), 0);
        if failure == "missing-key" {
            assert!(!bob_path.exists());
            key::write_key_secure(&bob_path, &bob_root[..]).unwrap();
            let store = VaultStore::open(&db, &keys).unwrap();
            assert!(encrypted_rows(&store.conn.lock().unwrap()).iter().all(|row| row.2 == 1));
        } else if failure == "corrupt-key" {
            assert_eq!(std::fs::read(&bob_path).unwrap(), b"corrupt");
        }
    }
}

#[test]
fn aead_upgrade_requires_retained_generation_key() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("vault.db");
    let keys = tmp.path().join("keys");
    let store = VaultStore::open(&db, &keys).unwrap();
    insert(&store, "old", "old");
    let old_root = store.agent_key("agnes").unwrap();
    store.rotate_key("agent:agnes").unwrap();
    let archive = key::generation_path(&key::key_path("agnes", &keys), 1);
    let blob = CryptoEngine::new(&key::encryption_key(&old_root, 1).unwrap()).unwrap().encrypt(b"old").unwrap();
    {
        let conn = store.conn.lock().unwrap();
        conn.execute("UPDATE redaction_mappings SET key_gen=1,aead_version=0,original_enc=?1", [blob]).unwrap();
        conn.execute("DELETE FROM vault_meta WHERE key='aead_upgrade_version'", []).unwrap();
    }
    let before = encrypted_rows(&store.conn.lock().unwrap());
    drop(store);
    std::fs::remove_file(&archive).unwrap();
    assert!(VaultStore::open(&db, &keys).is_err());
    assert_eq!(encrypted_rows(&Connection::open(&db).unwrap()), before);
    key::write_key_secure(&archive, &old_root[..]).unwrap();
    let store = VaultStore::open(&db, &keys).unwrap();
    assert_eq!(store.lookup_mapping("old", "agnes", Some("s1")).unwrap().unwrap().original.as_deref(), Some("old"));
    assert_eq!(store.current_generation("agent:agnes").unwrap(), 2);
}

#[test]
fn schema_version_downgrade_refuses_open_without_changing_table() {
    for version in ["1", "2", "3"] {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("vault.db");
        let keys = tmp.path().join("keys");
        let store = VaultStore::open(&db, &keys).unwrap();
        insert(&store, "first", "secret");
        let before = encrypted_rows(&store.conn.lock().unwrap());
        drop(store);
        let conn = Connection::open(&db).unwrap();
        let ddl: String = conn.query_row("SELECT sql FROM sqlite_master WHERE name='redaction_mappings'",
            [], |r| r.get(0)).unwrap();
        conn.execute("UPDATE vault_meta SET value=?1 WHERE key='schema_version'", [version]).unwrap();
        assert!(VaultStore::open(&db, &keys).is_err(), "{version}");
        assert_eq!(encrypted_rows(&conn), before);
        assert_eq!(conn.query_row("SELECT sql FROM sqlite_master WHERE name='redaction_mappings'",
            [], |r| r.get::<_, String>(0)).unwrap(), ddl);
        assert_eq!(schema::current_version(&conn).unwrap().to_string(), version);
        conn.execute("UPDATE vault_meta SET value='4' WHERE key='schema_version'", []).unwrap();
        let store = VaultStore::open(&db, &keys).unwrap();
        assert_eq!(store.lookup_mapping("first", "agnes", Some("s1")).unwrap().unwrap().original.as_deref(), Some("secret"));
    }
}

#[test]
fn first_use_initializes_and_lost_key_or_vault_requires_recovery() {
    for missing in ["key", "vault", "both"] {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("vault.db");
        let keys = tmp.path().join("keys");
        let store = VaultStore::open(&db, &keys).unwrap();
        insert(&store, "first", "Admin@corp.example");
        assert!(db.with_extension("state.toml").is_file());
        if missing != "vault" {
            std::fs::remove_file(keys.join("agnes.key")).unwrap();
            assert!(store.agent_key("agnes").err().unwrap().to_string().contains("administrator"));
            assert!(store.insert_mapping("next", "secret", "agnes", Some("s1"), "EMAIL", "email",
                &RestoreScope::Owner, false, 24).is_err());
            assert!(!keys.join("agnes.key").exists());
        }
        // Unix permits unlinking an open SQLite database; Windows does not.
        #[cfg(unix)]
        if missing != "key" {
            std::fs::remove_file(&db).unwrap();
            assert!(store.agent_key("new-agent").is_err());
        }
        drop(store);
        if missing != "key" {
            #[cfg(not(unix))]
            std::fs::remove_file(&db).unwrap();
            assert!(VaultStore::open(&db, &keys).is_err());
            assert!(!db.exists());
        } else {
            let reopened = VaultStore::open(&db, &keys).unwrap();
            assert!(reopened.agent_key("agnes").is_err());
        }
    }
}

#[test]
fn legacy_metadata_and_archives_prevent_root_recreation() {
    for evidence in ["row", "generation", "archive"] {
        let tmp = TempDir::new().unwrap();
        let store = VaultStore::in_memory(tmp.path().into()).unwrap();
        match evidence {
            "row" => {
                store.conn.lock().unwrap().execute("INSERT INTO redaction_mappings
                    (token,original_enc,category,rule_id,agent_id,restore_scope,created_at,expires_at)
                    VALUES('old',x'01','EMAIL','r','agnes','\"owner\"',1,2)", []).unwrap();
            }
            "generation" => {
                store.conn.lock().unwrap().execute("INSERT INTO vault_meta VALUES('key_generation:agent:agnes','2')", []).unwrap();
            }
            _ => key::write_key_secure(&tmp.path().join("agnes.key.gen-1"), &[7; 32]).unwrap(),
        }
        assert!(store.agent_key("agnes").is_err());
        assert!(!tmp.path().join("agnes.key").exists());
    }
}

#[test]
fn existing_key_or_marker_prevents_fresh_vault() {
    for marker in [false, true] {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("vault.db");
        let keys = tmp.path().join("keys");
        std::fs::create_dir_all(&keys).unwrap();
        if marker { key::mark_used(&db.with_extension("state.toml")).unwrap(); }
        else { key::load_or_generate("agnes", &keys).unwrap(); }
        assert!(VaultStore::open(&db, &keys).is_err());
        assert!(!db.exists());
    }
}

#[test]
fn corrupt_existing_artifacts_are_not_replaced() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("vault.db");
    let keys = tmp.path().join("keys");
    let store = VaultStore::open(&db, &keys).unwrap();
    insert(&store, "first", "secret");
    std::fs::write(keys.join("agnes.key"), b"corrupt").unwrap();
    assert!(store.agent_key("agnes").is_err());
    assert_eq!(std::fs::read(keys.join("agnes.key")).unwrap(), b"corrupt");
    drop(store);
    std::fs::write(&db, b"corrupt").unwrap();
    assert!(VaultStore::open(&db, &keys).is_err());
    assert_eq!(std::fs::read(&db).unwrap(), b"corrupt");
}

#[test]
fn aad_rejects_each_context_mutation_and_unknown_versions() {
    for mutation in ["token='other'", "agent_id='bob'", "session_id='s2'", "category='PERSON'",
        "rule_id='other'", "restore_scope='{\"kind\":\"all_scopes\",\"scopes\":[]}'", "cross_session=1", "cross_session=2",
        "key_gen=0", "token_scope='employee'", "aead_version=0", "aead_version=2"]
    {
        let tmp = TempDir::new().unwrap();
        let store = VaultStore::in_memory(tmp.path().into()).unwrap();
        insert(&store, "first", "secret");
        // Same root isolates the agent-binding test from key mismatch.
        let root = store.agent_key("agnes").unwrap();
        key::write_key_secure(&tmp.path().join("bob.key"), &root[..]).unwrap();
        store.conn.lock().unwrap().execute(&format!("UPDATE redaction_mappings SET {mutation}"), []).unwrap();
        let (token, agent, session): (String, String, String) = store.conn.lock().unwrap().query_row(
            "SELECT token,agent_id,session_id FROM redaction_mappings", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert!(store.lookup_mapping(&token, &agent, Some(&session)).is_err(), "{mutation}");
    }
}

#[test]
fn ciphertext_swap_and_rotation_tamper_roll_back() {
    let tmp = TempDir::new().unwrap();
    let store = VaultStore::in_memory(tmp.path().into()).unwrap();
    insert(&store, "first", "one");
    insert(&store, "second", "two");
    store.conn.lock().unwrap().execute("UPDATE redaction_mappings SET original_enc=
        (SELECT original_enc FROM redaction_mappings WHERE token='first') WHERE token='second'", []).unwrap();
    assert!(store.lookup_mapping("second", "agnes", Some("s1")).is_err());
    assert!(store.rotate_key("agent:agnes").is_err());
    assert_eq!(store.current_generation("agent:agnes").unwrap(), 1);
    assert_eq!(store.lookup_mapping("first", "agnes", Some("s1")).unwrap().unwrap().original.as_deref(), Some("one"));
}

#[test]
fn collision_remains_ambiguous_after_reinsert_and_rotation() {
    let tmp = TempDir::new().unwrap();
    let store = VaultStore::in_memory(tmp.path().into()).unwrap();
    insert(&store, "first", "one");
    insert(&store, "first", "two");
    insert(&store, "first", "one");
    store.rotate_key("agent:agnes").unwrap();
    assert!(store.lookup_mapping("first", "agnes", Some("s1")).err().unwrap().to_string().contains("ambiguous"));
    let row = store.conn.lock().unwrap().query_row(ROW_SELECT, [], read_row).unwrap();
    assert_eq!(store.decrypt_row(&row).unwrap().as_slice(), b"one");
    // Clearing a collision flag cannot recover a usable ciphertext.
    store.conn.lock().unwrap().execute("UPDATE redaction_mappings SET ambiguous=0", []).unwrap();
    assert!(store.lookup_mapping("first", "agnes", Some("s1")).is_err());
}

#[test]
fn v3_migration_upgrades_empty_aad_before_lookup_and_rotation() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("vault.db");
    let keys = tmp.path().join("keys");
    let root = key::load_or_generate("agnes", &keys).unwrap();
    let conn = Connection::open(&db).unwrap();
    schema::init_schema(&conn).unwrap();
    conn.execute_batch("ALTER TABLE redaction_mappings DROP COLUMN aead_version;
        ALTER TABLE redaction_mappings DROP COLUMN ambiguous;
        UPDATE vault_meta SET value='3' WHERE key='schema_version';").unwrap();
    let blob = CryptoEngine::new(&key::encryption_key(&root, 1).unwrap()).unwrap().encrypt(b"legacy").unwrap();
    conn.execute("INSERT INTO redaction_mappings(token,original_enc,category,rule_id,agent_id,session_id,
        restore_scope,created_at,expires_at,key_gen) VALUES('old',?1,'EMAIL','r','agnes','s1',?3,1,?2,1)",
        params![blob, Utc::now().timestamp()+3600, serde_json::to_string(&RestoreScope::Owner).unwrap()]).unwrap();
    drop(conn);
    let store = VaultStore::open(&db, &keys).unwrap();
    assert_eq!(store.conn.lock().unwrap().query_row("SELECT aead_version FROM redaction_mappings", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    assert_eq!(store.lookup_mapping("old", "agnes", Some("s1")).unwrap().unwrap().original.as_deref(), Some("legacy"));
    store.rotate_key("agent:agnes").unwrap();
    assert_eq!(store.conn.lock().unwrap().query_row("SELECT aead_version FROM redaction_mappings", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    assert_eq!(store.lookup_mapping("old", "agnes", Some("s1")).unwrap().unwrap().original.as_deref(), Some("legacy"));
}

#[test]
fn aad_encoding_is_unambiguous() {
    let aad = |token, agent| row_aad(1, token, agent, "", "EMAIL", "r", "owner", false, 1, "", false).unwrap();
    assert_ne!(aad("ab", "c"), aad("a", "bc"));
}

#[test]
fn repeated_identical_original_renews_expiry_without_replacing_identity() {
    let tmp = TempDir::new().unwrap();
    let store = VaultStore::in_memory(tmp.path().into()).unwrap();
    insert(&store, "first", "one");
    store.conn.lock().unwrap().execute("UPDATE redaction_mappings SET expires_at=1,expired_marker=1,reveal_count=3", []).unwrap();
    store.insert_mapping("first", "one", "agnes", Some("s1"), "EMAIL", "another-rule",
        &RestoreScope::Owner, false, 24).unwrap();
    let entry = store.lookup_mapping("first", "agnes", Some("s1")).unwrap().unwrap();
    assert_eq!(entry.original.as_deref(), Some("one"));
    assert_eq!(entry.rule_id, "email");
    assert_eq!(entry.reveal_count, 3);
}

#[test]
fn v3_migration_failure_rolls_back_aead_column_and_version() {
    let conn = Connection::open_in_memory().unwrap();
    schema::init_schema(&conn).unwrap();
    conn.execute_batch("ALTER TABLE redaction_mappings DROP COLUMN aead_version;
        UPDATE vault_meta SET value='3' WHERE key='schema_version';").unwrap();
    assert!(schema::migrate(&conn).is_err());
    assert_eq!(schema::current_version(&conn).unwrap(), 3);
    assert_eq!(conn.query_row("SELECT count(*) FROM pragma_table_info('redaction_mappings')
        WHERE name='aead_version'", [], |row| row.get::<_, i64>(0)).unwrap(), 0);
}
