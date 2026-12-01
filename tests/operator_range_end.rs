//! Issue 1209: a range the operator ends is recorded as ended by the operator, apart from the
//! person's own end (Issue 1201: the records tell the operator's acts from the person's).
//!
//! The operator has the person's role and a key of its own (`agents` row `operator`). Before the
//! fix its `range end` wrote `ranges.ended_reason = 'person'`, answered `ended_reason` `person` and
//! told the secretary "ended (person)"; only the event's actor said `operator`. The column's CHECK
//! admitted no other value, so migration v13 makes `ranges` again with `operator` admitted.
//!
//! 1. The operator ends a range: `operator` in the row, the answer, the `range_ended` payload and
//!    the notice to the secretary.
//! 2. The person ends a range: `person` in each, as before.
//! 3. A v12 database with ranges, a candidate and a run naming them migrates to v13 with every row
//!    and value kept and the foreign keys whole; `operator` is then admitted, any other word not.
//! 4. A v12 database holding a row that breaks a foreign key: the migration fails and leaves the
//!    database as it was, with no transaction open and the foreign keys on.
//!
//! No daemon runs: each case opens a state of its own and drives the door in this process on the
//! stand-in base.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::{self, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
    operator: String,
}

impl Org {
    fn new() -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project("p", None, Some("https://github.com/o/p"))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        // The operator's row as `makiba approval-key --operator` writes it (Issue 1201).
        let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
        issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        Org {
            _tmp: tmp,
            db,
            w,
            door,
            person,
            operator,
        }
    }

    /// An active range of project `p` approved by the person.
    fn range(&self) -> i64 {
        self.w
            .conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 VALUES ((SELECT id FROM projects WHERE slug = 'p'), '[5]', 1, 2, 'Do it.',
                         'secretary', 'active', 'human', 'person',
                         strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
                [],
            )
            .unwrap();
        self.w.conn().last_insert_rowid()
    }

    fn end(&self, key: &str, id: i64) -> Value {
        self.door
            .handle(
                Some(key),
                "range",
                json!({"action": "end", "id": id, "reason": "enough"}),
                None,
                false,
            )
            .unwrap_or_else(|e| panic!("range end {id}: {e:?}"))
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    /// The range's `status` and `ended_reason`.
    fn state(&self, id: i64) -> (String, Option<String>) {
        self.conn()
            .query_row(
                "SELECT status, ended_reason FROM ranges WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    /// The `range_ended` event of range `id`: (actor, payload reason).
    fn ended_event(&self, id: i64) -> (String, String) {
        self.conn()
            .query_row(
                "SELECT actor, json_extract(payload_json, '$.reason') FROM events
                 WHERE kind = 'range_ended' AND json_extract(payload_json, '$.range_id') = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    /// The bodies of `makibad`'s notices to the secretary that name range `id`'s end.
    fn end_notices(&self, id: i64) -> Vec<String> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT body FROM messages
                 WHERE sender = 'makibad' AND recipient = 'secretary' AND kind = 'notice'
                 ORDER BY id",
            )
            .unwrap();
        let prefix = format!("Range {id} of project p ended");
        q.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(Result::unwrap)
            .filter(|b| b.contains(&prefix))
            .collect()
    }
}

/// 1 and 2: the operator's end and the person's end, each recorded as its own.
#[test]
fn the_operators_end_is_recorded_as_the_operators_and_the_persons_as_the_persons() {
    let org = Org::new();
    let a = org.range();
    let b = org.range();

    let answer = org.end(&org.operator, a);
    assert_eq!(answer["ended_reason"], json!("operator"), "{answer}");
    assert_eq!(
        org.state(a),
        ("ended".to_string(), Some("operator".to_string()))
    );
    assert_eq!(
        org.ended_event(a),
        ("operator".to_string(), "operator".to_string())
    );
    let told = org.end_notices(a);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].starts_with(&format!("Range {a} of project p ended (operator): enough.")),
        "{told:?}"
    );

    let answer = org.end(&org.person, b);
    assert_eq!(answer["ended_reason"], json!("person"), "{answer}");
    assert_eq!(
        org.state(b),
        ("ended".to_string(), Some("person".to_string()))
    );
    assert_eq!(
        org.ended_event(b),
        ("person".to_string(), "person".to_string())
    );
    let told = org.end_notices(b);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].starts_with(&format!("Range {b} of project p ended (person): enough.")),
        "{told:?}"
    );
}

/// A database at v12, made by the migration scripts in order.
fn v12() -> Connection {
    let conn = db::open_in_memory().unwrap();
    conn.execute_batch(db::SCHEMA).unwrap();
    for script in [
        db::SCHEMA_V4,
        db::SCHEMA_V5,
        db::SCHEMA_V6,
        db::SCHEMA_V7,
        db::SCHEMA_V8,
        db::SCHEMA_V9,
    ] {
        conn.execute_batch(script).unwrap();
    }
    // v10 leaves its transaction open for `migrate`'s foreign key check.
    conn.execute_batch(db::SCHEMA_V10).unwrap();
    conn.execute_batch("COMMIT").unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    conn.execute_batch(db::SCHEMA_V11).unwrap();
    conn.execute_batch(db::SCHEMA_V12).unwrap();
    conn.execute_batch(
        "INSERT OR IGNORE INTO org_sessions (id, status, last_writer_at)
         VALUES (1, 'IDLE', strftime('%Y-%m-%dT%H:%M:%fZ','now'));
         INSERT OR IGNORE INTO schema_migrations (version, description) VALUES (2, 'v2'), (3, 'v3');",
    )
    .unwrap();
    let max: i64 = conn
        .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(max, 12, "the fixture is a v12 database");
    conn
}

/// Every row of `ranges`, every column as text, in id order.
fn ranges_rows(conn: &Connection) -> Vec<Vec<Option<String>>> {
    let mut q = conn
        .prepare(
            "SELECT id, project_id, issues_json, takes, at_once, budget_tasks, budget_hours,
                    budget_fixes, brief_head, replaces, proposed_by, proposed_at, approval_mode,
                    approved_by, approved_at, approved_read_id, status, ended_reason, ended_at,
                    follow_ups, design_ahead
             FROM ranges ORDER BY id",
        )
        .unwrap();
    q.query_map([], |r| {
        (0..21)
            .map(|i| {
                r.get::<_, rusqlite::types::Value>(i).map(|v| match v {
                    rusqlite::types::Value::Null => None,
                    rusqlite::types::Value::Integer(n) => Some(n.to_string()),
                    rusqlite::types::Value::Real(f) => Some(f.to_string()),
                    rusqlite::types::Value::Text(t) => Some(t),
                    rusqlite::types::Value::Blob(_) => Some("blob".into()),
                })
            })
            .collect()
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn n(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

/// Ranges as v12 holds them: one the person ended, one active with a candidate and a run, one
/// that replaces another, with the v9 and v11 columns set away from their defaults.
fn seed(conn: &Connection) {
    conn.execute_batch(
        "INSERT INTO projects (id, slug, display_name) VALUES (1, 'p', 'p');
         INSERT INTO ranges (id, project_id, issues_json, takes, at_once, budget_tasks,
                             budget_hours, budget_fixes, brief_head, proposed_by, proposed_at,
                             approval_mode, approved_by, approved_at, approved_read_id, status,
                             ended_reason, ended_at, follow_ups, design_ahead)
         VALUES (3, 1, '[1]', 'label:x', 2, 4, 1.5, 5, 'h3', 'secretary',
                 '2026-11-01T00:00:00.000Z', 'human', 'person', '2026-11-01T01:00:00.000Z', 9,
                 'ended', 'person', '2026-11-02T00:00:00.000Z', 'inside', 1);
         INSERT INTO ranges (id, project_id, issues_json, at_once, budget_tasks, brief_head,
                             proposed_by, status, follow_ups)
         VALUES (4, 1, '[7]', 1, 2, 'h4', 'secretary', 'active', 'ask');
         INSERT INTO ranges (id, project_id, issues_json, at_once, budget_tasks, brief_head,
                             proposed_by, replaces, status, design_ahead)
         VALUES (5, 1, '[8]', 1, 2, 'h5', 'secretary', 4, 'proposed', 1);
         INSERT INTO range_candidates (range_id, read_id, position, issue, title, body, admitted)
         VALUES (4, 1, 0, 7, 'Seven', 'b', 1);
         INSERT INTO runs (id, task_id, project_id, pattern, title, status, range_id)
         VALUES (7, 'r4-7', 1, 'A', 'Seven', 'in_use', 4);",
    )
    .unwrap();
}

/// 3: v13 keeps every range, candidate and run, and admits `operator`.
#[test]
fn v13_keeps_every_range_and_admits_the_operators_end() {
    let mut conn = v12();
    seed(&conn);
    assert!(
        conn.execute(
            "UPDATE ranges SET ended_reason = 'operator' WHERE id = 3",
            []
        )
        .is_err(),
        "v12 refuses operator"
    );
    let before = ranges_rows(&conn);

    db::migrate(&mut conn).unwrap();
    db::migrate(&mut conn).unwrap();

    assert_eq!(n(&conn, "SELECT MAX(version) FROM schema_migrations"), 13);
    assert_eq!(ranges_rows(&conn), before, "every range and value is kept");
    assert_eq!(n(&conn, "PRAGMA foreign_keys"), 1);
    assert_eq!(n(&conn, "SELECT count(*) FROM pragma_foreign_key_check"), 0);
    assert_eq!(
        n(
            &conn,
            "SELECT count(*) FROM range_candidates WHERE range_id = 4"
        ),
        1
    );
    assert_eq!(n(&conn, "SELECT range_id FROM runs WHERE id = 7"), 4);
    assert_eq!(n(&conn, "SELECT replaces FROM ranges WHERE id = 5"), 4);
    // The rebuilt table is still the one its children name: a candidate of a range that does
    // not exist is refused.
    assert!(
        conn.execute(
            "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body, admitted)
             VALUES (99, 1, 0, 1, 't', 'b', 1)",
            [],
        )
        .is_err()
    );
    conn.execute(
        "UPDATE ranges SET status = 'ended', ended_reason = 'operator' WHERE id = ?1",
        params![4],
    )
    .unwrap();
    assert!(
        conn.execute("UPDATE ranges SET ended_reason = 'bogus' WHERE id = 5", [])
            .is_err(),
        "any other reason is still refused"
    );
    assert!(
        conn.execute("UPDATE ranges SET follow_ups = 'bogus' WHERE id = 5", [])
            .is_err(),
        "follow_ups keeps its check"
    );
}

/// 4: a row that breaks a foreign key stops v13 and changes nothing.
#[test]
fn v13_with_a_broken_foreign_key_changes_nothing() {
    let mut conn = v12();
    seed(&conn);
    conn.pragma_update(None, "foreign_keys", false).unwrap();
    conn.execute(
        "INSERT INTO range_candidates (range_id, read_id, position, issue, title, body, admitted)
         VALUES (99, 1, 0, 1, 't', 'b', 1)",
        [],
    )
    .unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    let before = ranges_rows(&conn);
    let table: String = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'ranges'",
            [],
            |r| r.get(0),
        )
        .unwrap();

    assert!(db::migrate(&mut conn).is_err(), "v13 must fail");

    assert!(conn.is_autocommit(), "no transaction is left open");
    assert_eq!(n(&conn, "PRAGMA foreign_keys"), 1);
    assert_eq!(n(&conn, "SELECT MAX(version) FROM schema_migrations"), 12);
    assert_eq!(
        n(
            &conn,
            "SELECT count(*) FROM schema_migrations WHERE version = 13"
        ),
        0
    );
    assert_eq!(ranges_rows(&conn), before);
    let after: String = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'ranges'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(after, table, "the old table stands");
    assert_eq!(
        n(
            &conn,
            "SELECT count(*) FROM sqlite_master WHERE name = 'ranges_v13'"
        ),
        0
    );
    assert_eq!(n(&conn, "SELECT count(*) FROM range_candidates"), 2);
}
