//! Issue 2399: a project with a readable goal ledger, no Issue makibad can start and no run open
//! raises one pending entry for the person, once per starvation.
//!
//! 1. The entry names the starved project and not another one that has a candidate, with its
//!    open Issues counted by reason, and asks the two answers: plan work or leave it idle.
//! 2. A second scan with the state standing adds none.
//! 3. A candidate that appears and goes again makes a new entry; the first, no longer true, is
//!    withdrawn when the candidate appears.
//!
//! `makibad` runs in this process on the stand-in base, as in `tests/triage_stalled.rs`: a close is
//! a `run_closed` appended here, and `gh` is a stand-in script (`MAKIBA_GH`) that answers from
//! files. Each wait is on a recorded event; its 30 s cap is only a hang watchdog.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// `gh <issue|pr> list --repo github.com/<owner>/<name> --state <s> ...`: the file of that read,
/// `[]` without one.
const STAND_IN: &str = r#"#!/bin/sh
what="$1 $2"; shift 2
case "$what" in "issue list"|"pr list") ;; *) echo "unexpected call: $what" >&2; exit 2 ;; esac
repo=; state=
while [ $# -gt 0 ]; do
  case "$1" in
    --repo) repo=$2; shift 2 ;;
    --state) state=$2; shift 2 ;;
    --limit|--json|--search|--base) shift 2 ;;
    *) echo "unexpected argument: $1" >&2; exit 2 ;;
  esac
done
r=${repo#github.com/}
d="$FAKE_GH_DIR/${r%%/*}_${r#*/}"
f="$d/${what%% *}-$state.json"
if [ -e "$f" ]; then cat "$f"; else echo '[]'; fi
"#;

const LEDGER: &str =
    "# Goals\n\n## G1 It runs its own development\n- unmet if: nothing is proposed\n";

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        for d in ["answers", "goals/o", "repos"] {
            std::fs::create_dir_all(home.path().join(d)).unwrap();
        }
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path().join("answers"));
            std::env::set_var("MAKIBA_GOALS_DIR", home.path().join("goals"));
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
            std::env::set_var("MAKIBA_TRIAGE_INTERVAL_MS", "500");
            std::env::set_var("MAKIBA_DOOR", "none");
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

/// `makibad` in this process, stopped when dropped.
struct Daemon {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(), String>>>,
}

impl Daemon {
    fn start(dir: &Path) -> Daemon {
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (dir, stop) = (dir.to_path_buf(), Arc::clone(&stop));
            std::thread::spawn(move || {
                makibad::run_until(&dir, &|| Box::new(Stub::new()) as Box<dyn Base>, stop)
            })
        };
        Daemon {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Waits until `ok` gives a value; the 30 s cap is only a hang watchdog.
fn wait<T>(what: &str, mut ok: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + Duration::from_secs(30);
    while Instant::now() < until {
        if let Some(v) = ok() {
            return v;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for {what}");
}

/// Two projects, named by the test (repositories `o/<name>`), each with a goal ledger. Each test
/// has names of its own, so that the answer and ledger files of two tests never meet, whether they
/// run as processes or as threads of one.
struct World {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    answers: PathBuf,
    w: StateWriter,
}

impl World {
    fn new(busy: &str, idle: &str) -> World {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        for name in [busy, idle] {
            std::fs::create_dir_all(home.join("answers").join(format!("o_{name}"))).unwrap();
            std::fs::write(home.join(format!("goals/o/{name}.md")), LEDGER).unwrap();
            w.ensure_project(name, None, Some(&format!("https://github.com/o/{name}")))
                .unwrap();
        }
        w.upsert_run(&RunUpsert {
            task_id: "closer",
            project_slug: busy,
            title: Some("A run"),
            status: Some("completed"),
            ..Default::default()
        })
        .unwrap();
        World {
            _tmp: tmp,
            dir,
            answers: home.join("answers"),
            w,
        }
    }

    fn db(&self) -> Connection {
        Connection::open(self.dir.join("state.db")).unwrap()
    }

    fn issue(number: i64, labels: &[&str], body: &str) -> Value {
        let labels: Vec<Value> = labels.iter().map(|l| json!({"name": l})).collect();
        json!({"number": number, "title": "An Issue", "body": body, "labels": labels,
               "updatedAt": "2026-01-01T10:00:00Z", "createdAt": "2026-01-01T10:00:00Z",
               "milestone": null, "comments": []})
    }

    fn open_issues(&self, name: &str, issues: &[Value]) {
        std::fs::write(
            self.answers
                .join(format!("o_{name}"))
                .join("issue-open.json"),
            json!(issues).to_string(),
        )
        .unwrap();
    }

    fn start(&self) -> Daemon {
        let d = Daemon::start(&self.dir);
        let db = self.db();
        wait("makibad to start", || {
            db.query_row(
                "SELECT count(*) FROM events WHERE kind = 'dispatcher_started'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .ok()
            .filter(|n| *n > 0)
        });
        d
    }

    /// A close, as the door writes it, and the scan it makes due, which has recorded its entries
    /// when the event is there.
    fn scan(&self) {
        let close = self
            .w
            .append_event(&NewEvent {
                kind: "run_closed",
                actor: Some("secretary"),
                payload: Some(&json!({"task_id": "closer"})),
                run_task_id: Some("closer"),
                ..Default::default()
            })
            .unwrap();
        wait("the scan", || {
            let p: String = self
                .db()
                .query_row(
                    "SELECT payload_json FROM events WHERE kind = 'work_discovery_scanned'
                     ORDER BY id DESC LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .ok()?;
            let p: Value = serde_json::from_str(&p).unwrap();
            (p["through_close_id"] == json!(close) && p["status"] != "error").then_some(())
        });
    }

    /// The questions of the entries for a project with nothing to start, with their status,
    /// oldest first.
    fn entries(&self) -> Vec<(String, String)> {
        let db = self.db();
        let mut st = db
            .prepare(
                "SELECT question, status FROM pending
                 WHERE json_extract(context_json, '$.stop_line') = 'starved_project'
                 ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

#[test]
fn a_project_with_nothing_to_start_is_told_once_per_starvation() {
    let world = World::new("busy", "idle");
    world.open_issues("busy", &[World::issue(1, &[], "Do it.")]);
    world.open_issues(
        "idle",
        &[
            World::issue(7, &["backlog"], "Later."),
            World::issue(8, &[], "Later.\n\nTriage: backlog\n"),
            World::issue(9, &["blocked"], "Held."),
        ],
    );
    let _d = world.start();

    // The project with a candidate does not hide the one without.
    world.scan();
    let entries = world.entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    let (question, status) = &entries[0];
    assert_eq!(status, "escalated");
    assert!(question.contains("idle"), "{question}");
    assert!(!question.contains("busy"), "{question}");
    assert!(question.contains("backlog 2"), "{question}");
    assert!(question.contains("blocked 1"), "{question}");
    assert!(question.contains("Plan work"), "{question}");
    assert!(question.contains("leave it idle"), "{question}");

    // The state stands: nothing again.
    world.scan();
    assert_eq!(world.entries().len(), 1);

    // A candidate appears: the entry is no longer true, and withdrawn. It goes again: a new one.
    world.open_issues(
        "idle",
        &[
            World::issue(7, &["backlog"], "Later."),
            World::issue(10, &[], "Do it."),
        ],
    );
    world.scan();
    let entries = world.entries();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].1, "withdrawn");
    world.open_issues("idle", &[World::issue(7, &["backlog"], "Later.")]);
    world.scan();
    let entries = world.entries();
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert_eq!(entries[1].1, "escalated");
}

#[test]
fn an_open_run_keeps_a_project_from_being_starved() {
    let world = World::new("runbusy", "runidle");
    world.open_issues("runbusy", &[World::issue(1, &[], "Do it.")]);
    world.open_issues("runidle", &[World::issue(7, &["backlog"], "Later.")]);
    world
        .w
        .upsert_run(&RunUpsert {
            task_id: "working",
            project_slug: "runidle",
            title: Some("A run"),
            status: Some("review"),
            ..Default::default()
        })
        .unwrap();
    let _d = world.start();
    world.scan();
    let status: String = world
        .db()
        .query_row(
            "SELECT status FROM runs WHERE task_id = 'working'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(status, "review");
    assert!(world.entries().is_empty(), "{:?}", world.entries());
}

#[test]
fn a_no_is_kept_with_the_open_issues_and_asked_again_only_when_they_change() {
    let world = World::new("noask", "noidle");
    world.open_issues("noask", &[World::issue(1, &[], "Do it.")]);
    world.open_issues("noidle", &[World::issue(7, &["backlog"], "Later.")]);
    let _d = world.start();
    world.scan();
    assert_eq!(world.entries().len(), 1);
    world
        .db()
        .execute(
            "UPDATE pending SET status = 'answered', answer = 'no', answered_by = 'person'
             WHERE json_extract(context_json, '$.stop_line') = 'starved_project'",
            [],
        )
        .unwrap();

    // A task runs and ends with the same open Issues: nothing is raised.
    for status in ["review", "completed"] {
        world
            .w
            .upsert_run(&RunUpsert {
                task_id: "small",
                project_slug: "noidle",
                title: Some("A run"),
                status: Some(status),
                ..Default::default()
            })
            .unwrap();
        world.scan();
    }
    assert_eq!(world.entries().len(), 1, "{:?}", world.entries());

    // An Issue moves from backlog to blocked: still starved, but the set changed.
    world.open_issues("noidle", &[World::issue(7, &["blocked"], "Held.")]);
    world.scan();
    let entries = world.entries();
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert_eq!(entries[1].1, "escalated");
}
