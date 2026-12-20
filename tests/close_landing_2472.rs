//! Issue 2472: a task closed around its merge carries the landing makibad observed.
//!
//! Everything runs in this process on a state database of its own: the door and the PR watch.
//! `gh` is a stand-in script that reads a pull request as merged.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::merge;
use makiba::daemon::prwatch::{self, PrWatch};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const HEAD: &str = "1111111111111111111111111111111111111111";
const MERGE: &str = "2222222222222222222222222222222222222222";
const SLUG: &str = "p2472";

const STAND_IN: &str = r#"#!/bin/sh
case "$*" in
  *timelineItems*)
    echo '{"data":{"repository":{"pullRequest":{"state":"MERGED","mergedAt":"2026-12-08T00:00:00Z","mergedBy":{"login":"owner"},"headRefOid":"1111111111111111111111111111111111111111","mergeCommit":{"oid":"2222222222222222222222222222222222222222"},"title":"T"}}}}' ;;
  "pr view"*)
    echo '{"state":"MERGED","mergedAt":"2026-12-08T00:00:00Z","mergedBy":{"login":"owner"},"headRefOid":"1111111111111111111111111111111111111111","mergeCommit":{"oid":"2222222222222222222222222222222222222222"},"title":"T"}' ;;
  *check-runs*) echo '{"name":"ci","status":"in_progress","conclusion":null}' ;;
  */status*) ;;
  *actions/runs*) echo in_progress ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

fn init() {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        for d in ["repos", "workers", "knowledge"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: set once, before any test of this file reads the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"));
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "20");
            std::env::set_var("MAKIBA_LANDING_RETRY_MS", "0");
            std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
        }
    });
}

#[test]
fn a_close_between_the_merge_act_and_the_landing_read_carries_the_landing() {
    init();
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project(SLUG, None, Some(&format!("https://github.com/o/{SLUG}")))
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    let run = w
        .upsert_run(&RunUpsert {
            task_id: "probe",
            project_slug: SLUG,
            title: Some("probe"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
    let key = issue_key(&w, Role::Worker, "w-probe", Some(run), None).unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 's-probe', 'code', 'fake', '', ?2, 'verified')",
            rusqlite::params![run, tmp.path().join("work").to_str().unwrap()],
        )
        .unwrap();
    door.handle(
        Some(&key),
        "report",
        json!({"task": "probe", "state": "done", "text": "finished",
               "lessons": "Lessons: none matched"}),
        None,
        true,
    )
    .unwrap();
    prwatch::register(&w, "pr_opened", "probe", &format!("o/{SLUG}"), 7, HEAD).unwrap();
    let ev = |kind: &str, p: Value| {
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&p),
            run_task_id: Some("probe"),
            ..Default::default()
        })
        .unwrap()
    };
    let a = ev(
        "merge_attempted",
        json!({"repo": format!("o/{SLUG}"), "pr": 7, "head": HEAD, "method": "squash",
               "task_id": "probe", "boot": merge::boot()}),
    );
    ev("merge_done", json!({"attempt": a, "merge_commit": MERGE}));
    let r = door.handle(
        Some(&secretary),
        "close",
        json!({"task_id": "probe"}),
        None,
        true,
    );
    assert!(r.is_ok(), "{r:?}");
    let closed_payload = |w: &StateWriter| -> Value {
        let p: String = w
            .conn()
            .query_row(
                "SELECT payload_json FROM events WHERE run_id = ?1 AND kind = 'run_closed'",
                [run],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&p).unwrap()
    };
    // The landing makibad's own merge act recorded is on the close, before the watch read it.
    let landing = closed_payload(&w)["landing"].clone();
    assert_eq!(landing["state"], "merge_done", "{landing}");
    assert_eq!(landing["repo"], format!("o/{SLUG}"));
    assert_eq!(landing["pr"], 7);
    assert_eq!(landing["merge_commit"], MERGE);
    assert_eq!(landing["by"], "makibad");
    assert!(landing["at"].is_string(), "{landing}");
    let mut watch = PrWatch::from_env();
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        watch.pass(&w).unwrap();
        let n: i64 = w
            .conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind = 'pr_merged'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        if n > 0 || Instant::now() > until {
            eprintln!("pr_merged count {n}");
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // The landing the watch observes after the close is recorded on the closed task too.
    let (n, by): (i64, String) = w
        .conn()
        .query_row(
            "SELECT count(*), max(json_extract(payload_json, '$.merged_by')) FROM events
             WHERE run_id = ?1 AND kind = 'pr_merged'",
            [run],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((n, by.as_str()), (1, "owner"));
}

/// A task closed as completed while its pull request is open records that it was open.
#[test]
fn a_close_with_the_pull_request_open_records_that_it_was_open() {
    init();
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project(SLUG, None, Some(&format!("https://github.com/o/{SLUG}")))
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    let run = w
        .upsert_run(&RunUpsert {
            task_id: "open",
            project_slug: SLUG,
            title: Some("open"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
    let key = issue_key(&w, Role::Worker, "w-open", Some(run), None).unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 's-open', 'code', 'fake', '', ?2, 'verified')",
            rusqlite::params![run, tmp.path().join("work").to_str().unwrap()],
        )
        .unwrap();
    door.handle(
        Some(&key),
        "report",
        json!({"task": "open", "state": "done", "text": "finished",
               "lessons": "Lessons: none matched"}),
        None,
        true,
    )
    .unwrap();
    prwatch::register(&w, "pr_opened", "open", &format!("o/{SLUG}"), 9, HEAD).unwrap();
    door.handle(
        Some(&secretary),
        "close",
        json!({"task_id": "open"}),
        None,
        true,
    )
    .unwrap();
    let p: String = w
        .conn()
        .query_row(
            "SELECT payload_json FROM events WHERE run_id = ?1 AND kind = 'run_closed'",
            [run],
            |r| r.get(0),
        )
        .unwrap();
    let landing = serde_json::from_str::<Value>(&p).unwrap()["landing"].clone();
    assert_eq!(landing["state"], "open", "{landing}");
    assert_eq!(landing["pr"], 9);
}
