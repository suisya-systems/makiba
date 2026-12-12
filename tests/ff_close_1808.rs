//! Issue 1808: a landed task closes when the newest done report of its worker is the one-line
//! fast-forward report of a branch brought up to date, if the done report before it declared
//! nothing open; a fast-forward report is no new work. Unsaved work still refuses the close.
//!
//! In process, on a state database of its own: the door, the PR watch and a stand-in `gh`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::merge;
use makiba::daemon::prwatch::{self, PrWatch};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const WATCHDOG: Duration = Duration::from_secs(60);
const HEAD: &str = "1111111111111111111111111111111111111111";
const MERGE: &str = "2222222222222222222222222222222222222222";
const SLUG: &str = "p1808";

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

struct Org {
    tmp: tempfile::TempDir,
    w: StateWriter,
    door: Door,
    watch: PrWatch,
}

struct Task {
    name: &'static str,
    run: i64,
    key: String,
    pr: i64,
}

impl Org {
    fn new() -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(SLUG, None, Some(&format!("https://github.com/o/{SLUG}")))
            .unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        Org {
            tmp,
            w,
            door,
            watch: PrWatch::from_env(),
        }
    }

    fn repo(&self) -> String {
        format!("o/{SLUG}")
    }

    fn workplace(&self, task: &str) -> PathBuf {
        self.tmp.path().join("work").join(task)
    }

    /// A code run in use with a launch whose work tree does not exist.
    fn task(&self, name: &'static str, pr: i64) -> Task {
        let run = self
            .w
            .upsert_run(&RunUpsert {
                task_id: name,
                project_slug: SLUG,
                title: Some(name),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        self.w
            .conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, ?2, 'code', 'fake', '', ?3, 'verified')",
                rusqlite::params![
                    run,
                    format!("s-{name}"),
                    self.workplace(name).to_str().unwrap()
                ],
            )
            .unwrap();
        let key = issue_key(&self.w, Role::Worker, &format!("w-{name}"), Some(run), None).unwrap();
        Task { name, run, key, pr }
    }

    fn report(&self, t: &Task, text: &str, more: Value) -> Response {
        let mut args = json!({"task": t.name, "state": "done", "text": text});
        for (k, v) in more.as_object().into_iter().flatten() {
            args[k] = v.clone();
        }
        self.door.handle(Some(&t.key), "report", args, None, true)
    }

    fn fast_forward(&self, t: &Task, head: &str) {
        self.report(
            t,
            &format!("fast-forwarded to {head}, nothing committed"),
            json!({}),
        )
        .unwrap();
    }

    /// makibad's merge, as the act records it, then the PR watch up to the landing.
    fn land(&mut self, t: &Task) {
        prwatch::register(&self.w, "pr_opened", t.name, &self.repo(), t.pr, HEAD).unwrap();
        let attempt = self.event(
            t,
            "merge_attempted",
            json!({"repo": self.repo(), "pr": t.pr, "head": HEAD, "method": "squash",
                       "task_id": t.name, "boot": merge::boot()}),
        );
        self.event(
            t,
            "merge_done",
            json!({"attempt": attempt, "merge_commit": MERGE}),
        );
        let until = Instant::now() + WATCHDOG;
        while self.count(t, "pr_merged") == 0 {
            self.watch.pass(&self.w).unwrap();
            assert!(Instant::now() < until, "no landing of {}", t.name);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn event(&self, t: &Task, kind: &str, payload: Value) -> i64 {
        self.w
            .append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some(t.name),
                ..Default::default()
            })
            .unwrap()
    }

    fn count(&self, t: &Task, kind: &str) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM events WHERE run_id = ?1 AND kind = ?2",
                rusqlite::params![t.run, kind],
                |r| r.get(0),
            )
            .unwrap()
    }

    fn status(&self, t: &Task) -> String {
        self.w
            .conn()
            .query_row("SELECT status FROM runs WHERE id = ?1", [t.run], |r| {
                r.get(0)
            })
            .unwrap()
    }
}

#[test]
fn a_fast_forward_report_after_the_declared_done_closes_the_landed_task() {
    let mut org = Org::new();
    let t = org.task("ff-close", 1);
    org.report(
        &t,
        "finished",
        json!({"nothing_open": true, "lessons": "Lessons: none matched"}),
    )
    .unwrap();
    org.fast_forward(&t, MERGE);
    org.land(&t);
    assert_eq!(org.status(&t), "completed");
    assert_eq!(org.count(&t, "run_closed"), 1);
}

#[test]
fn a_fast_forward_report_does_not_hide_what_the_report_before_it_left_open() {
    let mut org = Org::new();
    let t = org.task("ff-open", 2);
    org.report(&t, "finished", json!({"lessons": "Lessons: none matched"}))
        .unwrap();
    org.fast_forward(&t, MERGE);
    org.land(&t);
    assert_eq!(org.status(&t), "review");
    assert_eq!(org.count(&t, "run_closed"), 0);
}

#[test]
fn a_report_that_says_more_than_the_fast_forward_is_new_work() {
    let mut org = Org::new();
    let t = org.task("ff-more", 3);
    org.report(
        &t,
        "finished",
        json!({"nothing_open": true, "lessons": "Lessons: none matched"}),
    )
    .unwrap();
    // The door asks a code run's longer report for `lessons`; a document run's passes without,
    // so the report that says more is sent as one, and the run is a code run again at its landing.
    let kind = |kind: &str| {
        org.w
            .conn()
            .execute(
                "UPDATE run_launch SET kind = ?1 WHERE run_id = ?2",
                rusqlite::params![kind, t.run],
            )
            .unwrap();
    };
    kind("document");
    org.report(
        &t,
        &format!("fast-forwarded to {MERGE}, nothing committed; one follow-up"),
        json!({}),
    )
    .unwrap();
    kind("code");
    org.land(&t);
    assert_eq!(org.status(&t), "review");
}

#[test]
fn unsaved_work_still_refuses_the_close_after_a_fast_forward_report() {
    let mut org = Org::new();
    let t = org.task("ff-unsaved", 4);
    org.report(
        &t,
        "finished",
        json!({"nothing_open": true, "lessons": "Lessons: none matched"}),
    )
    .unwrap();
    org.fast_forward(&t, MERGE);
    // A work tree makibad cannot read as saved.
    std::fs::create_dir_all(org.workplace("ff-unsaved")).unwrap();
    org.land(&t);
    assert_eq!(org.status(&t), "review");
    assert_eq!(org.count(&t, "run_closed"), 0);
}
