//! Issue 1585: while a pull request is with GitHub (an open stay in the merge queue, or a merge
//! act of makibad awaiting its landing), its hand-merge request is not in `makiba status`, the
//! screen, any needs-you count or the person's call. It is listed again when the queue drops it,
//! and nothing is written or withdrawn for it.
//!
//! The ledger is written directly: a range's task `r1` and a one-off task `t2`, each with a
//! hand-merge request, and an escalated question of `t3` that stays listed throughout. The queue
//! records are appended as events. For the call, makibad runs in this process on the stand-in
//! base and the calls it records are read (a recorded event, with a time cap only as a hang
//! watchdog).

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const HEAD: &str = "cccccccccccccccccccccccccccccccccccccccc";
const REPO: &str = "o/loom";
const NOW_MS: i64 = 1_800_000_000_000;
/// A hang watchdog only: what is waited for is a recorded event.
const WATCHDOG: Duration = Duration::from_secs(60);

static INIT: Once = Once::new();
static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();

/// The process's environment, once, before any test starts a thread: the call's test seams, and
/// the places agents write moved into a folder of the test's own.
fn init() {
    INIT.call_once(|| {
        makibad::process_knowledge();
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        for d in ["repos", "workers", "docs", "share", "config", "goals"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_CALL_GAP_MS", "100");
            std::env::set_var("MAKIBA_CALL_RETRY_MS", "100");
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("MAKIBA_GOALS_DIR", root.join("goals"));
            std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
            std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
            std::env::remove_var("MAKIBA_SECRETARY");
        }
    });
}

struct World {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    w: StateWriter,
    /// The hand-merge request of the range's task `r1`, pull request 11.
    ranged: i64,
    /// The hand-merge request of the one-off task `t2`, pull request 12.
    alone: i64,
    /// The escalated question of `t3`.
    question: i64,
}

impl World {
    fn new() -> World {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(tmp.path()).unwrap().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        w.ensure_project("loom", None, Some("https://github.com/o/loom"))
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO ranges (project_id, issues_json, at_once, budget_tasks, brief_head,
                                     proposed_by, status, approval_mode, approved_by, approved_at)
                 VALUES ((SELECT id FROM projects WHERE slug = 'loom'), '[1]', 1, 5, 'h',
                         'secretary', 'paused', 'acceptance', 'person',
                         strftime('%Y-%m-%dT%H:%M:%fZ','now'))",
                [],
            )
            .unwrap();
        let range = w.conn().last_insert_rowid();
        for task in ["r1", "t2", "t3"] {
            w.upsert_run(&RunUpsert {
                task_id: task,
                project_slug: "loom",
                title: Some("T"),
                status: Some("review"),
                ..Default::default()
            })
            .unwrap();
        }
        w.conn()
            .execute(
                "UPDATE runs SET range_id = ?1 WHERE task_id = 'r1'",
                [range],
            )
            .unwrap();
        append(
            &w,
            "belt_dispatched",
            "r1",
            json!({"range_id": range, "task_id": "r1", "issue": 1}),
        );
        let ranged = entry(
            &w,
            "r1",
            "merge",
            json!({"hand": true, "repo": REPO, "pr": 11, "head": HEAD, "cause": "no_test",
                   "by": "makibad", "range_id": range, "stop_line": "gate"}),
        );
        append(
            &w,
            "belt_stopped",
            "r1",
            json!({"range_id": range, "task_id": "r1", "line": "gate", "reason": "Merge it.",
                   "pending_id": ranged}),
        );
        let alone = entry(
            &w,
            "t2",
            "merge",
            json!({"hand": true, "repo": REPO, "pr": 12, "head": HEAD, "cause": "tests_edited"}),
        );
        let question = entry(&w, "t3", "question", json!({}));
        World {
            _tmp: tmp,
            dir,
            w,
            ranged,
            alone,
            question,
        }
    }

    fn db(&self) -> PathBuf {
        self.dir.join("state.db")
    }

    /// A queue record of pull request `pr`; its event id.
    fn record(&self, kind: &str, task: &str, pr: i64, more: Value) -> i64 {
        let mut payload = json!({"repo": REPO, "pr": pr, "head": HEAD});
        for (k, v) in more.as_object().unwrap() {
            payload[k] = v.clone();
        }
        append(&self.w, kind, task, payload)
    }

    /// Whether every read surface lists the hand-merge request `id` of `task`; they must agree.
    fn listed(&self, id: i64, task: &str) -> bool {
        let status = makiba::status_local::read(&self.db()).unwrap();
        let model = screen::model(&status, NOW_MS, &Words::new("en"));
        let has = |v: &Value| {
            v.as_array()
                .into_iter()
                .flatten()
                .any(|e| e["id"] == json!(id))
        };
        let run = row(&status["runs"], task);
        let mut seen = vec![
            (
                "makiba status",
                status_text(&self.dir).contains(&format!("  #{id} ")),
            ),
            ("pending[]", has(&status["pending"])),
            ("runs[].waiting", !run["waiting"].is_null()),
            ("hand_merges", has(&model["hand_merges"])),
        ];
        if task == "r1" {
            let item = row(&status["ranges"][0]["items"], task);
            let belt = row(&status["belt"], task);
            seen.push(("ranges[].items[]", item["place"] == "waiting_person"));
            seen.push(("belt[].pending_id", belt["pending_id"] == json!(id)));
            seen.push(("belt[].place", belt["place"] == "waiting_person"));
        } else {
            let one_off = row(&model["one_off"], task);
            seen.push(("one_off", one_off["state"] == "needs_you"));
        }
        let first = seen[0].1;
        assert!(
            seen.iter().all(|(_, s)| *s == first),
            "the surfaces disagree on request {id} of {task}: {seen:?}"
        );
        first
    }

    /// The needs-you count of the whole screen and of the project's line.
    fn counts(&self) -> (Value, Value) {
        let status = makiba::status_local::read(&self.db()).unwrap();
        let model = screen::model(&status, NOW_MS, &Words::new("en"));
        (
            model["top"]["needs_you"].clone(),
            model["projects"][0]["line"]["count"].clone(),
        )
    }

    /// Every column of every pending row, and the newest event's id.
    fn ledger(&self) -> (Vec<String>, i64) {
        let c = self.w.conn();
        let rows = c
            .prepare(
                "SELECT json_array(id, run_id, kind, question, status, answer, answered_by,
                                   context_json) FROM pending ORDER BY id",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let newest = c
            .query_row("SELECT max(id) FROM events", [], |r| r.get(0))
            .unwrap();
        (rows, newest)
    }
}

fn append(w: &StateWriter, kind: &str, task: &str, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: Some(task),
        ..Default::default()
    })
    .unwrap()
}

/// An escalated pending entry of `task`.
fn entry(w: &StateWriter, task: &str, kind: &str, context: Value) -> i64 {
    w.conn()
        .execute(
            "INSERT INTO pending (run_id, kind, question, context_json, status)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, ?3, ?4, 'escalated')",
            rusqlite::params![task, kind, format!("For {task}?"), context.to_string()],
        )
        .unwrap();
    w.conn().last_insert_rowid()
}

/// The row of `task` in a list of the read surface.
fn row<'a>(list: &'a Value, task: &str) -> &'a Value {
    list.as_array()
        .and_then(|a| a.iter().find(|r| r["task_id"] == task))
        .unwrap_or_else(|| panic!("no row of {task} in {list}"))
}

/// What the person's `makiba status` prints.
fn status_text(dir: &Path) -> String {
    let out = Command::new(MAKIBA)
        .arg("status")
        .env("MAKIBA_STATE_DIR", dir)
        .env("MAKIBA_PERSON_KEY", dir.join("no-person.key"))
        .env("MAKIBA_GATE_KEY", dir.join("no-gate.key"))
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_PORT", "0")
        .env("MAKIBA_BASE", "stub")
        .env_remove("MAKIBA_AGENT_KEY")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        text.contains("pending:"),
        "status printed no pending part: {text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    text
}

#[test]
fn a_queued_pull_requests_request_is_not_listed_until_the_queue_drops_it() {
    let o = World::new();
    assert!(o.listed(o.ranged, "r1"));
    assert!(o.listed(o.alone, "t2"));
    assert_eq!(o.counts(), (json!(3), json!(3)));

    for (task, pr) in [("r1", 11), ("t2", 12)] {
        o.record(
            "merge_queue_entered",
            task,
            pr,
            json!({"attempt": null, "entry": null}),
        );
    }
    let before = o.ledger();
    assert!(!o.listed(o.ranged, "r1"));
    assert!(!o.listed(o.alone, "t2"));
    assert_eq!(o.counts(), (json!(1), json!(1)));
    assert!(status_text(&o.dir).contains(&format!("  #{} ", o.question)));
    assert_eq!(o.ledger(), before, "reading wrote to the ledger");

    // Only the pull request the queue drops is listed again.
    o.record(
        "merge_dequeued",
        "r1",
        11,
        json!({"attempt": null, "why": "left the queue"}),
    );
    assert!(o.listed(o.ranged, "r1"));
    assert!(!o.listed(o.alone, "t2"));
    assert_eq!(o.counts(), (json!(2), json!(2)));
}

#[test]
fn a_merge_act_awaiting_its_landing_hides_the_request() {
    let o = World::new();
    let attempt = || o.record("merge_attempted", "t2", 12, json!({}));
    let outcome = |kind: &str, attempt: i64| {
        o.record(kind, "t2", 12, json!({"attempt": attempt}));
    };

    let a = attempt();
    assert!(!o.listed(o.alone, "t2"), "an attempt with no outcome");
    outcome("merge_failed", a);
    assert!(o.listed(o.alone, "t2"), "a failed attempt");

    let a = attempt();
    outcome("merge_enqueued", a);
    assert!(!o.listed(o.alone, "t2"), "enqueued");
    o.record(
        "merge_dequeued",
        "t2",
        12,
        json!({"attempt": a, "why": "left the queue"}),
    );
    assert!(o.listed(o.alone, "t2"), "dequeued");

    let a = attempt();
    outcome("merge_done", a);
    assert!(!o.listed(o.alone, "t2"), "merged, its landing not yet read");
    // The act of one pull request says nothing of another's request.
    assert!(o.listed(o.ranged, "r1"));
}

/// The `pending_ids` of every call recorded, oldest first.
fn calls(db: &Path) -> Vec<Vec<i64>> {
    let c = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    c.busy_timeout(Duration::from_secs(5)).unwrap();
    let mut q = c
        .prepare("SELECT payload_json FROM events WHERE kind = 'notify_failed' ORDER BY id")
        .unwrap();
    q.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|p| {
            let v: Value = serde_json::from_str(&p.unwrap()).unwrap();
            v["pending_ids"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_i64)
                .collect()
        })
        .collect()
}

/// Wait for the first recorded call that names `id`.
fn wait_call(db: &Path, id: i64) -> Vec<i64> {
    let until = Instant::now() + WATCHDOG;
    loop {
        if let Some(call) = calls(db).into_iter().find(|ids| ids.contains(&id)) {
            return call;
        }
        assert!(
            Instant::now() < until,
            "no call names {id}: {:?}",
            calls(db)
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_call_leaves_a_queued_request_out_until_the_queue_drops_it() {
    let o = World::new();
    for (task, pr) in [("r1", 11), ("t2", 12)] {
        o.record(
            "merge_queue_entered",
            task,
            pr,
            json!({"attempt": null, "entry": null}),
        );
    }
    // The person's command is set to a file that is not there: the call is refused before any
    // process starts, on every host, and `notify_failed` names the entries it was for.
    o.w.append_event(&NewEvent {
        kind: "config_set",
        actor: Some("person"),
        payload: Some(&json!({"project": "", "key": "notify_command",
                              "value": "/nonexistent/makiba-1585-call"})),
        ..Default::default()
    })
    .unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let daemon = {
        let (dir, stop) = (o.dir.clone(), Arc::clone(&stop));
        std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), stop))
    };
    assert_eq!(
        wait_call(&o.db(), o.question),
        [o.question],
        "the first call"
    );

    o.record(
        "merge_dequeued",
        "t2",
        12,
        json!({"attempt": null, "why": "left the queue"}),
    );
    let after = wait_call(&o.db(), o.alone);
    assert!(
        !after.contains(&o.ranged),
        "the call after the drop names the request still queued: {after:?}"
    );
    assert!(
        calls(&o.db()).iter().all(|ids| !ids.contains(&o.ranged)),
        "{:?}",
        calls(&o.db())
    );

    stop.store(true, Ordering::SeqCst);
    daemon.join().unwrap().unwrap();
}
