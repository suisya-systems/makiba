//! Issue 1454: the triage notices stalled Issues and runs.
//!
//! Each scan lists, in the `stalled` field of its `work_discovery_scanned` event, the open Issues
//! not updated for 14 days (the default of `MAKIBA_TRIAGE_STALLED_ISSUE_MS`) and the open runs with
//! no event for `MAKIBA_TRIAGE_STALLED_RUN_MS` (2 hours here), with the last time as evidence, and
//! tells the secretary of each once, to be filed as an Issue labelled triage.
//!
//! 1. What is a stall and what is not.
//! 2. A stall is told once: over a second scan, a failed one and a goal ledger that could not be
//!    read. An Issue updated and silent again is a new stall.
//! 3. At most ten are told at a time, and the rest at the next scan.
//!
//! `makibad` runs in this process on the stand-in base, as in `tests/triage_left_out_notice.rs`: a
//! close is a `run_closed` appended here, and `gh` is a stand-in script (`MAKIBA_GH`) that answers
//! from files. Times are set an hour or more from what they are compared with. A
//! scan beside those the closes make due changes no answer here. Each wait is on a
//! recorded event; its 30 s cap is only a hang watchdog.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// `gh <issue|pr> list --repo github.com/<owner>/<name> --state <s> ...`: the file of that read,
/// `[]` without one. A repository with a file `fail` answers nothing and fails.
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
if [ -e "$d/fail" ]; then echo "no answer" >&2; exit 1; fi
f="$d/${what%% *}-$state.json"
if [ -e "$f" ]; then cat "$f"; else echo '[]'; fi
"#;

const LEDGER: &str =
    "# Goals\n\n## G1 It runs its own development\n- unmet if: nothing is proposed\n";

/// The run time of these tests, set before any `makibad` starts: 2 hours.
const RUN_MS: &str = "7200000";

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
            std::env::remove_var("MAKIBA_TRIAGE_STALLED_ISSUE_MS");
            std::env::set_var("MAKIBA_TRIAGE_STALLED_RUN_MS", RUN_MS);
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

/// A project `name` with the repository `o/<name>`, a goal ledger and a closed run `closer`.
struct Org {
    _tmp: tempfile::TempDir,
    name: &'static str,
    dir: PathBuf,
    answers: PathBuf,
    ledger: PathBuf,
    w: StateWriter,
}

impl Org {
    fn new(name: &'static str) -> Org {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let answers = home.join("answers").join(format!("o_{name}"));
        std::fs::create_dir_all(&answers).unwrap();
        let ledger = home.join(format!("goals/o/{name}.md"));
        std::fs::write(&ledger, LEDGER).unwrap();
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        w.ensure_project(name, None, Some(&format!("https://github.com/o/{name}")))
            .unwrap();
        let org = Org {
            _tmp: tmp,
            name,
            dir,
            answers,
            ledger,
            w,
        };
        org.run("closer", "completed", "-0 hours", &[]);
        org
    }

    fn db(&self) -> Connection {
        Connection::open(self.dir.join("state.db")).unwrap()
    }

    /// The time `ago` (SQLite's modifier) before now, as GitHub writes it.
    fn at(&self, ago: &str) -> String {
        self.db()
            .query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ?1)",
                [ago],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// A run whose only event is `ago` old; it was dispatched 30 days ago. No launch, so that
    /// `makibad` leaves it as it is. Returns the event's time.
    fn run(&self, task: &str, status: &str, ago: &str, refs: &[&str]) -> String {
        self.w
            .upsert_run(&RunUpsert {
                task_id: task,
                project_slug: self.name,
                title: Some("A run"),
                status: Some(status),
                issue_refs: Some(refs),
                ..Default::default()
            })
            .unwrap();
        let at = self.at(ago).replace('Z', ".000Z");
        let db = self.db();
        db.execute(
            "UPDATE runs SET dispatched_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-30 days')
             WHERE task_id = ?1",
            [task],
        )
        .unwrap();
        db.execute(
            "INSERT INTO events (occurred_at, actor, kind, run_id)
             SELECT ?1, 'secretary', 'delegate_sent', id FROM runs WHERE task_id = ?2",
            params![at, task],
        )
        .unwrap();
        at
    }

    fn issue(&self, number: i64, ago: &str, labels: &[&str], body: &str) -> Value {
        let labels: Vec<Value> = labels.iter().map(|l| json!({"name": l})).collect();
        json!({"number": number, "title": "An Issue", "body": body, "labels": labels,
               "updatedAt": self.at(ago), "createdAt": "2026-01-01T10:00:00Z",
               "milestone": null, "comments": []})
    }

    fn open_issues(&self, issues: &[Value]) {
        std::fs::write(
            self.answers.join("issue-open.json"),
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

    /// The newest scan's payload, if it covers the close `close` and satisfies `ok`.
    fn newest_scan(&self, close: i64, ok: impl Fn(&Value) -> bool) -> Option<Value> {
        let payload: String = self
            .db()
            .query_row(
                "SELECT payload_json FROM events WHERE kind = 'work_discovery_scanned'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .ok()?;
        let p: Value = serde_json::from_str(&payload).unwrap();
        (p["through_close_id"] == json!(close) && ok(&p)).then_some(p)
    }

    /// A close, as the door writes it. Returns the event's id.
    fn close(&self) -> i64 {
        self.w
            .append_event(&NewEvent {
                kind: "run_closed",
                actor: Some("secretary"),
                payload: Some(&json!({"task_id": "closer"})),
                run_task_id: Some("closer"),
                ..Default::default()
            })
            .unwrap()
    }

    /// A close and the scan it makes due: the scan's payload. Its notices are in the same
    /// transaction.
    fn scan(&self) -> Value {
        let close = self.close();
        wait("the scan", || {
            self.newest_scan(close, |p| p["status"] != "error")
        })
    }

    /// The bodies of the stall notices, oldest first: those that say where to file.
    fn notices(&self) -> Vec<String> {
        let db = self.db();
        let mut st = db
            .prepare(
                "SELECT body FROM messages WHERE kind = 'notice' AND sender = 'makibad'
                   AND recipient = 'secretary' AND run_id IS NULL
                   AND body LIKE '%labelled triage%' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The numbers of this repository's Issues the notice names, in its order.
    fn named(&self, body: &str) -> Vec<i64> {
        let lead = format!("Issue o/{}#", self.name);
        body.lines()
            .filter_map(|l| l.strip_prefix(lead.as_str()))
            .map(|l| l.split(' ').next().unwrap().parse().unwrap())
            .collect()
    }
}

fn stalled_refs(scan: &Value) -> Vec<String> {
    let mut refs: Vec<String> = scan["stalled"]
        .as_array()
        .unwrap_or_else(|| panic!("no stalled list: {scan}"))
        .iter()
        .map(|e| e["ref"].as_str().unwrap().to_string())
        .collect();
    refs.sort();
    refs
}

/// A silent Issue and a silent run are listed and told, with their last times; what is recent,
/// closed, put aside, taken up by a run, waiting for the person or a finding itself is not.
#[test]
fn a_silent_issue_and_a_silent_run_are_listed_and_told() {
    let org = Org::new("stalls");
    let silent_run = org.run("silent", "queued", "-3 hours", &[]);
    org.run("recent", "queued", "-1 hours", &[]);
    org.run("closed", "completed", "-3 hours", &[]);
    org.run("worker", "queued", "-1 hours", &["stalls#7"]);
    org.run("asks", "queued", "-3 hours", &[]);
    org.db()
        .execute(
            "INSERT INTO pending (run_id, kind, question, status)
             SELECT id, 'question', 'Which?', 'escalated' FROM runs WHERE task_id = 'asks'",
            [],
        )
        .unwrap();
    let silent = org.issue(1, "-15 days", &[], "Do it.");
    let silent_issue = silent["updatedAt"].as_str().unwrap().to_string();
    org.open_issues(&[
        silent,
        org.issue(2, "-13 days", &[], "Do it."),
        org.issue(3, "-15 days", &["backlog"], "Do it."),
        org.issue(4, "-15 days", &["blocked"], "Do it."),
        org.issue(5, "-15 days", &["triage"], "Do it."),
        org.issue(6, "-15 days", &[], "Do it.\n\nTriage: backlog\n"),
        org.issue(7, "-15 days", &[], "Do it."),
        org.issue(8, "-15 days", &[], "Do it.\n\nTest only: yes\n"),
    ]);
    let _d = org.start();
    let scan = org.scan();

    assert_eq!(stalled_refs(&scan), ["o/stalls#1", "silent"], "{scan}");
    let list = scan["stalled"].as_array().unwrap();
    for (kind, reference, at) in [
        ("issue", "o/stalls#1", &silent_issue),
        ("run", "silent", &silent_run),
    ] {
        let e = list.iter().find(|e| e["ref"] == reference).unwrap();
        assert_eq!(e["kind"], json!(kind), "{e}");
        assert_eq!(e["last_update"], json!(at), "{e}");
        assert_eq!(e["told"], json!(true), "{e}");
    }
    let notices = org.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    let lines: Vec<&str> = notices[0].lines().collect();
    assert_eq!(
        lines[..3],
        [
            "Triage found stalls not told before: 2.".to_string(),
            format!("Issue o/stalls#1 An Issue: not updated since {silent_issue}."),
            format!("Run silent A run: no event since {silent_run}."),
        ],
        "{}",
        notices[0]
    );
    assert_eq!(lines.len(), 4, "{}", notices[0]);
    assert!(
        lines[3].starts_with("File each as an Issue labelled triage with the skill makiba:issue"),
        "{}",
        notices[0]
    );
    // The scan's own notice is as it was.
    assert_eq!(scan["diagnostics"], json!(""), "{scan}");
    let told: i64 = org
        .db()
        .query_row(
            "SELECT count(*) FROM messages WHERE kind = 'notice' AND sender = 'makibad'
               AND recipient = 'secretary' AND body LIKE 'Triage %o/stalls#2 An Issue%'
               AND body NOT LIKE '%labelled triage%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(told, 1, "the notice of the candidates");
}

/// A stall is told once, and an Issue updated and silent again is told again.
#[test]
fn a_stall_is_told_once() {
    let org = Org::new("once");
    org.run("silent", "queued", "-3 hours", &[]);
    org.open_issues(&[org.issue(1, "-20 days", &[], "Do it.")]);
    let _d = org.start();
    let first = org.scan();
    assert_eq!(stalled_refs(&first), ["o/once#1", "silent"], "{first}");
    assert_eq!(org.notices().len(), 1, "{:?}", org.notices());

    let second = org.scan();
    assert_eq!(stalled_refs(&second), ["o/once#1", "silent"], "{second}");
    assert_eq!(org.notices().len(), 1, "{:?}", org.notices());

    // A scan that failed, and the good one after it.
    std::fs::write(org.answers.join("fail"), "").unwrap();
    let close = org.close();
    let failed = wait("the failed scan", || {
        org.newest_scan(close, |p| p["status"] == "error")
    });
    assert_eq!(stalled_refs(&failed), ["o/once#1", "silent"], "{failed}");
    std::fs::remove_file(org.answers.join("fail")).unwrap();
    org.scan();
    assert_eq!(org.notices().len(), 1, "{:?}", org.notices());

    // A goal ledger that cannot be read, then read again.
    std::fs::write(&org.ledger, "# Goals\n\n## G01 Not a clause\n").unwrap();
    let error = org.scan();
    assert_eq!(error["diagnostics"], json!("error:o/once"), "{error}");
    std::fs::write(&org.ledger, LEDGER).unwrap();
    let restored = org.scan();
    assert_eq!(
        stalled_refs(&restored),
        ["o/once#1", "silent"],
        "{restored}"
    );
    assert_eq!(org.notices().len(), 1, "{:?}", org.notices());

    // Updated: no stall. Silent again since then: told again, and the run is not.
    org.open_issues(&[org.issue(1, "-1 days", &[], "Do it.")]);
    let updated = org.scan();
    assert_eq!(stalled_refs(&updated), ["silent"], "{updated}");
    org.open_issues(&[org.issue(1, "-15 days", &[], "Do it.")]);
    org.scan();
    let notices = org.notices();
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert_eq!(org.named(&notices[1]), [1], "{}", notices[1]);
    assert!(!notices[1].contains("Run "), "{}", notices[1]);
}

/// Twelve stalls: the ten silent longest are told, the other two at the next scan.
#[test]
fn at_most_ten_stalls_are_told_at_a_time() {
    let org = Org::new("many");
    let issues: Vec<Value> = (1..=12)
        .map(|n| org.issue(n, &format!("-{} days", 40 - n), &[], "Do it."))
        .collect();
    org.open_issues(&issues);
    let _d = org.start();
    org.scan();
    let notices = org.notices();
    assert!(!notices.is_empty(), "no notice of the stalls");
    assert_eq!(
        org.named(&notices[0]),
        (1..=10).collect::<Vec<i64>>(),
        "{}",
        notices[0]
    );
    assert!(
        notices[0].lines().any(|l| l == "+2 more at a later scan."),
        "{}",
        notices[0]
    );
    org.scan();
    let notices = org.notices();
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert_eq!(org.named(&notices[1]), [11, 12], "{}", notices[1]);
    org.scan();
    assert_eq!(org.notices().len(), 2, "{:?}", org.notices());
}
