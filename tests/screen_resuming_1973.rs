//! Issue 1973: a one-off task woken by the person's answer is shown as "resuming", not as
//! suspended until makiba starts again; only a run suspended by `makiba down` keeps that word.
//!
//! The cause is told from the record: `park::read_fields` marks `unparked.resuming` for a run that
//! is `suspended` with the relaunch an unpark made still to run; `makiba down` fails that launch,
//! so the run reads as suspended by `down` again.

use makiba::daemon::park;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use serde_json::{Value, json};

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

fn run(task: &str, unparked: Value) -> Value {
    json!({"task_id": task, "kind": "code", "project": "loom", "status": "suspended",
           "stage": "worktree_ready", "failed_reason": null, "waiting": null,
           "unparked": unparked, "notice": null, "secretary_acted_at": null,
           "secretary_acted_verb": null, "title": format!("Title of task {task}"),
           "since": "2026-11-24T05:00:00.000Z", "issue": null, "range_id": null})
}

fn status() -> Value {
    json!({
        "makibad": {"pid": 4242, "heartbeat_at": "2026-11-24T09:59:57.000Z",
                    "subscribed": true, "running": true},
        "merge_approval_mode": "human", "merge_approval_mode_here": "human",
        "organization": "makiba",
        "projects": [{"slug": "loom", "repo": "example-org/loom", "default_branch": "main",
                      "network_hosts": "",
                      "goal_ledger": {"state": "ok", "clauses": 3, "placed_at": null,
                                      "placed_by": null}}],
        "runs": [
            run("down-1", Value::Null),
            run("woken-1", json!({"reason": "answer", "detail": 7, "at": "2026-11-24T09:50:00.000Z",
                                  "resuming": true})),
            // Woken once, then suspended by `makiba down`: the restart word again.
            run("down-2", json!({"reason": "answer", "detail": 8, "at": "2026-11-24T09:40:00.000Z",
                                 "resuming": false})),
        ],
        "terminals": [{"role": "secretary", "name": "secretary", "state": "idle",
                       "since": "2026-11-24T09:58:00.000Z"}],
        "anomalies": [], "pending": [], "pr_watches": [], "pull_requests": [], "ranges": [],
        "belt": [], "next_work": null
    })
}

fn row_words(lang: &str, task: &str) -> (String, String) {
    let m = screen::model(&status(), NOW_MS, &Words::new(lang));
    let r = m["one_off"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["task_id"] == json!(task))
        .unwrap_or_else(|| panic!("no row for {task}: {}", m["one_off"]))
        .clone();
    (
        r["row"]["words"]
            .as_str()
            .or_else(|| r["words"].as_str())
            .unwrap_or_default()
            .to_string(),
        r["row"]["state"].as_str().unwrap_or_default().to_string(),
    )
}

#[test]
fn a_resuming_run_and_a_run_suspended_by_down_show_their_own_words() {
    for (lang, resuming) in [("en", "resuming"), ("ja", "再開中")] {
        let w = Words::new(lang);
        assert_eq!(w.get("term.resuming"), resuming);
        assert_eq!(row_words(lang, "woken-1").0, resuming, "{lang}");
        assert_eq!(
            row_words(lang, "down-1").0,
            w.get("term.suspended"),
            "{lang}"
        );
        assert_eq!(
            row_words(lang, "down-2").0,
            w.get("term.suspended"),
            "{lang}"
        );
        assert_ne!(w.get("term.resuming"), w.get("term.suspended"));
    }
    assert_eq!(row_words("en", "woken-1").1, "paused");
}

fn org() -> (tempfile::TempDir, StateWriter) {
    let dir = tempfile::tempdir().unwrap();
    let w = StateWriter::open(&dir.path().join("state.db")).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t",
        project_slug: "p",
        status: Some("parked"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute_batch(
            "INSERT INTO run_launch (run_id, spawn_id, agent, brief, worktree, stage, conversation_id)
             VALUES (1, 's1', 'fake', 'b', '/w', 'verified', 'c1');",
        )
        .unwrap();
    (dir, w)
}

fn resuming(w: &StateWriter) -> Value {
    let status: String = w
        .conn()
        .query_row("SELECT status FROM runs WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    park::read_fields(w.conn(), "t", &status).unwrap()["unparked"]["resuming"].clone()
}

#[test]
fn the_record_tells_an_unpark_from_makiba_down() {
    let (_d, w) = org();
    assert_eq!(
        park::read_fields(w.conn(), "t", "parked").unwrap()["unparked"],
        Value::Null
    );
    assert!(park::unpark(&w, "t", "answer", json!(7)).unwrap());
    // Suspended by the answer, its relaunch still to run.
    assert_eq!(resuming(&w), json!(true));
    // `makiba down` suspends it for makiba to start again: the relaunch is failed.
    makiba::down::suspend(&w).unwrap();
    assert_eq!(resuming(&w), json!(false));
}

#[test]
fn a_run_woken_and_back_at_work_is_not_resuming() {
    let (_d, w) = org();
    assert!(park::unpark(&w, "t", "answer", json!(7)).unwrap());
    w.conn()
        .execute_batch(
            "UPDATE runs SET status = 'in_use' WHERE id = 1;
             UPDATE run_launch SET stage = 'verified' WHERE id = 2;",
        )
        .unwrap();
    assert_eq!(resuming(&w), json!(false));
}
