//! Issue 851: the triage tells the secretary each backlog Issue's `Taken up when:` condition.
//!
//! A range keeps a backlog Issue out (Issue 803) and makibad's successor drafts leave it out
//! (Issue 1858); makibad calls no model, so it cannot judge the condition itself. Each scan lists,
//! in the `backlog_checks` field of its `work_discovery_scanned` event, every open backlog Issue
//! (`Triage: backlog` or the label) that no open run names, with its condition as written and when
//! it was last told, and tells the secretary of those due: never told, or told at least
//! `MAKIBA_TRIAGE_BACKLOG_RECHECK_MS` ago (2 hours here). The secretary checks each condition and,
//! where one holds, brings the person the lift.
//!
//! 1. What is told, and how.
//! 2. Told again only after the recheck time or with a new condition; a lifted Issue drops out.
//! 3. An entry carried over a read that did not see it (a goal ledger that cannot be read, a failed
//!    scan) is never told, and keeps its time.
//! 4. At most ten are told at a time, and the rest at the next scan.
//!
//! `makibad` runs in this process on the stand-in base, as in `tests/triage_stalled.rs`: a close
//! is a `run_closed` appended here, and `gh` is a stand-in script (`MAKIBA_GH`) that answers from
//! files. Each wait is on a recorded event; its 30 s cap is only a hang watchdog.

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

/// The recheck time of these tests: 2 hours.
const RECHECK_MS: &str = "7200000";

/// The last line of every notice, with the recheck time of these tests.
const CLOSING: &str = "Check each condition against the record. Where one holds and no range takes the Issue, bring the person the lift (the line `Triage: now` in place of `Triage: backlog`, and the label backlog removed), with the evidence; the next range then takes it like any other Issue. An Issue left backlog is told again after 1 days.";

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
            std::env::remove_var("MAKIBA_TRIAGE_STALLED_RUN_MS");
            std::env::set_var("MAKIBA_TRIAGE_BACKLOG_RECHECK_MS", RECHECK_MS);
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
        org.run("closer", "completed", &[]);
        org
    }

    fn db(&self) -> Connection {
        Connection::open(self.dir.join("state.db")).unwrap()
    }

    /// A run with one recent event. No launch, so that `makibad` leaves it as it is.
    fn run(&self, task: &str, status: &str, refs: &[&str]) {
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
        self.db()
            .execute(
                "INSERT INTO events (occurred_at, actor, kind, run_id)
                 SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), 'secretary', 'delegate_sent', id
                 FROM runs WHERE task_id = ?1",
                params![task],
            )
            .unwrap();
    }

    /// An open Issue, updated an hour ago (no stall).
    fn issue(&self, number: i64, labels: &[&str], body: &str) -> Value {
        let labels: Vec<Value> = labels.iter().map(|l| json!({"name": l})).collect();
        let at: String = self
            .db()
            .query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-1 hours')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        json!({"number": number, "title": format!("Issue {number}"), "body": body,
               "labels": labels, "updatedAt": at, "createdAt": "2026-01-01T10:00:00Z",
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

    /// The newest scan: its event id and payload.
    fn newest(&self) -> Option<(i64, Value)> {
        let (id, payload): (i64, String) = self
            .db()
            .query_row(
                "SELECT id, payload_json FROM events WHERE kind = 'work_discovery_scanned'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok()?;
        Some((id, serde_json::from_str(&payload).unwrap()))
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

    /// A close and the scan it makes due, of the status `ok` accepts: the scan's payload. Its
    /// notices are in the same transaction.
    fn scan_where(&self, ok: impl Fn(&Value) -> bool) -> Value {
        let close = self.close();
        wait("the scan", || {
            self.newest()
                .map(|(_, p)| p)
                .filter(|p| p["through_close_id"] == json!(close) && ok(p))
        })
    }

    fn scan(&self) -> Value {
        self.scan_where(|p| p["status"] != "error")
    }

    /// Rewrites the newest scan's `backlog_checks` entries: `told_at` of each ref given.
    fn set_told_at(&self, told: &[(i64, Option<&str>)]) {
        let (id, mut p) = self.newest().expect("a scan");
        for e in p["backlog_checks"]
            .as_array_mut()
            .expect("a list")
            .iter_mut()
        {
            for (n, at) in told {
                if e["ref"] == json!(format!("o/{}#{n}", self.name)) {
                    e["told_at"] = json!(at);
                }
            }
        }
        self.db()
            .execute(
                "UPDATE events SET payload_json = ?1 WHERE id = ?2",
                params![p.to_string(), id],
            )
            .unwrap();
    }

    /// The time `ago` (SQLite's modifier) before now, as makibad records it.
    fn ago(&self, ago: &str) -> String {
        self.db()
            .query_row(
                "SELECT strftime('%Y-%m-%dT%H:%M:%fZ', 'now', ?1)",
                [ago],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The bodies of the backlog notices, oldest first.
    fn notices(&self) -> Vec<String> {
        let db = self.db();
        let mut st = db
            .prepare(
                "SELECT body FROM messages WHERE kind = 'notice' AND sender = 'makibad'
                   AND recipient = 'secretary' AND run_id IS NULL
                   AND body LIKE 'Triage found backlog Issues%' ORDER BY id",
            )
            .unwrap();
        st.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The numbers of this repository's Issues a notice names, in its order.
    fn named(&self, body: &str) -> Vec<i64> {
        let lead = format!("Issue o/{}#", self.name);
        body.lines()
            .filter_map(|l| l.strip_prefix(lead.as_str()))
            .map(|l| l.split(' ').next().unwrap().parse().unwrap())
            .collect()
    }
}

/// The scan's `backlog_checks` entries by ref, in the list's order.
fn checks(scan: &Value) -> Vec<Value> {
    scan["backlog_checks"]
        .as_array()
        .unwrap_or_else(|| panic!("no backlog_checks list: {scan}"))
        .clone()
}

fn refs(scan: &Value) -> Vec<String> {
    let mut r: Vec<String> = checks(scan)
        .iter()
        .map(|e| e["ref"].as_str().unwrap().to_string())
        .collect();
    r.sort();
    r
}

fn entry(scan: &Value, reference: &str) -> Value {
    checks(scan)
        .into_iter()
        .find(|e| e["ref"] == json!(reference))
        .unwrap_or_else(|| panic!("no entry {reference}: {scan}"))
}

/// Each open backlog Issue no run names is listed and told with its condition, as written; one
/// with none says so; an Issue not backlog, or one an open run names, is not.
#[test]
fn backlog_issues_are_told_with_their_condition() {
    let org = Org::new("told");
    let long = format!(
        "a second user asks for it on the tracker, {} and the owner agrees",
        "and the same need is seen again in a later run of the same project ".repeat(4)
    );
    assert!(long.len() > 200);
    org.run("worker", "queued", &["told#5"]);
    org.open_issues(&[
        org.issue(
            1,
            &[],
            &format!("Do it.\n\nTriage: backlog\nTaken up when: {long}\n"),
        ),
        org.issue(
            2,
            &["backlog"],
            "Do it.\n\n  taken up when:   the scan reports the gap  \n",
        ),
        org.issue(3, &[], "Do it.\n\nTriage: backlog\n"),
        org.issue(4, &[], "Do it.\n\nTaken up when: never read\n"),
        org.issue(
            5,
            &[],
            "Do it.\n\nTriage: backlog\nTaken up when: a run names it\n",
        ),
    ]);
    let _d = org.start();
    let scan = org.scan();

    assert_eq!(refs(&scan), ["o/told#1", "o/told#2", "o/told#3"], "{scan}");
    assert_eq!(entry(&scan, "o/told#1")["condition"], json!(long), "{scan}");
    assert_eq!(
        entry(&scan, "o/told#2")["condition"],
        json!("the scan reports the gap"),
        "{scan}"
    );
    assert_eq!(entry(&scan, "o/told#3")["condition"], Value::Null, "{scan}");
    for n in 1..=3 {
        let e = entry(&scan, &format!("o/told#{n}"));
        assert!(e["told_at"].is_string(), "{e}");
        assert_eq!(e["title"], json!(format!("Issue {n}")), "{e}");
    }

    let notices = org.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    let lines: Vec<&str> = notices[0].lines().collect();
    assert_eq!(
        lines,
        [
            "Triage found backlog Issues whose condition to check: 3.".to_string(),
            format!("Issue o/told#1 Issue 1: taken up when {long}."),
            "Issue o/told#2 Issue 2: taken up when the scan reports the gap.".to_string(),
            "Issue o/told#3 Issue 3: no `Taken up when:` line.".to_string(),
            CLOSING.to_string(),
        ],
        "{}",
        notices[0]
    );
}

/// Told once; told again once its condition changes, or once the recheck time has passed since it
/// was told; a lifted Issue drops out of the list.
#[test]
fn a_backlog_issue_is_told_again_only_after_the_recheck_time_or_a_new_condition() {
    let org = Org::new("again");
    let with = |cond: &str| {
        org.issue(
            1,
            &[],
            &format!("Do it.\n\nTriage: backlog\nTaken up when: {cond}\n"),
        )
    };
    org.open_issues(&[with("a second user asks")]);
    let _d = org.start();
    let first = org.scan();
    let told = entry(&first, "o/again#1")["told_at"].clone();
    assert!(told.is_string(), "{first}");
    assert_eq!(org.notices().len(), 1, "{:?}", org.notices());

    // Within the recheck time and as written: not told again, and its time is kept.
    let second = org.scan();
    assert_eq!(entry(&second, "o/again#1")["told_at"], told, "{second}");
    assert_eq!(org.notices().len(), 1, "{:?}", org.notices());

    // A new condition is told at once.
    org.open_issues(&[with("a third user asks")]);
    org.scan();
    let notices = org.notices();
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert_eq!(org.named(&notices[1]), [1], "{}", notices[1]);
    assert!(
        notices[1].contains("taken up when a third user asks."),
        "{}",
        notices[1]
    );

    // Told 3 hours ago: due again.
    org.set_told_at(&[(1, Some(&org.ago("-3 hours")))]);
    org.scan();
    let notices = org.notices();
    assert_eq!(notices.len(), 3, "{notices:?}");
    assert_eq!(org.named(&notices[2]), [1], "{}", notices[2]);

    // Lifted: out of the list, and nothing told.
    org.open_issues(&[org.issue(
        1,
        &[],
        "Do it.\n\nTriage: now\nTaken up when: a third user asks\n",
    )]);
    let lifted = org.scan();
    assert!(refs(&lifted).is_empty(), "{lifted}");
    assert_eq!(org.notices().len(), 3, "{:?}", org.notices());
}

/// An entry carried over a read that did not see its Issue is never told and keeps its time, even
/// when overdue or never told; once read again, both are told; a run naming one drops it.
#[test]
fn a_carried_entry_is_never_told() {
    let org = Org::new("carried");
    org.open_issues(&[
        org.issue(
            1,
            &["backlog"],
            "Do it.\n\nTaken up when: a second user asks\n",
        ),
        org.issue(2, &["backlog"], "Do it.\n\nTaken up when: the owner asks\n"),
    ]);
    let _d = org.start();
    org.scan();
    assert_eq!(org.notices().len(), 1, "{:?}", org.notices());
    let overdue = org.ago("-3 hours");
    org.set_told_at(&[(1, Some(&overdue)), (2, None)]);
    let expect = |scan: &Value| {
        assert_eq!(refs(scan), ["o/carried#1", "o/carried#2"], "{scan}");
        assert_eq!(
            entry(scan, "o/carried#1")["told_at"],
            json!(overdue),
            "{scan}"
        );
        assert_eq!(entry(scan, "o/carried#2")["told_at"], Value::Null, "{scan}");
        assert_eq!(
            entry(scan, "o/carried#1")["condition"],
            json!("a second user asks"),
            "{scan}"
        );
    };

    // A goal ledger that cannot be read: carried as they were, nothing told.
    std::fs::write(&org.ledger, "# Goals\n\n## G01 Not a clause\n").unwrap();
    let unreadable = org.scan();
    expect(&unreadable);
    assert_eq!(org.notices().len(), 1, "{:?}", org.notices());

    // A failed scan: the same.
    std::fs::write(org.answers.join("fail"), "").unwrap();
    let failed = org.scan_where(|p| p["status"] == "error");
    expect(&failed);
    assert_eq!(org.notices().len(), 1, "{:?}", org.notices());

    // Read again: both are due and told, the never told first; then nothing.
    std::fs::remove_file(org.answers.join("fail")).unwrap();
    std::fs::write(&org.ledger, LEDGER).unwrap();
    let read = org.scan();
    for n in 1..=2 {
        let e = entry(&read, &format!("o/carried#{n}"));
        assert!(
            e["told_at"].is_string() && e["told_at"] != json!(overdue),
            "{e}"
        );
    }
    let notices = org.notices();
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert_eq!(org.named(&notices[1]), [2, 1], "{}", notices[1]);
    org.scan();
    assert_eq!(org.notices().len(), 2, "{:?}", org.notices());

    // A run that names #2: out of the list.
    org.run("worker", "queued", &["carried#2"]);
    let taken = org.scan();
    assert_eq!(refs(&taken), ["o/carried#1"], "{taken}");
}

/// Twelve due: the first ten by ref are told, the other two at the next scan.
#[test]
fn at_most_ten_are_told_at_a_time() {
    let org = Org::new("many");
    let issues: Vec<Value> = (1..=12)
        .map(|n| {
            org.issue(
                n,
                &["backlog"],
                &format!("Do it.\n\nTaken up when: user {n} asks\n"),
            )
        })
        .collect();
    org.open_issues(&issues);
    let _d = org.start();
    org.scan();
    let notices = org.notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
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
    assert!(
        notices[0].starts_with("Triage found backlog Issues whose condition to check: 12.\n"),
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
