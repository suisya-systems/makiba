//! Issue 1831: a run that ended with no pull request is told apart by how it ended.
//! `ranges[].items[].ended` names the ending the records hold (`decided`, `declined`, `backlog`,
//! `not_landed`), and the screen's item and folded groups say it in plain words. A run with no
//! such record, or with a pull request, keeps the words it had.
//!
//! No daemon: the range is proposed through the door in this process, the records are written as
//! rows and events, and the range is read with `belt::read_ranges` and drawn by `screen::model`.

use makiba::base::stub::Stub;
use makiba::daemon::belt::read_ranges;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::sync::Arc;

/// One run of the range: its issue, title and final status.
const RUNS: [(i64, &str, &str); 10] = [
    (1, "Decide: who resends it", "completed"),
    (2, "A design the person declined", "completed"),
    (3, "A design the secretary declined", "completed"),
    (4, "Set aside", "completed"),
    (5, "Left with nothing said", "completed"),
    (6, "Given up", "abandoned"),
    (7, "Declined, then given up", "abandoned"),
    (8, "Decide: with a pull request", "completed"),
    (9, "A yes after the no", "completed"),
    (10, "Backlog before its close only", "completed"),
];

fn task(issue: i64) -> String {
    format!("r1-{issue}")
}

fn event(w: &StateWriter, kind: &str, run: Option<&str>, payload: Value) {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: run,
        ..Default::default()
    })
    .unwrap();
}

/// A question of the run of `issue`, answered `answer`: entered by `by`, decided by `decided`.
fn answered(w: &StateWriter, issue: i64, answer: &str, by: &str, decided: Option<&str>) {
    let context = json!({"stop_kind": "design", "decided_by": decided});
    let n = w
        .conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status, answer,
                                  answered_by, answered_at)
             SELECT id, 'question', 'Approve the design?', ?2, 'answered', ?3, ?4,
                    strftime('%Y-%m-%dT%H:%M:%fZ','now')
             FROM runs WHERE task_id = ?1",
            params![task(issue), context.to_string(), answer, by],
        )
        .unwrap();
    assert_eq!(n, 1);
}

fn scanned(w: &StateWriter, backlog: &[&str]) {
    event(
        w,
        "work_discovery_scanned",
        None,
        json!({"status": "ok", "backlog_refs": backlog}),
    );
}

/// The range as `status --json` reads it, with every run of `RUNS` and its records.
fn range() -> Value {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let issues: Vec<i64> = RUNS.iter().map(|r| r.0).collect();
    let id = door
        .handle(
            Some(&secretary),
            "range",
            json!({"action": "propose", "project": "p", "issues": issues, "at_once": 1,
                   "budget_tasks": RUNS.len(), "brief_head": "h"}),
            None,
            true,
        )
        .unwrap_or_else(|e| panic!("range propose refused: {e:?}"))["id"]
        .as_i64()
        .unwrap();
    let w = StateWriter::open(&db).unwrap();
    // A scan before any close.
    scanned(&w, &["o/p#10"]);
    for (issue, title, status) in RUNS {
        let task = task(issue);
        w.upsert_run(&RunUpsert {
            task_id: &task,
            project_slug: "p",
            title: Some(title),
            status: Some(status),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "UPDATE runs SET range_id = ?1, completed_at = '2026-01-02T00:00:00.000Z'
                 WHERE task_id = ?2",
                params![id, task],
            )
            .unwrap();
        event(
            &w,
            "belt_dispatched",
            Some(&task),
            json!({"range_id": id, "issue": issue, "task_id": task, "design_only": false}),
        );
    }
    answered(&w, 2, "no", "person", Some("person"));
    // The person's word carried by the secretary counts; the secretary's own does not.
    answered(&w, 3, "no", "secretary", Some("secretary"));
    answered(&w, 7, "no", "secretary", Some("person"));
    answered(&w, 9, "no", "person", None);
    answered(&w, 9, "yes", "person", None);
    prwatch::register(
        &w,
        "pr_opened",
        &task(8),
        "o/p",
        11,
        &format!("{:0>40}", 11),
    )
    .unwrap();
    for (issue, _, status) in RUNS {
        let task = task(issue);
        event(
            &w,
            "run_closed",
            Some(&task),
            json!({"task_id": task, "status": status, "reason": null, "limit": null}),
        );
    }
    // Issue 4 is in the backlog after its close; the repository matches in any case.
    scanned(&w, &["O/P#4"]);
    // Taken up again later: what the row says stays.
    scanned(&w, &[]);
    let c = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    read_ranges(&c).unwrap().remove(0)
}

#[test]
fn a_run_with_no_pull_request_is_told_apart_by_how_it_ended() {
    let range = range();
    let got: Vec<(i64, &str, Value)> = range["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| {
            (
                i["issue"].as_i64().unwrap(),
                i["place"].as_str().unwrap(),
                i["ended"].clone(),
            )
        })
        .collect();
    let want = [
        (1, "closed", json!("decided")),
        (2, "closed", json!("declined")),
        (3, "closed", Value::Null),
        (4, "closed", json!("backlog")),
        (5, "closed", Value::Null),
        (6, "skipped", json!("not_landed")),
        (7, "skipped", json!("declined")),
        (8, "closed", Value::Null),
        (9, "closed", Value::Null),
        (10, "closed", Value::Null),
    ];
    assert_eq!(got, want);

    // The Japanese words are read by key from the locale file; the English ones are pinned here.
    let english = [
        ("decided", "ended with a decision"),
        ("declined", "declined by you"),
        ("backlog", "set aside to the backlog"),
        ("not_landed", "ended without landing"),
    ];
    for lang in ["en", "ja"] {
        let words = Words::new(lang);
        let [decided, declined, backlog, not_landed] = english.map(|(ending, en)| {
            let drawn = words.get(&format!("place.closed.{ending}"));
            if lang == "en" {
                assert_eq!(drawn, en);
            } else {
                assert_ne!(drawn, en, "{ending} has no words of its own in {lang}");
            }
            drawn
        });
        let [decided, declined, backlog, not_landed] =
            [&decided, &declined, &backlog, &not_landed].map(String::as_str);
        let model = screen::model(&json!({"ranges": [range]}), 0, &words);
        let drawn = &model["ranges"][0];
        let item = |issue: i64| {
            drawn["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["issue"] == json!(issue))
                .unwrap()
        };
        let endings = [
            (1, decided),
            (2, declined),
            (4, backlog),
            (6, not_landed),
            (7, declined),
        ];
        for (issue, want) in endings {
            let it = item(issue);
            assert_eq!(it["words"], json!(want), "{it}");
            assert_eq!(it["row"]["state_words"], json!(want), "{it}");
            assert_eq!(it["detail"], Value::Null, "{it}");
        }
        // No record: the words and the detail it had.
        let it = item(5);
        assert_eq!(it["words"], json!(words.get("place.closed")), "{it}");
        assert_eq!(it["detail"], json!("no merge recorded"), "{it}");

        let folded: Vec<(&str, &str, Value)> = drawn["groups"]["folded"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|g| g["count"] != json!(0))
            .map(|g| {
                (
                    g["key"].as_str().unwrap(),
                    g["words"].as_str().unwrap(),
                    g["issues"].clone(),
                )
            })
            .collect();
        let closed = words.get("place.closed");
        assert_eq!(
            folded,
            [
                ("place.closed", closed.as_str(), json!([3, 5, 8, 9, 10])),
                ("place.closed.decided", decided, json!([1])),
                ("place.closed.declined", declined, json!([2, 7])),
                ("place.closed.backlog", backlog, json!([4])),
                ("place.closed.not_landed", not_landed, json!([6])),
            ]
        );
    }
}
