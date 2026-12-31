//! Issue 1637: migration v14 keeps every pending row of an older database, and the rebuilt table
//! takes the status `set_aside`, with a reason that holds one line only.

use makiba::db;
use rusqlite::Connection;

/// A database at v13: migrated, then `pending` made as v12 made it, and v14 forgotten.
fn at_v13() -> Connection {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    db::migrate(&mut conn).unwrap();
    conn.execute_batch(
        "DROP INDEX idx_pending_status;
         ALTER TABLE pending RENAME TO pending_v14;
         CREATE TABLE pending (
           id INTEGER PRIMARY KEY AUTOINCREMENT,
           created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
           run_id INTEGER REFERENCES runs(id) ON DELETE SET NULL,
           kind TEXT NOT NULL CHECK (kind IN ('question','prompt','merge')),
           question TEXT NOT NULL,
           context_json TEXT NOT NULL DEFAULT '{}',
           prompt_text TEXT, prompt_sum TEXT,
           status TEXT NOT NULL DEFAULT 'open'
                  CHECK (status IN ('open','escalated','answered','withdrawn')),
           answer TEXT, answered_by TEXT, answered_at TEXT);
         DROP TABLE pending_v14;
         DELETE FROM schema_migrations WHERE version = 14;",
    )
    .unwrap();
    conn
}

/// Every column of every row, as one JSON text.
fn rows(conn: &Connection) -> String {
    conn.query_row(
        "SELECT json_group_array(json_object('id', id, 'created_at', created_at, 'run_id', run_id,
                'kind', kind, 'question', question, 'context', context_json,
                'prompt_text', prompt_text, 'prompt_sum', prompt_sum, 'status', status,
                'answer', answer, 'answered_by', answered_by, 'answered_at', answered_at))
         FROM (SELECT * FROM pending ORDER BY id)",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn v14_keeps_every_row_and_admits_set_aside() {
    let mut conn = at_v13();
    for (status, answer) in [
        ("open", None),
        ("escalated", None),
        ("answered", Some("yes")),
        ("withdrawn", None),
    ] {
        conn.execute(
            "INSERT INTO pending (kind, question, context_json, status, answer)
             VALUES ('question', ?1, '{\"by\":\"x\"}', ?1, ?2)",
            rusqlite::params![status, answer],
        )
        .unwrap();
    }
    assert!(
        conn.execute("UPDATE pending SET status = 'set_aside'", [])
            .is_err(),
        "v13 refuses the status"
    );
    let before = rows(&conn);
    assert_eq!(before.matches("\"id\"").count(), 4);

    db::migrate(&mut conn).unwrap();
    db::migrate(&mut conn).unwrap();

    assert_eq!(rows(&conn), before, "every row is kept as it is");
    let fk: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(fk, 0);
    let index: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'idx_pending_status'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(index, 1);
    let by_run: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name = 'idx_pending_run'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(by_run, 1, "the index of v18 is made again");
    conn.execute("UPDATE pending SET status = 'set_aside' WHERE id = 2", [])
        .unwrap();
    let version: i64 = conn
        .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(version, 19);
}
