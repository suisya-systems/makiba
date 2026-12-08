//! Issue 274: a hook's record stays until its event is in the ledger, and one record is one event.

use makiba::daemon::hook_refused::HookRefused;
use makiba::db::writer::StateWriter;

#[test]
fn a_record_is_neither_lost_nor_counted_twice() {
    let tmp = tempfile::tempdir().unwrap();
    let records = tmp.path().join("git-hooks/hook-refused");
    std::fs::create_dir_all(&records).unwrap();
    let file = records.join("secretary@1-2.json");
    let record = r#"{"hook": "merge-gate", "line": "L-K9", "at_ms": 1000}"#;
    std::fs::write(&file, record).unwrap();
    let w = StateWriter::open(&tmp.path().join("state.db")).unwrap();
    let events = || -> i64 {
        w.conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'hook_refused'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    let pass = HookRefused::new(tmp.path());

    // The ledger refuses the event: the record is kept for a later pass.
    w.conn()
        .execute_batch(
            "CREATE TEMP TRIGGER no_event BEFORE INSERT ON events
             BEGIN SELECT RAISE(ABORT, 'no'); END",
        )
        .unwrap();
    let _ = pass.pass(&w);
    assert!(file.exists(), "the record is gone and no event holds it");
    assert_eq!(events(), 0);

    w.conn().execute_batch("DROP TRIGGER no_event").unwrap();
    pass.pass(&w).unwrap();
    assert!(!file.exists());
    assert_eq!(events(), 1);

    // A record that cannot be read is kept too: here a link to itself, which no user can read.
    let unread = records.join("secretary@3-4.json");
    std::os::unix::fs::symlink(&unread, &unread).unwrap();
    pass.pass(&w).unwrap();
    assert!(
        unread.symlink_metadata().is_ok(),
        "an unread record is gone"
    );
    assert_eq!(events(), 1);
    std::fs::remove_file(&unread).unwrap();

    // A record met again (its removal did not happen) adds nothing and goes.
    std::fs::write(&file, record).unwrap();
    pass.pass(&w).unwrap();
    assert!(!file.exists());
    assert_eq!(events(), 1);
}
