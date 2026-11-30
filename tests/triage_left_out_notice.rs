//! Issue 784: the triage notice carries the `left_out` kinds the secretary must act on.
//!
//! An Issue a merged pull request built (`built_by_merged_pr`, Issue 745), one whose dependency
//! line is not in the one form (`dependency_unreadable`) and one whose goal clause is not in the
//! form `- G<number> ...` (`goal_clause_unreadable`) are each left out of the candidates, and each
//! asks the secretary to act on the Issue. Before, they were only in `makiba status next_work`: a
//! scan that found nothing but such Issues sent no notice. Now each is a key of the scan's
//! `diagnostics` and a line of the notice, so the scan notifies even when it found no candidate.
//!
//! `makibad` runs in this process on the stand-in base, as in `tests/triage_built_by_merged_pr.rs`:
//! a close is a `run_closed` appended here, and `gh` is a stand-in script (`MAKIBA_GH`) that
//! answers `issue list` / `pr list` from files and refuses any other call, so no test reaches the
//! network. Each test scans a repository of its own, with a state folder of its own.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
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

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The shared folder: the `gh` stand-in and its answers, the goal ledgers, the repositories.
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

fn issue(number: i64, title: &str, body: &str) -> Value {
    json!({"number": number, "title": title, "body": body, "labels": [],
           "updatedAt": format!("2026-11-{:02}T10:00:00Z", number % 20 + 1),
           "createdAt": "2026-09-01T10:00:00Z", "milestone": null, "comments": []})
}

fn merged(number: i64, title: &str, body: &str, merged_at: &str) -> Value {
    json!({"number": number, "title": title, "body": body, "mergedAt": merged_at,
           "baseRefName": "main", "additions": 10, "deletions": 2, "changedFiles": 1,
           "reviews": [], "createdAt": merged_at, "closingIssuesReferences": []})
}

/// `rows` as the stand-in reads them: one row per line between `[` and `]`.
fn rows(rows: &[Value]) -> String {
    let lines: Vec<String> = rows.iter().map(|r| r.to_string()).collect();
    format!("[\n{}\n]\n", lines.join(",\n"))
}

/// One scan of project `name` (repository `o/<name>`, with a ledger) over `issues` and the merged
/// pull requests `prs`: the `work_discovery_scanned` payload, and the body of the triage notice
/// to the secretary (`None` when none was sent).
fn scan(name: &str, issues: &[Value], prs: &[Value]) -> (Value, Option<String>) {
    let home = init();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    std::fs::create_dir_all(&dir).unwrap();
    let w = StateWriter::open(&dir.join("state.db")).unwrap();
    w.ensure_project(name, None, Some(&format!("https://github.com/o/{name}")))
        .unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: name,
        title: Some("T"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    std::fs::write(home.join(format!("goals/o/{name}.md")), LEDGER).unwrap();
    let answers = home.join("answers").join(format!("o_{name}"));
    std::fs::create_dir_all(&answers).unwrap();
    std::fs::write(answers.join("issue-open.json"), rows(issues)).unwrap();
    std::fs::write(answers.join("pr-merged.json"), rows(prs)).unwrap();
    let _d = Daemon::start(&dir);
    let db = Connection::open(dir.join("state.db")).unwrap();
    let count = |kind: &str| -> i64 {
        db.query_row("SELECT COUNT(*) FROM events WHERE kind = ?1", [kind], |r| {
            r.get(0)
        })
        .unwrap()
    };
    wait("makibad to start", || {
        (count("dispatcher_started") > 0).then_some(())
    });
    w.append_event(&NewEvent {
        kind: "run_closed",
        actor: Some("secretary"),
        payload: Some(&json!({"task_id": "t1"})),
        run_task_id: Some("t1"),
        ..Default::default()
    })
    .unwrap();
    // The event and the notice are written in one transaction: once the event is read, the
    // notice is there or was not sent.
    let payload: Value = wait("the scan", || {
        db.query_row(
            "SELECT payload_json FROM events WHERE kind = 'work_discovery_scanned'
             ORDER BY id LIMIT 1",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .unwrap()
        .map(|s| serde_json::from_str(&s).unwrap())
    });
    let body: Option<String> = db
        .query_row(
            "SELECT body FROM messages WHERE kind = 'notice' AND sender = 'makibad'
               AND recipient = 'secretary' AND body LIKE 'Triage after a close%'
             ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()
        .unwrap();
    (payload, body)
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

/// The Issue's ask: every open Issue is built by a merged pull request, and the secretary still
/// gets a notice naming each one with its pull request, to close it.
#[test]
fn every_issue_built_still_notifies_the_secretary() {
    let (payload, body) = scan(
        "allbuilt",
        &[
            issue(41, "Built and named in a title", "Do it.\n"),
            issue(42, "Built and closed by a keyword", "Do it.\n"),
        ],
        &[
            merged(301, "Do the first (#41)", "", "2026-10-05T10:00:00Z"),
            merged(
                302,
                "Do the second",
                "It was done.\n\nCloses #42\n",
                "2026-10-04T10:00:00Z",
            ),
        ],
    );
    assert_eq!(payload["candidate_refs"], json!(""), "{payload}");
    let d = diagnostics(&payload);
    assert!(d.contains(&"built:o/allbuilt#41".to_string()), "{payload}");
    assert!(d.contains(&"built:o/allbuilt#42".to_string()), "{payload}");
    assert_eq!(payload["notified"], json!(true), "{payload}");
    let body = body.unwrap_or_else(|| panic!("no triage notice: {payload}"));
    for (n, pr) in [(41, 301), (42, 302)] {
        let line = body
            .lines()
            .find(|l| l.contains(&format!("o/allbuilt#{n} ")))
            .unwrap_or_else(|| panic!("no line for #{n}: {body}"));
        assert!(line.contains("Built by a merged pull request"), "{body}");
        assert!(line.contains(&format!("#{pr}")), "{body}");
        assert!(line.contains("close the Issue"), "{body}");
    }
}

/// An Issue left out for a dependency line not in the one form, alone in its repository, is a key
/// of the scan and a line of a notice that is sent.
#[test]
fn an_unreadable_dependency_line_alone_notifies_the_secretary() {
    let (payload, body) = scan(
        "depline",
        &[issue(
            51,
            "Waits on words",
            "Do it.\n\nDepends on the other step.\n",
        )],
        &[],
    );
    assert_eq!(payload["candidate_refs"], json!(""), "{payload}");
    assert_eq!(
        diagnostics(&payload),
        vec!["dependency_unreadable:o/depline#51".to_string()],
        "{payload}"
    );
    assert_eq!(payload["notified"], json!(true), "{payload}");
    let body = body.unwrap_or_else(|| panic!("no triage notice: {payload}"));
    let line = body
        .lines()
        .find(|l| l.starts_with("Dependency line not in the one form"))
        .unwrap_or_else(|| panic!("no line for #51: {body}"));
    assert!(line.contains("o/depline#51 Waits on words"), "{body}");
    assert!(line.contains("Depends on the other step."), "{body}");
}

/// An Issue left out for a goal clause not in the form `- G<number> ...`, alone in its
/// repository, is a key of the scan and a line of a notice that is sent.
#[test]
fn an_unreadable_goal_clause_alone_notifies_the_secretary() {
    let (payload, body) = scan(
        "clauseline",
        &[issue(
            61,
            "Names a clause badly",
            "Do it.\n\n## Goal clause\n\nG2 It is quiet\n",
        )],
        &[],
    );
    assert_eq!(payload["candidate_refs"], json!(""), "{payload}");
    assert_eq!(
        diagnostics(&payload),
        vec!["goal_clause_unreadable:o/clauseline#61".to_string()],
        "{payload}"
    );
    assert_eq!(payload["notified"], json!(true), "{payload}");
    let body = body.unwrap_or_else(|| panic!("no triage notice: {payload}"));
    let line = body
        .lines()
        .find(|l| l.starts_with("Goal clause not in the form"))
        .unwrap_or_else(|| panic!("no line for #61: {body}"));
    assert!(
        line.contains("o/clauseline#61 Names a clause badly"),
        "{body}"
    );
    assert!(line.contains("G2 It is quiet"), "{body}");
}
