//! Issue 273: `makiba metrics [--from <time>] [--to <time>] [--json]` counts the runs, pull
//! requests, CI results and stops recorded from `--from` on and before `--to`, from the events,
//! and what each of those stops was answered, from its pending entry. A pull request and a stop
//! count once, at their first record. No `makibad` runs here: the ledger is written with
//! `StateWriter`.

use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const BEFORE: &str = "2026-01-31T23:59:59.999Z";
const FIRST: &str = "2026-02-01T00:00:00.000Z";
const INSIDE: &str = "2026-02-10T12:00:00.000Z";
const END: &str = "2026-03-01T00:00:00.000Z";

struct Org {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Org {
    fn new() -> (Org, StateWriter) {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        for d in ["state", "config"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let w = StateWriter::open(&root.join("state/state.db")).unwrap();
        w.ensure_project("acme", None, Some("https://github.com/acme/widget"))
            .unwrap();
        for task in ["t1", "t2"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "acme",
                title: Some("Metrics"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        }
        (Org { _tmp: tmp, root }, w)
    }

    fn cli(&self, args: &[&str]) -> Output {
        Command::new(MAKIBA)
            .args(args)
            .env("MAKIBA_STATE_DIR", self.root.join("state"))
            .env("MAKIBA_PERSON_KEY", self.root.join("config/person.key"))
            .env("MAKIBA_GATE_KEY", self.root.join("config/gate.key"))
            .env("MAKIBA_APPROVAL_KEY", self.root.join("config/approval.key"))
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_BASE", "stub")
            .env_remove("MAKIBA_MERGE_APPROVAL_MODE")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.cli(args);
        assert!(
            out.status.success(),
            "makiba {args:?} failed: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut all = vec!["metrics", "--json"];
        all.extend(args);
        serde_json::from_str(&self.ok(&all)).unwrap()
    }
}

fn event(w: &StateWriter, at: &str, kind: &str, task: Option<&str>, payload: Value) {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: task,
        occurred_at: Some(at),
        ..Default::default()
    })
    .unwrap();
}

/// A pending entry of `status`, and the `belt_stopped` of it on `line` at `at`.
fn stop(w: &StateWriter, at: &str, line: &str, status: &str, answer: Option<&str>) {
    w.conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status, answer)
             VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 'question', 'q', '{}', ?1, ?2)",
            [Some(status), answer],
        )
        .unwrap();
    let id = w.conn().last_insert_rowid();
    event(
        w,
        at,
        "belt_stopped",
        Some("t1"),
        json!({"range_id": 1, "task_id": "t1", "line": line, "pending_id": id}),
    );
}

fn pull(pr: i64) -> Value {
    json!({"repo": "Acme/widget", "pr": pr})
}

fn ledger() -> Org {
    let (org, w) = Org::new();
    // Before the period: none of these counts.
    event(&w, BEFORE, "delegate_sent", Some("t1"), json!({}));
    event(&w, BEFORE, "worker_spawn_failed", Some("t1"), json!({}));
    event(&w, BEFORE, "pr_opened", Some("t1"), pull(1));
    stop(&w, BEFORE, "budget", "answered", Some("yes"));
    // In it, the first instant included.
    event(&w, FIRST, "delegate_sent", Some("t1"), json!({}));
    event(&w, INSIDE, "delegate_sent", Some("t2"), json!({}));
    event(&w, INSIDE, "worker_spawn_failed", Some("t2"), json!({}));
    event(&w, INSIDE, "worker_spawn_failed", None, json!({}));
    // Pull request 1 was opened before the period; 2 is recorded by two runs.
    event(&w, INSIDE, "pr_opened", Some("t2"), pull(1));
    event(&w, INSIDE, "pr_opened", Some("t1"), pull(2));
    event(
        &w,
        INSIDE,
        "pr_opened",
        Some("t2"),
        json!({"repo": "acme/widget", "pr": 2}),
    );
    event(&w, INSIDE, "pr_merged", Some("t1"), pull(2));
    event(&w, INSIDE, "pr_merged", Some("t2"), pull(2));
    event(&w, INSIDE, "pr_closed", Some("t1"), pull(1));
    for status in ["passed", "passed", "failed"] {
        event(
            &w,
            INSIDE,
            "ci_completed",
            Some("t1"),
            json!({"status": status}),
        );
    }
    event(&w, INSIDE, "ci_watch_failed", Some("t1"), json!({}));
    event(
        &w,
        INSIDE,
        "run_closed",
        Some("t1"),
        json!({"status": "completed"}),
    );
    event(
        &w,
        INSIDE,
        "run_closed",
        Some("t2"),
        json!({"status": "abandoned"}),
    );
    stop(&w, INSIDE, "decision", "answered", Some("yes"));
    stop(&w, INSIDE, "decision", "answered", Some("no"));
    stop(&w, INSIDE, "ci", "withdrawn", None);
    stop(&w, INSIDE, "ci", "escalated", None);
    for answer in ["passed", "approved", "refused", "merged"] {
        stop(&w, INSIDE, "merge", "answered", Some(answer));
    }
    // At the end of the period and after: excluded.
    event(&w, END, "delegate_sent", Some("t1"), json!({}));
    event(
        &w,
        END,
        "ci_completed",
        Some("t1"),
        json!({"status": "failed"}),
    );
    stop(&w, END, "budget", "answered", Some("no"));
    org
}

#[test]
fn a_period_is_counted_from_its_first_instant_to_before_its_end() {
    let org = ledger();
    let r = org.json(&["--from", "2026-02-01", "--to", "2026-03-01"]);
    assert_eq!(
        r,
        json!({
            "period": {"from": FIRST, "to": END},
            "runs": {"dispatched": 2,
                     "closed": {"total": 2, "by_status": {"abandoned": 1, "completed": 1}}},
            "failed_launches": 2,
            "pull_requests": {"opened": 1, "landed": 1, "closed": 1},
            "ci": {"completed": {"total": 3, "by_status": {"failed": 1, "passed": 2}},
                   "watch_failed": 1},
            "stops": {"total": 8, "by_line": {"ci": 2, "decision": 2, "merge": 4},
                      "answers": {"approved": 1, "merged": 1, "no": 1, "passed": 1,
                                  "refused": 1, "waiting": 1, "withdrawn": 1, "yes": 1}},
        })
    );
}

#[test]
fn the_text_gives_the_same_counts() {
    let org = ledger();
    let text = org.ok(&["metrics", "--from", "2026-02-01", "--to", "2026-03-01"]);
    assert_eq!(
        text,
        "metrics, from 2026-02-01T00:00:00.000Z to 2026-03-01T00:00:00.000Z\n\
         runs dispatched: 2\n\
         runs closed: 2 (abandoned=1 completed=1)\n\
         failed launches: 2\n\
         pull requests opened: 1\n\
         pull requests landed: 1\n\
         pull requests closed without a merge: 1\n\
         CI results: 3 (failed=1 passed=2)\n\
         CI watches failed: 1\n\
         stops: 8 (ci=2 decision=2 merge=4)\n\
         answers to those stops: (approved=1 merged=1 no=1 passed=1 refused=1 \
         waiting=1 withdrawn=1 yes=1)\n"
    );
}

#[test]
fn with_no_bounds_every_record_counts_and_an_empty_ledger_counts_nothing() {
    let all = ledger().json(&[]);
    assert_eq!(all["period"], json!({"from": null, "to": null}));
    assert_eq!(all["runs"]["dispatched"], 4);
    assert_eq!(all["pull_requests"]["opened"], 2);
    assert_eq!(all["stops"]["total"], 10);
    let (empty, _w) = Org::new();
    let text = empty.ok(&["metrics"]);
    assert!(
        text.starts_with("metrics, from the first event to now\n"),
        "{text}"
    );
    assert!(
        text.ends_with("stops: 0\nanswers to those stops: none\n"),
        "{text}"
    );
}

#[test]
fn a_bound_that_is_no_date_is_refused() {
    let (org, _w) = Org::new();
    let out = org.cli(&["metrics", "--from", "yesterday"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("from is a date or a date and time, not yesterday"),
        "{err}"
    );
}
