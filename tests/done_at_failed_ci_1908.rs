//! Issue 1908: a worker's done report that names a head whose latest CI result failed is refused
//! at the report, saying what to do, before any landing is asked for it. A head whose CI passed,
//! is running again, failed only in an approvable acceptance, or is the declared test commit is
//! taken as before; so is a head with no CI result. The results are read across the runs of the
//! project, so a task that continues another task's pull request is held to them too.
//!
//! In process, on a state database of its own: the door and the PR watch's own writers.

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::prwatch;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::sync::{Arc, Once, OnceLock};

const HEAD: &str = "1111111111111111111111111111111111111111";
const HEAD2: &str = "3333333333333333333333333333333333333333";
const OTHER: &str = "4444444444444444444444444444444444444444";
const SLUG: &str = "p1908";
const PR: i64 = 7;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

fn init() {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        for d in ["repos", "workers", "knowledge"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: set once, before any test of this file reads the environment.
        unsafe {
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", root.join("knowledge"));
        }
    });
}

struct Org {
    _tmp: tempfile::TempDir,
    w: StateWriter,
    door: Door,
}

struct Task {
    name: &'static str,
    run: i64,
    key: String,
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
        Org { _tmp: tmp, w, door }
    }

    fn repo(&self) -> String {
        format!("o/{SLUG}")
    }

    /// A code run in use, with a launch whose work tree does not exist.
    fn task(&self, name: &'static str) -> Task {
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
                    format!("/nonexistent/work/{name}")
                ],
            )
            .unwrap();
        let key = issue_key(&self.w, Role::Worker, &format!("w-{name}"), Some(run), None).unwrap();
        Task { name, run, key }
    }

    /// The pull request recorded at `head` by `t`, as `pr opened` does: its watch is running.
    fn opened(&self, t: &Task, head: &str) {
        prwatch::register(&self.w, "pr_opened", t.name, &self.repo(), PR, head).unwrap();
    }

    /// A new head of the pull request, as `pr pushed` does: the older head's watch is superseded.
    fn pushed(&self, t: &Task, head: &str) {
        prwatch::register(&self.w, "fix_pushed", t.name, &self.repo(), PR, head).unwrap();
    }

    /// The running watch of `head` and its activation.
    fn watch(&self, head: &str) -> (i64, String) {
        self.w
            .conn()
            .query_row(
                "SELECT id, started_at FROM pr_watches
                 WHERE head_oid = ?1 AND status = 'watching' ORDER BY id DESC LIMIT 1",
                [head],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    /// A failed result of the running watch of `head`, written by the watch's own writer.
    fn failed(&self, head: &str, approvable: bool) {
        let (id, stamp) = self.watch(head);
        prwatch::record_failed_result(&self.w, id, &stamp, &self.repo(), PR, head, approvable)
            .unwrap();
    }

    /// A passed result of the running watch of `head`: the row concluded and its event.
    fn passed(&self, t: &Task, head: &str) {
        let (id, _) = self.watch(head);
        self.w
            .conn()
            .execute(
                "UPDATE pr_watches SET status = 'completed', conclusion = 'passed',
                   finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?1",
                [id],
            )
            .unwrap();
        self.event(
            t,
            "ci_completed",
            json!({"repo": self.repo(), "pr": PR, "head_oid": head, "status": "passed",
                   "fail_count": 0, "pending_count": 0, "total_checks": 2}),
        );
    }

    /// A watch of `head` that ended without a result: the row failed and its event.
    fn watch_failed(&self, t: &Task, head: &str) {
        let (id, _) = self.watch(head);
        self.w
            .conn()
            .execute(
                "UPDATE pr_watches SET status = 'failed', conclusion = NULL,
                   finished_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?1",
                [id],
            )
            .unwrap();
        self.event(
            t,
            "ci_watch_failed",
            json!({"repo": self.repo(), "pr": PR, "head_oid": head, "reason": "timeout"}),
        );
    }

    /// `pr rerun` of `head`: its watch runs again.
    fn rerun(&self, t: &Task, head: &str) {
        prwatch::rerun(&self.w, t.name, &self.repo(), PR, head)
            .unwrap()
            .unwrap();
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

    fn report(&self, t: &Task, head: &str) -> Response {
        let args = json!({"task": t.name, "state": "done",
                          "text": format!("Done: the change is committed at {head}"),
                          "lessons": "Lessons: none matched"});
        self.door.handle(Some(&t.key), "report", args, None, true)
    }

    fn reported(&self, t: &Task) -> i64 {
        self.w
            .conn()
            .query_row(
                "SELECT count(*) FROM events WHERE run_id = ?1 AND kind = 'worker_reported'",
                [t.run],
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

    /// The done report of `t` at `head` is refused, says what to do and leaves nothing behind.
    fn refused(&self, t: &Task, head: &str) {
        let e = self.report(t, head).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
        assert!(e.message.contains(&head[..7]), "{e:?}");
        assert!(e.message.contains(".github/"), "{e:?}");
        assert!(e.message.contains("fix"), "{e:?}");
        assert_eq!(self.reported(t), 0);
        assert_eq!(self.status(t), "in_use");
    }

    /// The done report of `t` at `head` is taken as before.
    fn taken(&self, t: &Task, head: &str) {
        let r = self.report(t, head);
        assert!(r.is_ok(), "{r:?}");
        assert_eq!(self.reported(t), 1);
        assert_eq!(self.status(t), "review");
    }
}

#[test]
fn a_done_report_at_a_head_whose_latest_ci_failed_is_refused() {
    let org = Org::new();
    let t = org.task("failed");
    org.opened(&t, HEAD);
    org.failed(HEAD, false);
    org.refused(&t, HEAD);
}

#[test]
fn a_continued_pull_request_is_held_to_the_result_recorded_by_the_earlier_run() {
    let org = Org::new();
    let first = org.task("first");
    org.opened(&first, HEAD);
    org.failed(HEAD, false);
    let next = org.task("next");
    org.refused(&next, HEAD);
}

#[test]
fn an_earlier_approvable_failure_does_not_cover_a_later_failure_at_the_same_head() {
    let org = Org::new();
    let t = org.task("approvable-then-not");
    org.opened(&t, HEAD);
    org.failed(HEAD, true);
    org.rerun(&t, HEAD);
    org.failed(HEAD, false);
    org.refused(&t, HEAD);
}

#[test]
fn a_rerun_whose_watch_ended_without_a_result_leaves_the_failure() {
    let org = Org::new();
    let t = org.task("rerun-ended");
    org.opened(&t, HEAD);
    org.failed(HEAD, false);
    org.rerun(&t, HEAD);
    org.watch_failed(&t, HEAD);
    org.refused(&t, HEAD);
}

#[test]
fn a_rerun_superseded_by_a_newer_head_leaves_the_failure() {
    let org = Org::new();
    let t = org.task("rerun-superseded");
    org.opened(&t, HEAD);
    org.failed(HEAD, false);
    org.rerun(&t, HEAD);
    org.pushed(&t, HEAD2);
    org.refused(&t, HEAD);
}

#[test]
fn a_done_report_at_a_head_whose_ci_passed_is_taken() {
    let org = Org::new();
    let t = org.task("passed");
    org.opened(&t, HEAD);
    org.passed(&t, HEAD);
    org.taken(&t, HEAD);
}

#[test]
fn a_done_report_at_a_head_whose_ci_runs_again_is_taken() {
    let org = Org::new();
    let t = org.task("rerunning");
    org.opened(&t, HEAD);
    org.failed(HEAD, false);
    org.rerun(&t, HEAD);
    org.taken(&t, HEAD);
}

#[test]
fn a_done_report_at_a_head_failed_only_in_an_approvable_acceptance_is_taken() {
    let org = Org::new();
    let t = org.task("approvable");
    org.opened(&t, HEAD);
    org.failed(HEAD, true);
    org.taken(&t, HEAD);
}

#[test]
fn a_done_report_at_the_declared_test_commit_is_taken() {
    let org = Org::new();
    let t = org.task("test-commit");
    org.event(
        &t,
        "branch_pushed",
        json!({"task_id": t.name, "branch": format!("makiba/{}", t.name), "head": HEAD,
               "test_commit": true}),
    );
    org.opened(&t, HEAD);
    org.failed(HEAD, false);
    org.taken(&t, HEAD);
}

#[test]
fn a_done_report_at_a_head_with_no_ci_result_is_taken() {
    let org = Org::new();
    let t = org.task("other-head");
    org.opened(&t, OTHER);
    org.failed(OTHER, false);
    org.taken(&t, HEAD);
}
