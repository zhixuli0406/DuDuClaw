//! Vault SQLite schema + migration.

use rusqlite::{Connection, Transaction, TransactionBehavior};

use crate::error::{RedactionError, Result};

/// Current schema version. Bump and add a migration branch in
/// [`migrate`] whenever the table layout changes.
///
/// v2: the primary key became the composite `(token, agent_id, session_id)`
/// so that distinct `(agent, session)` entries can never clobber one another
/// via `INSERT OR REPLACE` — even if two values produce a colliding token
/// hash. `session_id` is `NOT NULL DEFAULT ''` because SQLite treats NULLs
/// as distinct in a PRIMARY KEY (which would allow duplicate cross-session
/// rows); the store normalises `None` ↔ `''` at its boundary.
/// v3: additive key-generation and token-scope columns, user-supplied
/// provenance, and a rotation journal. Existing ciphertext is not rewritten.
/// v4: authenticated row context and permanent collision tombstones.
/// v5: user-input provenance binds sender and conversation incarnation.
pub const SCHEMA_VERSION: i32 = 5;

const INIT_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS redaction_mappings (
    token            TEXT NOT NULL,
    original_enc     BLOB NOT NULL,
    category         TEXT NOT NULL,
    rule_id          TEXT NOT NULL,
    agent_id         TEXT NOT NULL,
    session_id       TEXT NOT NULL DEFAULT '',
    restore_scope    TEXT NOT NULL,
    cross_session    INTEGER NOT NULL DEFAULT 0,
    created_at       INTEGER NOT NULL,
    expires_at       INTEGER NOT NULL,
    reveal_count     INTEGER NOT NULL DEFAULT 0,
    last_reveal_at   INTEGER,
    expired_marker   INTEGER NOT NULL DEFAULT 0,
    key_gen          INTEGER NOT NULL DEFAULT 0,
    token_scope      TEXT NOT NULL DEFAULT '',
    aead_version     INTEGER NOT NULL DEFAULT 0,
    ambiguous        INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (token, agent_id, session_id)
);

CREATE INDEX IF NOT EXISTS idx_session ON redaction_mappings(agent_id, session_id);
CREATE INDEX IF NOT EXISTS idx_token ON redaction_mappings(token);
CREATE INDEX IF NOT EXISTS idx_expires ON redaction_mappings(expires_at);
CREATE INDEX IF NOT EXISTS idx_category ON redaction_mappings(category);

CREATE TABLE IF NOT EXISTS vault_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS user_supplied (
    token TEXT NOT NULL, agent_id TEXT NOT NULL, session_id TEXT NOT NULL,
    principal_id TEXT NOT NULL DEFAULT '', conversation_incarnation TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL,
    PRIMARY KEY (token, agent_id, session_id, principal_id, conversation_incarnation)
);

CREATE TABLE IF NOT EXISTS key_rotation (
    subject TEXT PRIMARY KEY, next_gen INTEGER NOT NULL, started_at INTEGER NOT NULL
);
"#;

/// Initialise a fresh vault. Existing vaults must go through [`migrate`].
pub fn init_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(INIT_SQL)?;
    let now = chrono::Utc::now().timestamp().to_string();
    let version = SCHEMA_VERSION.to_string();
    conn.execute(
        "INSERT OR IGNORE INTO vault_meta(key, value) VALUES (?1, ?2)",
        rusqlite::params!["schema_version", &version],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO vault_meta(key, value) VALUES (?1, ?2)",
        rusqlite::params!["created_at", &now],
    )?;
    Ok(())
}

/// Read the current schema version from the meta table. Returns 0 for a
/// freshly created file with no meta rows.
pub fn current_version(conn: &Connection) -> Result<i32> {
    let v: rusqlite::Result<String> = conn.query_row(
        "SELECT value FROM vault_meta WHERE key = 'schema_version'",
        [],
        |row| row.get(0),
    );
    match v {
        Ok(s) => s.parse().map_err(|_| RedactionError::vault("invalid schema version")),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(0),
        Err(e) => Err(e.into()),
    }
}

/// Run all pending migrations.
///
/// The v1 schema used `token` alone as the primary key, so two distinct
/// `(agent, session)` entries that produced a colliding token hash could
/// clobber each other via `INSERT OR REPLACE`. v2 widens the primary key to
/// `(token, agent_id, session_id)`. Because `CREATE TABLE IF NOT EXISTS`
/// cannot alter an existing table's primary key, and there is no row-level
/// migration framework here, an existing v1 table is rebuilt: vault rows are
/// ephemeral, TTL-bounded token↔PII mappings, so dropping and recreating the
/// table (losing in-flight mappings, which would simply be re-created on the
/// next redaction) retains the released migration behavior. This is permitted
/// only for the exact v1 layout shipped in v1.14.0 (v1.22.0 shipped schema v2).
/// v2 to v3 only appends columns and creates auxiliary tables in one
/// transaction; mapping rows, ciphertext, counters and indexes are retained.
pub fn migrate(conn: &Connection) -> Result<()> {
    // Serialize concurrent gateway/MCP opens before reading the version.
    // Any failed DDL or validation rolls back both schema and version.
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let existing = table_exists(&tx, "redaction_mappings")?;
    if !existing && table_exists(&tx, "vault_meta")? {
        return Err(RedactionError::vault("vault mapping table missing; administrator recovery required"));
    }
    let version = if existing { current_version(&tx)? } else { 0 };
    if existing && !(1..=SCHEMA_VERSION).contains(&version) {
        return Err(RedactionError::vault("unsupported schema version"));
    }
    if existing && version < SCHEMA_VERSION {
        validate_legacy_shape(&tx, version)?;
    }

    // Pre-v2 table with the legacy single-column primary key: rebuild it.
    if existing && version < 2 {
        tx.execute_batch(
            "DROP TABLE IF EXISTS redaction_mappings;
             DELETE FROM vault_meta WHERE key = 'schema_version';",
        )?;
    }

    let legacy_provenance = existing && version < 5 && table_exists(&tx, "user_supplied")?;
    init_schema(&tx)?;
    if existing && version == 2 {
        tx.execute_batch(
            "ALTER TABLE redaction_mappings ADD COLUMN key_gen INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE redaction_mappings ADD COLUMN token_scope TEXT NOT NULL DEFAULT '';",
        )?;
    }
    if existing && (2..=3).contains(&version) {
        tx.execute_batch(
            "ALTER TABLE redaction_mappings ADD COLUMN aead_version INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE redaction_mappings ADD COLUMN ambiguous INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    if legacy_provenance {
        tx.execute_batch("ALTER TABLE user_supplied RENAME TO user_supplied_v4;
            CREATE TABLE user_supplied (
                token TEXT NOT NULL, agent_id TEXT NOT NULL, session_id TEXT NOT NULL,
                principal_id TEXT NOT NULL DEFAULT '', conversation_incarnation TEXT NOT NULL DEFAULT '',
                created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL,
                PRIMARY KEY (token, agent_id, session_id, principal_id, conversation_incarnation));
            INSERT INTO user_supplied(token, agent_id, session_id, created_at, expires_at)
                SELECT token, agent_id, session_id, created_at, expires_at FROM user_supplied_v4;
            DROP TABLE user_supplied_v4;")?;
    }
    // Refuse incomplete schemas instead of opening a partially usable vault.
    tx.prepare("SELECT token, original_enc, category, rule_id, agent_id, session_id,
        restore_scope, cross_session, created_at, expires_at, reveal_count,
        last_reveal_at, expired_marker, key_gen, token_scope, aead_version, ambiguous FROM redaction_mappings LIMIT 0")?;
    tx.prepare("SELECT token, agent_id, session_id, principal_id, conversation_incarnation, created_at, expires_at FROM user_supplied LIMIT 0")?;
    tx.prepare("SELECT subject, next_gen, started_at FROM key_rotation LIMIT 0")?;
    tx.execute(
        "UPDATE vault_meta SET value = ?1 WHERE key = 'schema_version'",
        [SCHEMA_VERSION.to_string()],
    )?;
    tx.commit()?;
    Ok(())
}

/// Metadata is untrusted: a version downgrade must never authorize a rebuild.
/// Compare all PRAGMA column attributes, including PK position and defaults.
fn validate_legacy_shape(conn: &Connection, version: i32) -> Result<()> {
    let mut expected = vec![
        ("token", "TEXT", 1, None, 1),
        ("original_enc", "BLOB", 1, None, 0),
        ("category", "TEXT", 1, None, 0),
        ("rule_id", "TEXT", 1, None, 0),
        ("agent_id", "TEXT", 1, None, 2),
        ("session_id", "TEXT", 1, Some("''"), 3),
        ("restore_scope", "TEXT", 1, None, 0),
        ("cross_session", "INTEGER", 1, Some("0"), 0),
        ("created_at", "INTEGER", 1, None, 0),
        ("expires_at", "INTEGER", 1, None, 0),
        ("reveal_count", "INTEGER", 1, Some("0"), 0),
        ("last_reveal_at", "INTEGER", 0, None, 0),
        ("expired_marker", "INTEGER", 1, Some("0"), 0),
    ];
    if version == 1 {
        expected[0] = ("token", "TEXT", 0, None, 1);
        expected[4] = ("agent_id", "TEXT", 1, None, 0);
        expected[5] = ("session_id", "TEXT", 0, None, 0);
    } else if version >= 3 {
        expected.push(("key_gen", "INTEGER", 1, Some("0"), 0));
        expected.push(("token_scope", "TEXT", 1, Some("''"), 0));
    }
    if version >= 4 {
        expected.push(("aead_version", "INTEGER", 1, Some("0"), 0));
        expected.push(("ambiguous", "INTEGER", 1, Some("0"), 0));
    }
    let columns = conn.prepare("PRAGMA table_info(redaction_mappings)")?
        .query_map([], |row| Ok((row.get::<_, String>(1)?, row.get::<_, String>(2)?,
            row.get::<_, i32>(3)?, row.get::<_, Option<String>>(4)?, row.get::<_, i32>(5)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if columns.len() != expected.len() || columns.iter().zip(&expected).any(|(actual, expected)|
        (actual.0.as_str(), actual.1.as_str(), actual.2, actual.3.as_deref(), actual.4) != *expected)
    {
        return Err(RedactionError::vault("schema version does not match table shape"));
    }
    if version == 1 {
        if table_exists(conn, "user_supplied")? || table_exists(conn, "key_rotation")? {
            return Err(RedactionError::vault("newer tables in legacy vault"));
        }
        let indexes = conn.prepare("PRAGMA index_list(redaction_mappings)")?
            .query_map([], |row| Ok((row.get::<_, String>(1)?, row.get::<_, i32>(2)?,
                row.get::<_, String>(3)?, row.get::<_, i32>(4)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if indexes.len() != 4 { return Err(RedactionError::vault("invalid legacy indexes")); }
        for (name, unique, origin, partial) in indexes {
            let (expected_columns, expected_unique, expected_origin) = match name.as_str() {
                "sqlite_autoindex_redaction_mappings_1" => (vec!["token"], 1, "pk"),
                "idx_session" => (vec!["agent_id", "session_id"], 0, "c"),
                "idx_expires" => (vec!["expires_at"], 0, "c"),
                "idx_category" => (vec!["category"], 0, "c"),
                _ => return Err(RedactionError::vault("invalid legacy index")),
            };
            let columns = conn.prepare("SELECT name FROM pragma_index_info(?1) ORDER BY seqno")?
                .query_map([name], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if columns != expected_columns || unique != expected_unique
                || origin != expected_origin || partial != 0
            { return Err(RedactionError::vault("invalid legacy index shape")); }
        }
    }
    Ok(())
}

/// Whether a table of the given name exists in the connection.
fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name = ?1",
        rusqlite::params![name],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_creates_tables() {
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();

        let cnt: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('redaction_mappings','vault_meta','user_supplied','key_rotation')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(cnt, 4);
    }

    #[test]
    fn version_meta_is_set() {
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();
        assert_eq!(current_version(&conn).unwrap(), SCHEMA_VERSION);
    }

    #[test]
    fn migrate_is_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        assert_eq!(current_version(&conn).unwrap(), SCHEMA_VERSION);
    }

    #[test]
    fn v4_upgrade_retains_mappings_and_legacy_provenance_without_authority() {
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();
        conn.execute_batch("DROP TABLE user_supplied;
            CREATE TABLE user_supplied(token TEXT NOT NULL, agent_id TEXT NOT NULL, session_id TEXT NOT NULL,
                created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, PRIMARY KEY(token,agent_id,session_id));
            INSERT INTO user_supplied VALUES ('token','agnes','s1',10,9999999999);
            INSERT INTO redaction_mappings(token,original_enc,category,rule_id,agent_id,session_id,
                restore_scope,created_at,expires_at) VALUES ('token',X'010203','EMAIL','r','agnes','s1','owner',10,9999999999);
            UPDATE vault_meta SET value='4' WHERE key='schema_version';").unwrap();
        migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        assert_eq!(current_version(&conn).unwrap(), SCHEMA_VERSION);
        let encrypted: Vec<u8> = conn.query_row("SELECT original_enc FROM redaction_mappings", [], |r| r.get(0)).unwrap();
        assert_eq!(encrypted, vec![1,2,3]);
        let legacy: (String,String,i64) = conn.query_row(
            "SELECT principal_id,conversation_incarnation,expires_at FROM user_supplied", [],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
        assert_eq!(legacy, (String::new(), String::new(), 9999999999));
        let keys: i64 = conn.query_row("SELECT COUNT(*) FROM pragma_table_info('user_supplied') WHERE pk>0", [], |r| r.get(0)).unwrap();
        assert_eq!(keys, 5);
    }

    fn legacy_v1() -> Connection {
        // Simulate a pre-v2 DB: single-column `token` primary key + v1 meta.
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE redaction_mappings (
                token TEXT PRIMARY KEY,
                original_enc BLOB NOT NULL,
                category TEXT NOT NULL,
                rule_id TEXT NOT NULL,
                agent_id TEXT NOT NULL,
                session_id TEXT,
                restore_scope TEXT NOT NULL,
                cross_session INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL,
                reveal_count INTEGER NOT NULL DEFAULT 0,
                last_reveal_at INTEGER,
                expired_marker INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE vault_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE INDEX idx_session ON redaction_mappings(agent_id, session_id);
            CREATE INDEX idx_expires ON redaction_mappings(expires_at);
            CREATE INDEX idx_category ON redaction_mappings(category);
            INSERT INTO vault_meta(key, value) VALUES ('schema_version', '1');
            "#,
        )
        .unwrap();
        conn
    }

    #[test]
    fn migrate_rebuilds_legacy_v1_table() {
        let conn = legacy_v1();
        migrate(&conn).unwrap();

        // The primary key is the composite form and all migrations ran.
        assert_eq!(current_version(&conn).unwrap(), SCHEMA_VERSION);
        let pk_cols: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('redaction_mappings') WHERE pk > 0",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(pk_cols, 3, "composite PK must span 3 columns");
    }

    #[test]
    fn legacy_rebuild_requires_exact_columns_primary_key_and_indexes() {
        for mutation in [
            "ALTER TABLE redaction_mappings ADD COLUMN key_gen INTEGER NOT NULL DEFAULT 0",
            "ALTER TABLE redaction_mappings ADD COLUMN ambiguous INTEGER NOT NULL DEFAULT 0",
            "DROP INDEX idx_session",
            "DROP INDEX idx_session; CREATE INDEX idx_session ON redaction_mappings(session_id,agent_id)",
            "DROP INDEX idx_category; CREATE UNIQUE INDEX idx_category ON redaction_mappings(category)",
            "DROP INDEX idx_category; CREATE INDEX idx_category ON redaction_mappings(category) WHERE expired_marker=0",
            "CREATE INDEX extra_index ON redaction_mappings(rule_id)",
            "CREATE TABLE key_rotation(subject TEXT PRIMARY KEY)",
            // Same column names, but the composite PK proves this is not v1.
            "ALTER TABLE redaction_mappings RENAME TO saved;
             CREATE TABLE redaction_mappings (
                token TEXT NOT NULL, original_enc BLOB NOT NULL, category TEXT NOT NULL,
                rule_id TEXT NOT NULL, agent_id TEXT NOT NULL, session_id TEXT NOT NULL DEFAULT '',
                restore_scope TEXT NOT NULL, cross_session INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL,
                reveal_count INTEGER NOT NULL DEFAULT 0, last_reveal_at INTEGER,
                expired_marker INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(token,agent_id,session_id));
             INSERT INTO redaction_mappings SELECT * FROM saved; DROP TABLE saved;",
        ] {
            let conn = legacy_v1();
            conn.execute("INSERT INTO redaction_mappings(token,original_enc,category,rule_id,
                agent_id,session_id,restore_scope,created_at,expires_at)
                VALUES('old',x'010203','EMAIL','r','agnes','s1','\"owner\"',1,2)", []).unwrap();
            conn.execute_batch(mutation).unwrap();
            assert!(migrate(&conn).is_err(), "{mutation}");
            assert_eq!(current_version(&conn).unwrap(), 1);
            assert_eq!(conn.query_row("SELECT original_enc FROM redaction_mappings WHERE token='old'",
                [], |r| r.get::<_, Vec<u8>>(0)).unwrap(), vec![1, 2, 3]);
        }
    }
}
