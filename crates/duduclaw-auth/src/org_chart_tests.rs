use super::*;

fn fixture() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE users(id TEXT PRIMARY KEY, display_name TEXT,
        email TEXT, role TEXT, department TEXT, manager_user_id TEXT, status TEXT, avatar_agent_id TEXT);
        CREATE TABLE isolation_personal_agents(agent_name TEXT PRIMARY KEY, owner_user_id TEXT);
        CREATE TABLE user_agent_bindings(user_id TEXT, agent_name TEXT, access_level TEXT);
        CREATE TABLE member_self_created_agents(agent_name TEXT PRIMARY KEY, deleted_at TEXT, owner_user_id TEXT);
        INSERT INTO users VALUES('self', '本人🐾', 'private@test.invalid', 'employee', 'sales', 'boss', 'active', 'avatar');
        INSERT INTO users VALUES('boss', '主管', 'boss@test.invalid', 'manager', 'other', NULL, 'suspended', NULL);
        INSERT INTO users VALUES('gone', '離職', 'gone@test.invalid', 'employee', NULL, NULL, 'offboarded', NULL);
        INSERT INTO isolation_personal_agents VALUES('avatar', 'self'), ('personal', 'boss');
        INSERT INTO user_agent_bindings VALUES('self', 'avatar', 'owner');
        INSERT INTO member_self_created_agents VALUES('sc-live', NULL, 'self'), ('sc-deleted', 'yesterday', 'boss');")
        .unwrap();
    conn
}

#[test]
fn org_chart_people_projection_has_exactly_six_fields_and_no_status_or_email() {
    let conn = fixture();
    let people = chart_people(&conn).unwrap();
    assert_eq!(people.len(), 1);
    assert!(!people.iter().any(|p| p.id == "gone"));
    assert!(!people.iter().any(|p| p.id == "boss"));
    let person = people.iter().find(|p| p.id == "self").unwrap();
    assert_eq!(person.display_name, "本人🐾");
    assert_eq!(person.department.as_deref(), Some("sales"));
    assert_eq!(person.manager_id.as_deref(), Some("boss"));

    let dto = ChartPerson { id: person.id.clone(), display_name: person.display_name.clone(),
        role: person.role, department: person.department.clone(), manager_id: person.manager_id.clone(), is_self: true };
    let value = serde_json::to_value(&dto).unwrap();
    let keys: BTreeSet<_> = value.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, BTreeSet::from(["id", "display_name", "role", "department", "manager_id", "is_self"]));
    assert!(!serde_json::to_string(&dto).unwrap().contains("email"));
    assert!(!serde_json::to_string(&dto).unwrap().contains("@test.invalid"));
}

#[test]
fn org_chart_owner_avatar_and_self_created_maps() {
    let conn = fixture();
    assert_eq!(personal_owner_map(&conn).unwrap(), BTreeMap::from([
        ("avatar".into(), "self".into()), ("personal".into(), "boss".into()),
    ]));
    assert_eq!(current_avatar_map(&conn).unwrap(), BTreeMap::from([("avatar".into(), "self".into())]));
    assert_eq!(self_created_set(&conn).unwrap(), BTreeSet::from(["sc-live".into()]));
}

#[test]
fn org_chart_invalid_avatar_authority_is_not_an_avatar() {
    for mutation in [
        "UPDATE users SET status='suspended' WHERE id='self'",
        "UPDATE users SET status='offboarded' WHERE id='self'",
        "UPDATE users SET avatar_agent_id='avatar' WHERE id='boss'",
        "UPDATE isolation_personal_agents SET owner_user_id='boss' WHERE agent_name='avatar'",
        "DELETE FROM isolation_personal_agents WHERE agent_name='avatar'",
        "UPDATE user_agent_bindings SET access_level='operator'",
        "DELETE FROM user_agent_bindings",
        "UPDATE users SET avatar_agent_id=NULL WHERE id='self'",
    ] {
        let conn = fixture();
        conn.execute_batch(mutation).unwrap();
        assert!(current_avatar_map(&conn).unwrap().is_empty(), "{mutation}");
    }
}

#[test]
fn org_chart_chain_projects_only_out_of_scope_ancestors() {
    let conn = fixture();
    let ids = vec!["self".into()];
    assert!(people_chain_stubs(&conn, &ids, 0).unwrap().is_empty());
    assert!(people_chain_stubs(&conn, &ids, 8).unwrap().is_empty());
    conn.execute_batch("UPDATE users SET status='active' WHERE id='boss'").unwrap();
    let stubs = people_chain_stubs(&conn, &ids, 1).unwrap();
    assert_eq!(stubs, vec![ChartPersonStub { id: "boss".into(), display_name: "主管".into(), role: UserRole::Manager }]);
    let value = serde_json::to_value(&stubs[0]).unwrap();
    assert_eq!(value, serde_json::json!({"id": "boss", "display_name": "主管", "role": "manager"}));
    assert!(people_chain_stubs(&conn, &["self".into(), "boss".into()], 8).unwrap().is_empty());
    conn.execute_batch("UPDATE users SET manager_user_id='gone' WHERE id='boss'").unwrap();
    assert_eq!(people_chain_stubs(&conn, &ids, 8).unwrap(), stubs);
    conn.execute_batch("UPDATE users SET status='offboarded' WHERE id='boss'").unwrap();
    assert!(people_chain_stubs(&conn, &ids, 8).unwrap().is_empty());
}

#[test]
fn org_chart_hand_written_cycles_stop_at_eight_levels() {
    let conn = fixture();
    for n in 0..12 {
        conn.execute("INSERT INTO users(id, display_name, role, manager_user_id, status)
            VALUES(?1, ?1, 'manager', ?2, 'active')",
            rusqlite::params![format!("u{n:02}"), format!("u{:02}", (n + 1) % 12)]).unwrap();
    }
    let stubs = people_chain_stubs(&conn, &["u00".into()], 8).unwrap();
    assert_eq!(stubs.len(), 8);
    assert_eq!(stubs[0].id, "u01");
    assert_eq!(stubs[7].id, "u08");
    assert_eq!(people_chain_stubs(&conn, &["u00".into()], u8::MAX).unwrap(), stubs);
    conn.execute_batch("UPDATE users SET status='active', manager_user_id='self' WHERE id='boss'").unwrap();
    assert_eq!(people_chain_stubs(&conn, &["self".into()], 8).unwrap().len(), 1);
}

#[test]
fn org_chart_unreadable_state_fails_closed() {
    let conn = Connection::open_in_memory().unwrap();
    assert!(chart_people(&conn).is_err());
    assert!(personal_owner_map(&conn).is_err());
    assert!(current_avatar_map(&conn).is_err());
    assert!(self_created_set(&conn).is_err());
    assert!(people_chain_stubs(&conn, &["self".into()], 8).is_err());
    for table in ["users", "isolation_personal_agents", "user_agent_bindings"] {
        let conn = fixture();
        conn.execute_batch("UPDATE users SET avatar_agent_id=NULL").unwrap();
        conn.execute_batch(&format!("DROP TABLE {table}")).unwrap();
        assert!(current_avatar_map(&conn).is_err(), "{table}");
    }
    let conn = fixture();
    conn.execute_batch("DROP TABLE member_self_created_agents").unwrap();
    assert!(self_created_set(&conn).is_err());
    for mutation in [
        "UPDATE users SET role='unknown' WHERE id='self'",
        "UPDATE users SET display_name=NULL WHERE id='self'",
    ] {
        let conn = fixture();
        conn.execute_batch(mutation).unwrap();
        assert!(chart_people(&conn).is_err(), "{mutation}");
        assert!(people_chain_stubs(&conn, &["self".into()], 8).is_err(), "{mutation}");
    }
}

#[test]
fn org_chart_non_active_status_never_projects_or_relays_ancestors() {
    for status in [None, Some("suspended"), Some("offboarded"), Some("unknown")] {
        let conn = fixture();
        conn.execute("UPDATE users SET status=?1 WHERE id='boss'", [status]).unwrap();
        let people = chart_people(&conn).unwrap();
        assert_eq!(people.len(), 1);
        assert!(people_chain_stubs(&conn, &["self".into()], 8).unwrap().is_empty());
    }
}

#[test]
fn org_chart_people_limit_refuses_instead_of_truncating() {
    let mut conn = fixture();
    let tx = conn.transaction().unwrap();
    for n in 0..MAX_CHART_NODES {
        tx.execute("INSERT INTO users(id, display_name, role, status) VALUES(?1, ?1, 'employee', 'active')",
            [format!("person-{n}")]).unwrap();
    }
    assert_eq!(chart_people(&tx).unwrap_err(), CHART_TOO_LARGE);
    assert_eq!(people_chain_stubs(&tx, &["self".into()], 8).unwrap_err(), CHART_TOO_LARGE);
    tx.execute("DELETE FROM users WHERE id='person-0'", []).unwrap();
    assert_eq!(chart_people(&tx).unwrap().len(), MAX_CHART_NODES);
}

#[test]
fn org_chart_auxiliary_limits_count_rows_before_deduplication() {
    for (table, insert, read) in [
        ("isolation_personal_agents", "INSERT INTO isolation_personal_agents VALUES(?1, 'self')",
            0),
        ("users", "INSERT INTO users(id, status, avatar_agent_id) VALUES(?1, 'suspended', 'same-avatar')",
            1),
        ("member_self_created_agents", "INSERT INTO member_self_created_agents VALUES(?1, NULL, 'self')",
            2),
        ("user_agent_bindings", "INSERT INTO user_agent_bindings VALUES(?1, 'same-agent', 'viewer')",
            3),
    ] {
        let mut conn = fixture();
        let tx = conn.transaction().unwrap();
        tx.execute(&format!("DELETE FROM {table}"), []).unwrap();
        for n in 0..MAX_CHART_NODES {
            tx.execute(insert, [format!("aux-{n}")]).unwrap();
        }
        let read_len = || match read {
            0 => personal_owner_map_until(&tx, chart_deadline()).map(|v| v.len()),
            1 => current_avatar_map(&tx).map(|v| v.len()),
            2 => self_created_owner_map_until(&tx, chart_deadline()).map(|v| v.len()),
            _ => chart_bindings_until(&tx, chart_deadline()).map(|v| v.len()),
        };
        assert!(read_len().is_ok(), "{table} at limit");
        tx.execute(insert, ["overflow"]).unwrap();
        assert_eq!(read_len().unwrap_err(), CHART_TOO_LARGE, "{table}");
    }
}

#[test]
fn org_chart_snapshot_and_projection_share_deadline() {
    let conn = fixture();
    let deadline = chart_deadline();
    let people = chart_people_until(&conn, deadline).unwrap();
    let personal = personal_owner_map_until(&conn, deadline).unwrap();
    let bindings = chart_bindings_until(&conn, deadline).unwrap();
    assert_eq!(current_avatar_map_until(&conn, &personal, &bindings, deadline).unwrap().len(), 1);
    assert_eq!(self_created_owner_map_until(&conn, deadline).unwrap()["sc-live"], "self");
    // Consume the original budget between stages; subsequent readers must not reset it.
    std::thread::sleep(deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(1));
    assert_eq!(chart_people_until(&conn, deadline).unwrap_err(), CHART_TIMEOUT);
    assert_eq!(personal_owner_map_until(&conn, deadline).unwrap_err(), CHART_TIMEOUT);
    assert_eq!(chart_bindings_until(&conn, deadline).unwrap_err(), CHART_TIMEOUT);
    assert_eq!(current_avatar_map_until(&conn, &personal, &bindings, deadline).unwrap_err(), CHART_TIMEOUT);
    assert_eq!(self_created_owner_map_until(&conn, deadline).unwrap_err(), CHART_TIMEOUT);
    assert_eq!(people_chain_stubs_from_rows_until(&people, &["self".into()], 8, deadline)
        .unwrap_err(), CHART_TIMEOUT);
}

#[test]
fn org_chart_expired_deadline_precedes_database_work() {
    let conn = Connection::open_in_memory().unwrap();
    let deadline = Instant::now();
    assert_eq!(chart_people_until(&conn, deadline).unwrap_err(), CHART_TIMEOUT);
    assert_eq!(personal_owner_map_until(&conn, deadline).unwrap_err(), CHART_TIMEOUT);
    assert_eq!(chart_bindings_until(&conn, deadline).unwrap_err(), CHART_TIMEOUT);
    assert_eq!(self_created_owner_map_until(&conn, deadline).unwrap_err(), CHART_TIMEOUT);
}

#[test]
fn org_chart_deadline_is_checked_during_row_iteration() {
    let conn = fixture();
    let deadline = chart_deadline();
    let mut read_count = 0;
    let result = bounded_rows(&conn, "SELECT id FROM users LIMIT 2001", deadline, |row| {
        read_count += 1;
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(1));
        row.get::<_, String>(0)
    });
    assert_eq!(result.unwrap_err(), CHART_TIMEOUT);
    assert_eq!(read_count, 1);
}

const LONG_CHART_QUERY: &str = "WITH RECURSIVE work(n) AS (
    VALUES(0) UNION ALL SELECT n + 1 FROM work WHERE n < 1000000000
) SELECT sum(n) FROM work";

fn assert_org_chart_connection_reusable(conn: &Connection) {
    // More than 1000 VM steps: SELECT 1 would not detect a lingering hook.
    let sum: i64 = conn.query_row("WITH RECURSIVE work(n) AS (
        VALUES(0) UNION ALL SELECT n + 1 FROM work WHERE n < 10000
    ) SELECT sum(n) FROM work", [], |row| row.get(0)).unwrap();
    assert_eq!(sum, 50_005_000);
}

#[test]
fn org_chart_sqlite_step_is_interrupted_and_handler_is_cleared() {
    let mut conn = Connection::open_in_memory().unwrap();
    let started = Instant::now();
    let deadline = started + Duration::from_millis(25);
    {
        let mut guard = ChartSqlDeadline::install(&mut conn, deadline).unwrap();
        let tx = guard.connection().transaction().unwrap();
        // An aggregate returns no rows until all work is done, so only SQLite's
        // progress callback (not the between-row checks) can stop this query.
        let error = tx.query_row::<i64, _, _>(LONG_CHART_QUERY, [], |row| row.get(0))
            .unwrap_err();
        assert_eq!(error.sqlite_error_code(), Some(rusqlite::ErrorCode::OperationInterrupted));
        assert_eq!(chart_sqlite_error(error), CHART_TIMEOUT);
        assert!(Instant::now() >= deadline);
        assert!(started.elapsed() < Duration::from_secs(1));
    }
    assert_org_chart_connection_reusable(&conn);
}

#[test]
fn org_chart_bounded_rows_maps_sqlite_interrupt_without_partial_results() {
    let mut conn = Connection::open_in_memory().unwrap();
    let started = Instant::now();
    let deadline = started + Duration::from_millis(25);
    let result = (|| {
        let mut guard = ChartSqlDeadline::install(&mut conn, deadline)?;
        let tx = guard.connection().transaction().map_err(chart_sqlite_error)?;
        // Yield one row before doing expensive work, to cover discarding partial data.
        bounded_rows(&tx, "WITH RECURSIVE work(n) AS (
            VALUES(0) UNION ALL SELECT n + 1 FROM work WHERE n < 1000000000
        ) SELECT 42 UNION ALL SELECT sum(n) FROM work", deadline, |row| row.get::<_, i64>(0))
    })();
    assert_eq!(result.unwrap_err(), CHART_TIMEOUT);
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_org_chart_connection_reusable(&conn);
}

#[test]
fn org_chart_sqlite_handler_is_cleared_during_unwind() {
    let mut conn = Connection::open_in_memory().unwrap();
    let deadline = Instant::now() + Duration::from_millis(25);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = ChartSqlDeadline::install(&mut conn, deadline).unwrap();
        panic!("snapshot failed");
    }));
    assert!(result.is_err());
    std::thread::sleep(deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(1));
    assert_org_chart_connection_reusable(&conn);
}
