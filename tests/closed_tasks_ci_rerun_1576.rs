//! Issue 1576: two CI failures at one head are each given with the notice of their own result.
//!
//! In process, as tests/closed_tasks_1576.rs: one fresh `Curator` and one pass, no clock.

use makiba::base::stub::Stub;
use makiba::daemon::curator::{ACCOUNT_FILE, Curator, TIMEOUT};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::params;
use serde_json::json;

const HEAD: &str = "3333333333333333333333333333333333333333";

#[test]
fn each_failure_at_one_head_has_the_notice_written_with_it() {
    let knowledge = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(knowledge.path().join("raw")).unwrap();
    for i in 0..5 {
        std::fs::write(knowledge.path().join(format!("raw/n{i}.md")), "note").unwrap();
    }
    let db = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&db.path().join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: "t",
            project_slug: "p",
            status: Some("completed"),
            ..Default::default()
        })
        .unwrap();
    let event = |kind: &str, payload: serde_json::Value| {
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: Some("t"),
            ..Default::default()
        })
        .unwrap()
    };
    // As the PR watch writes it: the result, the woken worker's copy, the secretary's notice.
    for excerpt in ["first-cause", "second-cause"] {
        event(
            "ci_completed",
            json!({"repo": "o/p", "pr": 4, "head_oid": HEAD, "status": "failed",
                   "fail_count": 1, "total_checks": 2}),
        );
        for (to, body) in [("w-t", "the-worker-copy"), ("secretary", excerpt)] {
            let sent = event("message_sent", json!({}));
            w.conn()
                .execute(
                    "INSERT INTO messages (event_id, sender, recipient, kind, run_id, body)
                     VALUES (?1, 'makibad', ?2, 'notice', ?3, ?4)",
                    params![
                        sent,
                        to,
                        run,
                        format!("CI failed for o/p#4 at 3333333: 1 of 2 checks failed.\n{body}")
                    ],
                )
                .unwrap();
        }
    }
    event("run_closed", json!({"task_id": "t"}));

    Curator::new("org", knowledge.path().into(), TIMEOUT, "fake".into())
        .pass(&w, &Stub::new())
        .unwrap();

    let account = std::fs::read_to_string(knowledge.path().join(ACCOUNT_FILE)).unwrap();
    for cause in ["first-cause", "second-cause"] {
        assert_eq!(account.matches(cause).count(), 1, "{cause}:\n{account}");
    }
    assert!(!account.contains("the-worker-copy"), "{account}");
}
