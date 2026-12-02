use super::*;

fn fixture() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE users(id TEXT PRIMARY KEY, display_name TEXT,
        email TEXT, role TEXT, department TEXT, manager_user_id TEXT, status TEXT, avatar_agent_id TEXT);
        CREATE TABLE isolation_personal_agents(agent_name TEXT PRIMARY KEY, owner_user_id TEXT);
        CREATE TABLE user_agent_bindings(user_id TEXT, agent_name TEXT, access_level TEXT);
        CREATE TABLE member_self_created_agents(agent_name TEXT PRIMARY KEY, deleted_at TEXT);
        INSERT INTO users VALUES('self', '本人🐾', 'private@test.invalid', 'employee', 'sales', 'boss', 'active', 'avatar');
        INSERT INTO users VALUES('boss', '主管', 'boss@test.invalid', 'manager', 'other', NULL, 'suspended', NULL);
        INSERT INTO users VALUES('gone', '離職', 'gone@test.invalid', 'employee', NULL, NULL, 'offboarded', NULL);
        INSERT INTO isolation_personal_agents VALUES('avatar', 'self'), ('personal', 'boss');
        INSERT INTO user_agent_bindings VALUES('self', 'avatar', 'owner');
        INSERT INTO member_self_created_agents VALUES('sc-live', NULL), ('sc-deleted', 'yesterday');")
        .unwrap();
    conn
}

#[test]
fn org_chart_people_projection_has_exactly_seven_fields_and_no_email() {
    let conn = fixture();
    let people = chart_people(&conn).unwrap();
    assert_eq!(people.len(), 2);
    assert!(!people.iter().any(|p| p.id == "gone"));
    assert_eq!(people[0].status, UserStatus::Suspended);
    let person = people.iter().find(|p| p.id == "self").unwrap();
    assert_eq!(person.display_name, "本人🐾");
    assert_eq!(person.department.as_deref(), Some("sales"));
    assert_eq!(person.manager_id.as_deref(), Some("boss"));
    assert!(!person.is_self);
    let value = serde_json::to_value(person).unwrap();
    let keys: BTreeSet<_> = value.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, BTreeSet::from(["id", "display_name", "role", "department", "manager_id", "status", "is_self"]));
    assert!(!serde_json::to_string(&people).unwrap().contains("email"));
    assert!(!serde_json::to_string(&people).unwrap().contains("@test.invalid"));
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
    conn.execute_batch("UPDATE users SET manager_user_id='self' WHERE id='boss'").unwrap();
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
        "UPDATE users SET role='unknown' WHERE id='boss'",
        "UPDATE users SET status='unknown' WHERE id='boss'",
        "UPDATE users SET display_name=NULL WHERE id='boss'",
    ] {
        let conn = fixture();
        conn.execute_batch(mutation).unwrap();
        assert!(chart_people(&conn).is_err(), "{mutation}");
        assert!(people_chain_stubs(&conn, &["self".into()], 8).is_err(), "{mutation}");
    }
}

#[test]
fn org_chart_null_legacy_status_defaults_to_active() {
    let conn = fixture();
    conn.execute("UPDATE users SET status=NULL WHERE id='boss'", []).unwrap();
    let people = chart_people(&conn).unwrap();
    assert_eq!(people.iter().find(|p| p.id == "boss").unwrap().status, UserStatus::Active);
    let stubs = people_chain_stubs(&conn, &["self".into()], 1).unwrap();
    assert_eq!(stubs.len(), 1);
    assert_eq!(stubs[0].id, "boss");
    conn.execute("UPDATE users SET status='unknown' WHERE id='boss'", []).unwrap();
    assert!(chart_people(&conn).is_err());
}
