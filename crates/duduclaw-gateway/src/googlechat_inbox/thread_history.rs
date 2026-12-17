//! Public thread references stay independent of each member's local session.
use super::{Inbox, parse_message_resource_name};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::Value;
use sha2::{Digest, Sha256};

const THREAD_LIMIT: i64 = 32;
const TOTAL_LIMIT: i64 = 8_192;

#[derive(Clone)]
pub(crate) struct Scope {
    key: String,
    lease_name: String,
    space: String,
    thread: String,
}

impl Scope {
    pub(crate) fn new(account: &str, conversation: &str, employee: &str) -> Option<Self> {
        if account.is_empty() || account.len() > 320 || !duduclaw_core::is_valid_agent_id(employee)
        {
            return None;
        }
        let thread = crate::googlechat_conversation::thread_from_session(conversation)?;
        let space = crate::googlechat_conversation::space_from_session(conversation)?
            .strip_prefix("spaces/")?;
        let identity = serde_json::json!(["googlechat-thread-v1", account, conversation, employee]);
        let key = hex::encode(Sha256::digest(identity.to_string().as_bytes()));
        // The receipts are per app. Apps routing to the same local session
        // must also serialize its reset effects with each other.
        let session = serde_json::json!([conversation, employee]);
        let digest = hex::encode(Sha256::digest(session.to_string().as_bytes()));
        let lease_name = format!("googlechat-thread-turn-{digest}.lock");
        Some(Self {
            key,
            lease_name,
            space: space.into(),
            thread: thread.into(),
        })
    }

    pub(crate) fn turn_lease(
        &self,
        home: &std::path::Path,
        wait: std::time::Duration,
    ) -> std::io::Result<duduclaw_core::fs_lock::FileLockGuard> {
        // The existing authority namespace keeps local lock identities out
        // of archives, migration and restore. Its contents are host-local.
        const LOCK_DIRECTORY: &str = ".google-authority";
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let directory = duduclaw_core::trusted_home::TrustedHome::resolve(home)?
                .child_directory(LOCK_DIRECTORY, true)?;
            let flags = libc::O_RDWR | libc::O_CREAT;
            let file = directory.open_file(&self.lease_name, flags)?;
            let lease = duduclaw_core::fs_lock::lock_handle_within(file, wait)?;
            let linked = directory
                .open_file(&self.lease_name, libc::O_RDWR)?
                .metadata()?;
            let locked = lease.file().metadata()?;
            if (linked.dev(), linked.ino()) != (locked.dev(), locked.ino()) {
                return Err(std::io::Error::other("Google Chat turn lock was replaced"));
            }
            Ok(lease)
        }
        #[cfg(windows)]
        {
            let directory =
                duduclaw_core::windows_private_state::SecureDirectory::open(home, LOCK_DIRECTORY)?;
            let file = directory.open_lock(&self.lease_name)?;
            duduclaw_core::fs_lock::lock_handle_within(file, wait)
        }
    }

    fn owns_reference(&self, name: &str) -> bool {
        parse_message_resource_name(name).is_some_and(|(space, _)| space == self.space)
    }

    pub(crate) fn verified_text<'a>(&self, receipt: &Receipt, body: &'a Value) -> Option<&'a str> {
        let expected_sender = match receipt.author {
            Author::Member => "HUMAN",
            Author::Employee => "BOT",
        };
        if !self.owns_reference(&receipt.name)
            || body.get("name").and_then(Value::as_str) != Some(receipt.name.as_str())
            || body.pointer("/thread/name").and_then(Value::as_str) != Some(self.thread.as_str())
            || body.pointer("/sender/type").and_then(Value::as_str) != Some(expected_sender)
            || !crate::googlechat_conversation::is_public_message(body)
        {
            return None;
        }
        body.get("text")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Author {
    Member,
    Employee,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Receipt {
    pub(crate) name: String,
    pub(crate) author: Author,
}

pub(crate) struct ThreadSnapshot {
    pub(crate) cutoff: Option<i64>,
    pub(crate) receipts: Vec<Receipt>,
}

impl Author {
    fn as_str(self) -> &'static str {
        match self {
            Self::Member => "member",
            Self::Employee => "employee",
        }
    }
}

pub(super) fn initialize(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS thread_message_receipts (
            id INTEGER PRIMARY KEY,
            scope TEXT NOT NULL,
            message_name TEXT NOT NULL,
            author TEXT NOT NULL CHECK (author IN ('member', 'employee')),
            UNIQUE (scope, message_name)
        );
        CREATE INDEX IF NOT EXISTS thread_message_receipts_scope_order
            ON thread_message_receipts(scope, id DESC);
        CREATE TABLE IF NOT EXISTS thread_message_resets (
            scope TEXT PRIMARY KEY,
            cutoff INTEGER NOT NULL
        );",
    )
}

fn read_cutoff(conn: &Connection, scope: &Scope) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT cutoff FROM thread_message_resets WHERE scope=?1",
        [&scope.key],
        |row| row.get(0),
    )
    .optional()
}

pub(crate) fn started_after_reset(started: Option<i64>, cutoff: Option<i64>) -> bool {
    cutoff.is_none_or(|cutoff| started.is_some_and(|started| started > cutoff))
}

impl Inbox {
    pub(crate) fn thread_messages(
        &self,
        scope: &Scope,
        current: &str,
    ) -> Result<ThreadSnapshot, String> {
        self.placeholder_access(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Deferred)?;
            let cutoff = read_cutoff(&tx, scope)?;
            let mut statement = tx.prepare(
                "SELECT message_name, author FROM thread_message_receipts
                  WHERE scope=?1 AND message_name<>?2
                  ORDER BY id DESC LIMIT ?3",
            )?;
            let rows = statement.query_map(params![scope.key, current, THREAD_LIMIT], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut receipts = Vec::new();
            for row in rows {
                let (name, role) = row?;
                if !scope.owns_reference(&name) {
                    continue;
                }
                let author = match role.as_str() {
                    "member" => Author::Member,
                    "employee" => Author::Employee,
                    _ => continue,
                };
                receipts.push(Receipt { name, author });
            }
            drop(statement);
            tx.commit()?;
            Ok(ThreadSnapshot { cutoff, receipts })
        })
    }

    pub(crate) fn thread_cutoff(&self, scope: &Scope) -> Result<Option<i64>, String> {
        self.placeholder_access(|conn| read_cutoff(conn, scope))
    }

    pub(crate) fn reset_thread_history(
        &self,
        scope: &Scope,
        cutoff: i64,
        started: Option<i64>,
    ) -> Result<(), String> {
        self.placeholder_access(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            if !started_after_reset(started, read_cutoff(&tx, scope)?) {
                return Err(rusqlite::Error::InvalidQuery);
            }
            tx.execute(
                "INSERT INTO thread_message_resets(scope, cutoff) VALUES(?1, ?2)
                 ON CONFLICT(scope) DO UPDATE SET cutoff=MAX(cutoff, excluded.cutoff)",
                params![scope.key, cutoff],
            )?;
            tx.execute(
                "DELETE FROM thread_message_receipts WHERE scope=?1",
                [&scope.key],
            )?;
            tx.commit()
        })
    }

    pub(crate) fn record_thread_message(
        &self,
        scope: &Scope,
        author: Author,
        name: &str,
        started: Option<i64>,
    ) -> Result<(), String> {
        if !scope.owns_reference(name) {
            return Err("Google Chat history reference does not match space".into());
        }
        self.placeholder_access(|conn| {
            insert(
                conn,
                scope,
                author,
                name,
                started,
                THREAD_LIMIT,
                TOTAL_LIMIT,
            )
        })
    }
}

fn insert(
    conn: &Connection,
    scope: &Scope,
    author: Author,
    name: &str,
    started: Option<i64>,
    thread_limit: i64,
    total_limit: i64,
) -> rusqlite::Result<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if !started_after_reset(started, read_cutoff(&tx, scope)?) {
        return Ok(());
    }
    tx.execute(
        "INSERT INTO thread_message_receipts(scope, message_name, author) VALUES(?1, ?2, ?3)
         ON CONFLICT(scope, message_name) DO NOTHING",
        params![scope.key, name, author.as_str()],
    )?;
    tx.execute(
        "DELETE FROM thread_message_receipts WHERE scope = ?1 AND id <=
            (SELECT id FROM thread_message_receipts WHERE scope = ?1 ORDER BY id DESC LIMIT 1 OFFSET ?2)",
        params![scope.key, thread_limit],
    )?;
    tx.execute(
        "DELETE FROM thread_message_receipts WHERE id <=
            (SELECT id FROM thread_message_receipts ORDER BY id DESC LIMIT 1 OFFSET ?1)",
        [total_limit],
    )?;
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_turn_lease_fences_a_second_process_until_drop() {
        const TEST_NAME: &str = "googlechat_inbox::thread_history::tests::thread_turn_lease_fences_a_second_process_until_drop";
        const CONTENDER_HOME: &str = "DUDUCLAW_TEST_GCHAT_LEASE_HOME";
        const CONTENDER_THREAD: &str = "DUDUCLAW_TEST_GCHAT_LEASE_THREAD";
        const EXPECT_BUSY: &str = "DUDUCLAW_TEST_GCHAT_LEASE_BUSY";
        let scope = |app, thread| {
            Scope::new(
                app,
                &format!("googlechat:spaces/S:thread:spaces/S/threads/{thread}"),
                "employee",
            )
            .unwrap()
        };
        if let Some(home) = std::env::var_os(CONTENDER_HOME) {
            let thread = std::env::var(CONTENDER_THREAD).unwrap();
            let lease = scope("app@example.test", thread.as_str())
                .turn_lease(std::path::Path::new(&home), std::time::Duration::ZERO);
            assert_eq!(lease.is_err(), std::env::var_os(EXPECT_BUSY).is_some());
            return;
        }
        let home = tempfile::tempdir().unwrap();
        let first = scope("app@example.test", "T23");
        let second = scope("app@example.test", "T51");
        // These used to collide in the first three hex digits.
        assert!(first.lease_name.starts_with("googlechat-thread-turn-c87"));
        assert!(second.lease_name.starts_with("googlechat-thread-turn-c87"));
        assert_ne!(first.lease_name, second.lease_name);
        assert_eq!(
            first.lease_name,
            scope("another@example.test", "T23").lease_name
        );
        let contend = |thread, busy| {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", TEST_NAME, "--quiet"])
                .env(CONTENDER_HOME, home.path())
                .env(CONTENDER_THREAD, thread)
                .env_remove(EXPECT_BUSY);
            if busy {
                child.env(EXPECT_BUSY, "1");
            }
            let output = child.output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        };
        let first_lease = first
            .turn_lease(home.path(), std::time::Duration::ZERO)
            .unwrap();
        contend("T23", true);
        contend("T51", false);
        drop(first_lease);
        let second_lease = second
            .turn_lease(home.path(), std::time::Duration::ZERO)
            .unwrap();
        contend("T23", false);
        contend("T51", true);
        drop(second_lease);
        contend("T51", false);
    }

    const THREAD: &str = "googlechat:spaces/ROOM:thread:spaces/ROOM/threads/topic";

    fn names(conn: &Connection, scope: &Scope) -> Vec<(String, String)> {
        conn.prepare(
            "SELECT message_name, author FROM thread_message_receipts WHERE scope=?1 ORDER BY id",
        )
        .unwrap()
        .query_map([&scope.key], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    #[test]
    fn rm246_thread_replay_checks_provider_resource_thread_author_and_visibility() {
        let scope = Scope::new("app@test.invalid", THREAD, "worker").unwrap();
        let receipt = Receipt {
            name: "spaces/ROOM/messages/receipt".into(),
            author: Author::Member,
        };
        let body = serde_json::json!({
            "name": receipt.name, "thread": {"name": "spaces/ROOM/threads/topic"},
            "sender": {"type": "HUMAN"}, "text": "Public text"
        });
        assert_eq!(scope.verified_text(&receipt, &body), Some("Public text"));
        for (coordinate, bad) in [
            ("/name", serde_json::json!("spaces/ROOM/messages/another")),
            (
                "/thread/name",
                serde_json::json!("spaces/ROOM/threads/another"),
            ),
            ("/sender/type", serde_json::json!("BOT")),
            ("/text", serde_json::json!(" ")),
        ] {
            let mut invalid = body.clone();
            *invalid.pointer_mut(coordinate).unwrap() = bad;
            assert_eq!(
                scope.verified_text(&receipt, &invalid),
                None,
                "{coordinate}"
            );
        }
        for (field, value) in [
            (
                "privateMessageViewer",
                serde_json::json!({"name":"users/123"}),
            ),
            ("deletionMetadata", serde_json::json!({})),
            ("deleteTime", serde_json::json!("2026-12-16T00:00:00Z")),
        ] {
            let mut invalid = body.clone();
            invalid[field] = value;
            assert_eq!(scope.verified_text(&receipt, &invalid), None, "{field}");
        }
    }

    #[test]
    fn rm246_thread_history_receipts_isolate_app_thread_and_employee() {
        let home = tempfile::tempdir().unwrap();
        let primary = Scope::new("app@test.invalid", THREAD, "worker").unwrap();
        let another_app = Scope::new("another@test.invalid", THREAD, "worker").unwrap();
        let another_thread = Scope::new(
            "app@test.invalid",
            &THREAD.replace("topic", "next"),
            "worker",
        )
        .unwrap();
        let another_worker = Scope::new("app@test.invalid", THREAD, "sales").unwrap();
        let original = "spaces/ROOM/messages/receipt";
        let sent = "spaces/ROOM/messages/final";
        {
            let store = Inbox::open(home.path()).unwrap();
            store
                .record_thread_message(&primary, Author::Member, original, None)
                .unwrap();
            store
                .record_thread_message(&primary, Author::Employee, sent, None)
                .unwrap();
            store
                .record_thread_message(&primary, Author::Employee, original, None)
                .unwrap();
            store
                .record_thread_message(&another_app, Author::Member, original, None)
                .unwrap();
            assert!(
                store
                    .record_thread_message(
                        &primary,
                        Author::Member,
                        "spaces/OTHER/messages/receipt",
                        None,
                    )
                    .is_err()
            );
            assert!(
                store
                    .record_thread_message(&primary, Author::Member, "message text", None)
                    .is_err()
            );
        }
        let store = Inbox::open(home.path()).unwrap();
        assert_eq!(
            store.thread_messages(&primary, original).unwrap().receipts,
            vec![Receipt {
                name: sent.into(),
                author: Author::Employee
            }],
        );
        let conn = store.conn.lock().unwrap();
        assert_eq!(
            names(&conn, &primary),
            vec![
                (original.into(), "member".into()),
                (sent.into(), "employee".into())
            ]
        );
        assert_eq!(
            names(&conn, &another_app),
            vec![(original.into(), "member".into())]
        );
        assert!(names(&conn, &another_thread).is_empty());
        assert!(names(&conn, &another_worker).is_empty());
    }

    #[test]
    fn rm246_thread_history_receipt_caps_preserve_newest_without_evicting_deduplication() {
        let home = tempfile::tempdir().unwrap();
        let store = Inbox::open(home.path()).unwrap();
        let a = Scope::new("app@test.invalid", THREAD, "worker").unwrap();
        let b = Scope::new("app@test.invalid", THREAD, "sales").unwrap();
        store
            .persist("stream", "notification", "reference")
            .unwrap();
        {
            let conn = store.conn.lock().unwrap();
            for (scope, id) in [
                (&a, "old"),
                (&a, "first"),
                (&a, "second"),
                (&b, "third"),
                (&b, "fourth"),
            ] {
                insert(
                    &conn,
                    scope,
                    Author::Member,
                    &format!("spaces/ROOM/messages/{id}"),
                    None,
                    2,
                    3,
                )
                .unwrap();
            }
            assert_eq!(
                names(&conn, &a),
                vec![("spaces/ROOM/messages/second".into(), "member".into())]
            );
            assert_eq!(names(&conn, &b).len(), 2);
        }
        assert!(store.contains("stream", "notification").unwrap());
    }

    #[test]
    fn rm246_reset_clears_only_its_thread_and_refuses_late_receipts_and_duplicate_resets() {
        let home = tempfile::tempdir().unwrap();
        let a = Scope::new("app@test.invalid", THREAD, "worker").unwrap();
        let b = Scope::new("app@test.invalid", THREAD, "sales").unwrap();
        let old = "spaces/ROOM/messages/old";
        let new = "spaces/ROOM/messages/new";
        {
            let store = Inbox::open(home.path()).unwrap();
            store
                .record_thread_message(&a, Author::Member, old, Some(100))
                .unwrap();
            store
                .record_thread_message(&b, Author::Member, old, Some(100))
                .unwrap();
            assert_eq!(store.thread_messages(&a, "").unwrap().cutoff, None);
            store.reset_thread_history(&a, 200, Some(199)).unwrap();
        }
        let store = Inbox::open(home.path()).unwrap();
        assert_eq!(store.thread_cutoff(&a).unwrap(), Some(200));
        assert!(store.thread_messages(&a, "").unwrap().receipts.is_empty());
        for stale in [Some(100), Some(200), None] {
            store
                .record_thread_message(&a, Author::Employee, old, stale)
                .unwrap();
        }
        assert!(store.thread_messages(&a, "").unwrap().receipts.is_empty());
        store
            .record_thread_message(&a, Author::Member, new, Some(201))
            .unwrap();
        assert!(store.reset_thread_history(&a, 300, Some(199)).is_err());
        assert_eq!(store.thread_messages(&a, "").unwrap().receipts[0].name, new);
        assert_eq!(store.thread_messages(&b, "").unwrap().receipts[0].name, old);
    }
}
