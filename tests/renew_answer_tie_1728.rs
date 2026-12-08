//! Issue 1728: times are kept to the millisecond. An entry made before a worker's question and
//! answered in the question's own millisecond does not answer it.

use makiba::base::stub::Stub;
use makiba::daemon::secretary::Secretary;
use makiba::db::writer::StateWriter;

#[test]
fn an_earlier_entry_answered_in_the_questions_millisecond_does_not_answer_it() {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    w.conn()
        .execute_batch(
            "INSERT INTO projects (id, slug, display_name) VALUES (1, 'p', 'p');
             INSERT INTO runs (id, task_id, project_id, pattern, title, status)
             VALUES (1, 't1', 1, 'B', 't1', 'in_use');
             INSERT INTO events (id, occurred_at, kind)
             VALUES (1, '2026-01-01T00:00:01.000Z', 'message_sent');
             INSERT INTO messages (event_id, sender, recipient, kind, run_id, body)
             VALUES (1, 'w-t1', 'secretary', 'report_blocked', 1, 'q');
             INSERT INTO event_deliveries (source_event_id, recipient, status, attempt)
             VALUES (1, 'secretary', 'delivered', 1);
             INSERT INTO pending (run_id, kind, question, status, answer, created_at, answered_at)
             VALUES (1, 'question', 'earlier', 'answered', 'yes',
                     '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:01.000Z'),
                    (1, 'question', 'answered before', 'answered', 'yes',
                     '2026-01-01T00:00:01.000Z', '2000-01-01T00:00:00.000Z');
             INSERT INTO run_launch (run_id, role, spawn_id, agent, brief, worktree, stage)
             VALUES (NULL, 'secretary', 'new', 'fake', 'b', 'f', 'verified');
             INSERT INTO commands (actor, verb, args_json, result_json)
             VALUES ('secretary', 'renew', '{}', '{\"result\": {\"old\": \"old\", \"new\": \"new\"}}');",
        )
        .unwrap();
    Secretary::from_env(dir.path())
        .pass(&w, &Stub::new())
        .unwrap();
    let status: String = w
        .conn()
        .query_row("SELECT status FROM event_deliveries", [], |r| r.get(0))
        .unwrap();
    assert_eq!(status, "pending");
}
