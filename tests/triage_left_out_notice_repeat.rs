//! Issue 1080: the triage notice of the `left_out` keys (Issue 784) over consecutive scans.
//!
//! `tests/triage_left_out_notice.rs` checks the first notice only. Here one `makibad` scans the
//! same repository three times: the first scan leaves an Issue out as `dependency_unreadable` and
//! notifies; the second leaves out the same Issue and sends no second notice (its diagnostics are
//! those of the last notice); the third leaves out a new Issue as `goal_clause_unreadable` and
//! sends a fresh notice, which names the new Issue and not the one already notified.
//!
//! `makibad` runs in this process on the stand-in base, as in `tests/triage_left_out_notice.rs`:
//! a close is a `run_closed` appended here, and `gh` is a stand-in script (`MAKIBA_GH`) that
//! answers `issue list` / `pr list` from files and refuses any other call, so no test reaches the
//! network. Each wait is on a recorded event; its 30 s cap is only a hang watchdog.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The answer files hold one row per line between `[` and `]`; the first `--limit` rows are given.
const STAND_IN: &str = r#"#!/bin/sh
# gh <issue|pr> list --repo github.com/<owner>/<name> --state <s> [...]: the file of that read.
what="$1 $2"; shift 2
case "$what" in "issue list"|"pr list") ;; *) echo "unexpected call: $what" >&2; exit 2 ;; esac
repo=; state=; limit=1000000
while [ $# -gt 0 ]; do
  case "$1" in
    --repo) repo=$2; shift 2 ;;
    --state) state=$2; shift 2 ;;
    --limit) limit=$2; shift 2 ;;
    --json|--search|--base) shift 2 ;;
    *) echo "unexpected argument: $1" >&2; exit 2 ;;
  esac
done
case "$repo" in github.com/*/*) ;; *) echo "unexpected repo: $repo" >&2; exit 2 ;; esac
r=${repo#github.com/}
f="$FAKE_GH_DIR/${r%%/*}_${r#*/}/${what%% *}-$state.json"
if [ ! -e "$f" ]; then echo '[]'; exit 0; fi
awk -v n="$limit" '
  NR == 1 { print; next }
  /^\]/ { print; exit }
  { c++; if (c <= n) { l = $0; sub(/,$/, "", l); printf "%s%s\n", (c > 1 ? "," : ""), l } }
' "$f"
"#;

const LEDGER: &str = "# Goals\n\n## G1 It runs its own development\n- unmet if: nothing is proposed\n\n\
                      ## G2 It is quiet\n- unmet if: it is loud\n";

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

fn issue(number: i64, title: &str, body: &str) -> Value {
    json!({"number": number, "title": title, "body": body, "labels": [],
           "updatedAt": format!("2026-11-{:02}T10:00:00Z", number % 20 + 1),
           "createdAt": "2026-09-01T10:00:00Z", "milestone": null, "comments": []})
}

/// `rows` as the stand-in reads them: one row per line between `[` and `]`.
fn rows(rows: &[Value]) -> String {
    let lines: Vec<String> = rows.iter().map(|r| r.to_string()).collect();
    format!("[\n{}\n]\n", lines.join(",\n"))
}

fn diagnostics(payload: &Value) -> Vec<String> {
    payload["diagnostics"]
        .as_str()
        .unwrap_or("")
        .split(',')
        .filter(|k| !k.is_empty())
        .map(str::to_string)
        .collect()
}

/// The repository `o/repeat`: its folder of answers, its state folder and its open run per close.
struct Project {
    _home: tempfile::TempDir,
    answers: PathBuf,
    dir: PathBuf,
}

const NAME: &str = "repeat";
const TASKS: [&str; 3] = ["t1", "t2", "t3"];

fn project() -> Project {
    let home = tempfile::tempdir().unwrap();
    let script = home.path().join("gh");
    common::exe::write(&script, STAND_IN);
    for d in ["answers", "goals/o", "repos", "state"] {
        std::fs::create_dir_all(home.path().join(d)).unwrap();
    }
    // SAFETY: this file has one test, and it sets these before it starts any thread.
    unsafe {
        std::env::set_var("MAKIBA_GH", &script);
        std::env::set_var("FAKE_GH_DIR", home.path().join("answers"));
        std::env::set_var("MAKIBA_GOALS_DIR", home.path().join("goals"));
        std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
        std::env::set_var("MAKIBA_TRIAGE_INTERVAL_MS", "500");
        std::env::set_var("MAKIBA_DOOR", "none");
    }
    std::fs::write(home.path().join(format!("goals/o/{NAME}.md")), LEDGER).unwrap();
    let answers = home.path().join("answers").join(format!("o_{NAME}"));
    std::fs::create_dir_all(&answers).unwrap();
    std::fs::write(answers.join("pr-merged.json"), rows(&[])).unwrap();
    let dir = home.path().join("state");
    let w = StateWriter::open(&dir.join("state.db")).unwrap();
    w.ensure_project(NAME, None, Some(&format!("https://github.com/o/{NAME}")))
        .unwrap();
    for task in TASKS {
        w.upsert_run(&RunUpsert {
            task_id: task,
            project_slug: NAME,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
    }
    Project {
        _home: home,
        answers,
        dir,
    }
}

/// The scans recorded so far, oldest first, and the triage notices sent to the secretary.
fn scans(db: &Connection) -> Vec<Value> {
    let mut st = db
        .prepare(
            "SELECT payload_json FROM events WHERE kind = 'work_discovery_scanned' ORDER BY id",
        )
        .unwrap();
    st.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|s| serde_json::from_str(&s.unwrap()).unwrap())
        .collect()
}

fn notices(db: &Connection) -> Vec<String> {
    let mut st = db
        .prepare(
            "SELECT body FROM messages WHERE kind = 'notice' AND sender = 'makibad'
               AND recipient = 'secretary' AND body LIKE 'Triage after a close%'
             ORDER BY id",
        )
        .unwrap();
    st.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// The Issue's ask: the same exclusions twice give one notice; a new exclusion gives a new one.
#[test]
fn a_repeat_scan_sends_no_second_notice_and_a_new_exclusion_sends_one() {
    let p = project();
    let dep = issue(
        51,
        "Waits on words",
        "Do it.\n\nDepends on the other step.\n",
    );
    let clause = issue(
        61,
        "Names a clause badly",
        "Do it.\n\n## Goal clause\n\nG2 It is quiet\n",
    );
    let w = StateWriter::open(&p.dir.join("state.db")).unwrap();
    let _d = Daemon::start(&p.dir);
    let db = Connection::open(p.dir.join("state.db")).unwrap();
    wait("makibad to start", || {
        let n: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM events WHERE kind = 'dispatcher_started'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        (n > 0).then_some(())
    });
    // One scan per close: the open Issues are written, a run is closed, and the scan is awaited.
    // The scan event and its notice are written in one transaction: once the event is read, the
    // notice is there or was not sent.
    let scan = |n: usize, open: &[Value]| -> Value {
        std::fs::write(p.answers.join("issue-open.json"), rows(open)).unwrap();
        w.append_event(&NewEvent {
            kind: "run_closed",
            actor: Some("secretary"),
            payload: Some(&json!({"task_id": TASKS[n - 1]})),
            run_task_id: Some(TASKS[n - 1]),
            ..Default::default()
        })
        .unwrap();
        let all = wait(&format!("scan {n}"), || {
            let s = scans(&db);
            (s.len() >= n).then_some(s)
        });
        assert_eq!(all.len(), n, "one scan per close: {all:?}");
        all[n - 1].clone()
    };

    let first = scan(1, std::slice::from_ref(&dep));
    assert_eq!(
        diagnostics(&first),
        vec!["dependency_unreadable:o/repeat#51".to_string()],
        "{first}"
    );
    assert_eq!(first["notified"], json!(true), "{first}");
    let sent = notices(&db);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent[0]
            .lines()
            .any(|l| l.starts_with("Dependency line not in the one form")
                && l.contains("o/repeat#51 Waits on words")),
        "{}",
        sent[0]
    );

    // The same exclusion again: the scan is recorded, and no second notice is sent.
    let second = scan(2, std::slice::from_ref(&dep));
    assert_eq!(diagnostics(&second), diagnostics(&first), "{second}");
    assert_eq!(second["notified"], json!(false), "{second}");
    let sent = notices(&db);
    assert_eq!(sent.len(), 1, "a repeat scan sent a notice: {sent:?}");

    // A new exclusion beside the old one: a fresh notice, naming the new Issue only.
    let third = scan(3, &[dep.clone(), clause.clone()]);
    assert_eq!(
        diagnostics(&third),
        vec![
            "dependency_unreadable:o/repeat#51".to_string(),
            "goal_clause_unreadable:o/repeat#61".to_string(),
        ],
        "{third}"
    );
    assert_eq!(third["notified"], json!(true), "{third}");
    let sent = notices(&db);
    assert_eq!(sent.len(), 2, "{sent:?}");
    let fresh = &sent[1];
    assert!(
        fresh
            .lines()
            .any(|l| l.starts_with("Goal clause not in the form")
                && l.contains("o/repeat#61 Names a clause badly")),
        "{fresh}"
    );
    assert!(
        !fresh.contains("o/repeat#51"),
        "the fresh notice names the Issue already notified: {fresh}"
    );
}
