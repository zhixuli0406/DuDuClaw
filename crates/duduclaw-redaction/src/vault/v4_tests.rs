//! Regression coverage for first-use evidence, authenticated rows and collisions.
use super::*;
use tempfile::TempDir;

fn insert(store: &VaultStore, token: &str, original: &str) {
    store.insert_mapping(token, original, "agnes", Some("s1"), "EMAIL", "email",
        &RestoreScope::Owner, false, 24).unwrap();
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
        if missing != "key" {
            std::fs::remove_file(&db).unwrap();
            assert!(store.agent_key("new-agent").is_err());
        }
        drop(store);
        if missing != "key" {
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
fn v3_migration_preserves_empty_aad_and_upgrades_on_rotation() {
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
