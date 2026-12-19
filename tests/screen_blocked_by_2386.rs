//! Declared test of Issue 2386: the screen model states each not-ready row's blockers, and each
//! held row's, as data: `blocked_by: [{repo, issue, open, alone}]`. `open` is whether the scan read
//! the Issue as open; `alone` marks the one open blocker of a row that nothing else the scan reads
//! from the Issue (a label, a `Test only:` line, its goal clause) or from its repository's goal
//! ledger holds back ("startable by this decision alone"), apart from every blocker that only
//! touches it ("affected by this entry"). Whether a merged pull request already built the Issue is
//! searched only for candidates and is not foreseen. Where the scan did not read a row's
//! blockers, and for a scan recorded before this change, `blocked_by` is null. The screen model's
//! interface is 3.
//!
//! The model tests call the pure model on a status written here. The scan test runs `makibad` in
//! this process on the stand-in base, as `tests/screen_ready_why_1540.rs` does, and reads what
//! `makiba status --json` prints and what the model makes of it.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::{self, Words};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

/// 2026-11-24T10:00:00Z in milliseconds.
const NOW_MS: i64 = 1_795_514_400_000;

fn blocker(repo: &str, issue: i64, open: bool, alone: bool) -> Value {
    json!({"repo": repo, "issue": issue, "open": open, "alone": alone})
}

/// A left-out entry of project `p` of `o/p`, with `blocked_by` when it is not null.
fn left(issue: i64, kind: &str, blocked_by: Option<Value>) -> Value {
    let mut e = json!({"project": "p", "repo": "o/p", "issue": issue, "title": format!("T{issue}"),
                       "kind": kind, "reason": format!("reason of {issue}")});
    if let Some(b) = blocked_by {
        e["blocked_by"] = b;
    }
    e
}

/// The model of a status whose newest scan left out `left_out` and found `candidates`, with a
/// range of project `p` not ended whose items name the Issues of `held`.
fn model(left_out: Vec<Value>, candidates: Vec<Value>, held: &[i64]) -> Value {
    let items: Vec<Value> = held
        .iter()
        .map(|i| json!({"issue": i, "place": "not_in"}))
        .collect();
    let status = json!({
        "makibad": {"pid": 4242, "heartbeat_at": "2026-11-24T09:59:57.000Z",
                    "subscribed": true, "running": true},
        "merge_approval_mode": "human", "merge_approval_mode_here": "human",
        "organization": "makiba",
        "projects": [{"slug": "p", "repo": "o/p"}],
        "runs": [], "terminals": [], "anomalies": [],
        "pending": [], "pr_watches": [], "pull_requests": [],
        "ranges": [{"id": 7, "project": "p", "status": "running", "items": items}],
        "belt": [],
        "next_work": {"scan_id": 1, "scanned_at": "2026-11-24T09:40:00.000Z",
                      "trigger": "run_closed", "status": "candidates_found", "error": null,
                      "candidate_count": candidates.len(), "input_truncated": "",
                      "candidates": candidates, "candidates_not_recorded": 0,
                      "left_out": left_out, "left_out_not_recorded": 0}
    });
    screen::model(&status, NOW_MS, &Words::new("en"))
}

fn row(list: &Value, issue: i64) -> &Value {
    list.as_array()
        .unwrap_or_else(|| panic!("not a list: {list}"))
        .iter()
        .find(|r| r["issue"] == issue)
        .unwrap_or_else(|| panic!("no row of #{issue}: {list}"))
}

#[test]
fn the_interface_is_3() {
    assert_eq!(screen::INTERFACE, 3);
}

/// The Issue's own case: a row blocked by one open Issue and a row blocked by two, both fields
/// read.
#[test]
fn a_row_blocked_by_one_open_issue_and_a_row_blocked_by_two() {
    let one = json!([
        blocker("o/p", 10, true, true),
        blocker("o/q", 11, false, false)
    ]);
    let two = json!([
        blocker("o/p", 10, true, false),
        blocker("o/p", 12, true, false)
    ]);
    let m = model(
        vec![
            left(20, "blocked", Some(one.clone())),
            left(21, "blocked", Some(two.clone())),
        ],
        vec![],
        &[],
    );
    let not_ready = &m["ready"]["not_ready"];
    let r1 = row(not_ready, 20);
    assert_eq!(r1["blocked_by"], one, "{r1}");
    let r2 = row(not_ready, 21);
    assert_eq!(r2["blocked_by"], two, "{r2}");
    // Affected by a decision on #10: both rows. Startable by it alone: only the first.
    let affected: Vec<i64> = [r1, r2]
        .iter()
        .filter(|r| {
            r["blocked_by"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["issue"] == 10 && b["open"] == true)
        })
        .map(|r| r["issue"].as_i64().unwrap())
        .collect();
    assert_eq!(affected, vec![20, 21]);
    let alone: Vec<i64> = [r1, r2]
        .iter()
        .filter(|r| {
            r["blocked_by"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["issue"] == 10 && b["alone"] == true)
        })
        .map(|r| r["issue"].as_i64().unwrap())
        .collect();
    assert_eq!(alone, vec![20]);
}

/// A row whose blockers the scan did not read, and a row of a scan recorded before Issue 2386,
/// carry `blocked_by: null`, not an empty list that would say "nothing blocks it".
#[test]
fn a_row_whose_blockers_were_not_read_carries_null() {
    let m = model(
        vec![
            left(30, "dependency_unreadable", Some(Value::Null)),
            left(31, "blocked", None),
        ],
        vec![],
        &[],
    );
    let not_ready = &m["ready"]["not_ready"];
    for issue in [30, 31] {
        let r = row(not_ready, issue);
        let o = r.as_object().unwrap();
        assert!(o.contains_key("blocked_by"), "{r}");
        assert_eq!(r["blocked_by"], Value::Null, "{r}");
    }
}

/// A held row carries the blockers its candidate was recorded with.
#[test]
fn a_held_row_carries_its_blockers() {
    let closed = json!([blocker("o/p", 3, false, false)]);
    let mut held = json!({"repo": "o/p", "issue": 40, "title": "Held", "clause_id": null,
                          "clause_heading": null, "why": "w", "size": "S",
                          "size_estimated": false, "recommended": false, "forwarded": false});
    held["blocked_by"] = closed.clone();
    let old = json!({"repo": "o/p", "issue": 41, "title": "Old", "clause_id": null,
                     "clause_heading": null, "why": "w", "size": "S", "size_estimated": false,
                     "recommended": false, "forwarded": false});
    let m = model(vec![], vec![held, old], &[40, 41]);
    let rows = &m["ready"]["held"];
    assert_eq!(row(rows, 40)["blocked_by"], closed, "{rows}");
    assert_eq!(row(rows, 41)["blocked_by"], Value::Null, "{rows}");
}

const STAND_IN: &str = r#"#!/bin/sh
# gh <issue|pr> list ... --state <s> [...]: the file of that read.
what="$1 $2"; shift 2
case "$what" in "issue list"|"pr list") ;; *) echo "unexpected call: $what" >&2; exit 2 ;; esac
state=
while [ $# -gt 0 ]; do
  case "$1" in
    --state) state=$2; shift 2 ;;
    --repo|--limit|--json|--search|--base) shift 2 ;;
    *) echo "unexpected argument: $1" >&2; exit 2 ;;
  esac
done
f="$FAKE_GH_DIR/${what%% *}-$state.json"
if [ -e "$f" ]; then cat "$f"; else echo '[]'; fi
"#;

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    // A hang watchdog only: what is waited for is the recorded event.
    let until = Instant::now() + Duration::from_secs(60);
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// An open Issue whose body is `body`.
fn issue_with(number: i64, title: &str, body: &str, labels: Value) -> Value {
    json!({"number": number, "title": title, "body": body, "labels": labels,
           "milestone": null, "comments": [],
           "updatedAt": "2026-11-20T10:00:00Z", "createdAt": "2026-11-01T10:00:00Z"})
}

/// An open Issue whose body is `first` and the goal clause `CLAUSE`.
fn issue(number: i64, title: &str, first: &str, labels: Value) -> Value {
    issue_with(number, title, &format!("{first}{CLAUSE}"), labels)
}

const CLAUSE: &str = "\n\n## Goal clause\n\n- G1 It is quiet\n";

/// A goal clause section the scan cannot read: it names no `G<number>`.
const NO_CLAUSE: &str = "\n\n## Goal clause\n\n- the quiet one\n";

/// The row of `repo` and `issue` in `list`.
fn row_in<'a>(list: &'a Value, repo: &str, issue: i64) -> &'a Value {
    list.as_array()
        .unwrap_or_else(|| panic!("not a list: {list}"))
        .iter()
        .find(|r| r["repo"] == repo && r["issue"] == issue)
        .unwrap_or_else(|| panic!("no row of {repo}#{issue}: {list}"))
}

/// The one test of this file that sets the environment and starts `makibad`; the others call only
/// the pure model, which reads none of it.
#[test]
fn a_scan_records_each_rows_blockers_and_the_model_carries_them() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let dir = home.join("state");
    for d in ["state", "answers", "goals/o", "repos"] {
        std::fs::create_dir_all(home.join(d)).unwrap();
    }
    let script = home.join("gh");
    common::exe::write(&script, STAND_IN);
    // SAFETY: no other test of this file reads or writes the environment.
    unsafe {
        std::env::set_var("MAKIBA_GH", &script);
        std::env::set_var("FAKE_GH_DIR", home.join("answers"));
        std::env::set_var("MAKIBA_GOALS_DIR", home.join("goals"));
        std::env::set_var("MAKIBA_REPOS_DIR", home.join("repos"));
        std::env::set_var("MAKIBA_TRIAGE_INTERVAL_MS", "500");
        std::env::set_var("MAKIBA_DOOR", "none");
    }
    std::fs::write(
        home.join("goals/o/bl.md"),
        "# Goals\n\n## G1 It is quiet\n- unmet if: it is loud\n",
    )
    .unwrap();
    let hold = json!([{"name": "on-hold"}]);
    let issues = json!([
        issue(1, "Open one", "Do it.", json!([])),
        issue(2, "Open two", "Do it.", json!([])),
        issue(5, "Waits for one", "Depends on #1, #9", json!([])),
        issue(6, "Waits for two", "Depends on #1, #2", json!([])),
        issue(7, "Held by hand too", "Depends on #1", hold),
        issue(8, "Waited for a closed one", "Depends on #9", json!([])),
        issue(
            10,
            "Waits for the owner too",
            "Depends on #1\n\nTest only: wait for the owner",
            json!([])
        ),
        issue_with(
            11,
            "Names no clause",
            &format!("Depends on #1{NO_CLAUSE}"),
            json!([])
        ),
        issue_with(
            12,
            "Names no clause, waited",
            &format!("Depends on #9{NO_CLAUSE}"),
            json!([])
        ),
    ]);
    // The stand-in answers every repository alike: `o/nl`, which has no goal ledger, has the same
    // Issues.
    std::fs::write(home.join("answers/issue-open.json"), issues.to_string()).unwrap();

    let w = StateWriter::open(&dir.join("state.db")).unwrap();
    w.ensure_project("bl", None, Some("https://github.com/o/bl"))
        .unwrap();
    w.ensure_project("nl", None, Some("https://github.com/o/nl"))
        .unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: "bl",
        title: Some("T"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let daemon = {
        let (dir, stop) = (dir.clone(), Arc::clone(&stop));
        std::thread::spawn(move || {
            makibad::run_until(&dir, &|| Box::new(Stub::new()) as Box<dyn Base>, stop)
        })
    };
    {
        let db = Connection::open(dir.join("state.db")).unwrap();
        let count = |kind: &str| -> i64 {
            db.query_row("SELECT COUNT(*) FROM events WHERE kind = ?1", [kind], |r| {
                r.get(0)
            })
            .unwrap()
        };
        wait("makibad to start", || count("dispatcher_started") > 0);
        w.append_event(&NewEvent {
            kind: "run_closed",
            actor: Some("secretary"),
            payload: Some(&json!({"task_id": "t1"})),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap();
        wait("the scan", || count("work_discovery_scanned") > 0);
    }
    stop.store(true, Ordering::SeqCst);
    let _ = daemon.join();

    let out = Command::new(MAKIBA)
        .args(["status", "--json"])
        .env("MAKIBA_STATE_DIR", &dir)
        .env("MAKIBA_PERSON_KEY", dir.join("no-person.key"))
        .env("MAKIBA_GATE_KEY", dir.join("no-gate.key"))
        .env("MAKIBA_DOOR", "none")
        .env("MAKIBA_PORT", "0")
        .env("MAKIBA_BASE", "stub")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let status: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "status --json printed no JSON ({e}): {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    let nw = &status["next_work"];
    let left_out = &nw["left_out"];
    let blocked = |issue: i64| &row_in(left_out, "o/bl", issue)["blocked_by"];
    let (r, open, closed) = ("o/bl", true, false);
    assert_eq!(
        blocked(5),
        &json!([blocker(r, 1, open, true), blocker(r, 9, closed, false)]),
        "{nw}"
    );
    assert_eq!(
        blocked(6),
        &json!([blocker(r, 1, open, false), blocker(r, 2, open, false)]),
        "{nw}"
    );
    // Something else holds each of these too, so closing #1 alone does not make it startable:
    // a label (#7), a `Test only:` line (#10), a goal clause the scan cannot read (#11).
    for issue in [7, 10, 11] {
        assert_eq!(
            blocked(issue),
            &json!([blocker(r, 1, open, false)]),
            "#{issue}: {nw}"
        );
    }
    // A candidate the goal clause leaves out keeps the blockers the scan read.
    let no_clause = row_in(left_out, "o/bl", 12);
    assert_eq!(no_clause["kind"], "goal_clause_unreadable", "{nw}");
    assert_eq!(
        no_clause["blocked_by"],
        json!([blocker(r, 9, closed, false)]),
        "{nw}"
    );
    // A repository with no goal ledger ranks none of its Issues: no blocker is alone there.
    assert_eq!(
        row_in(left_out, "o/nl", 5)["blocked_by"],
        json!([
            blocker("o/nl", 1, open, false),
            blocker("o/nl", 9, closed, false)
        ]),
        "{nw}"
    );
    let candidates = &nw["candidates"];
    assert_eq!(
        row_in(candidates, "o/bl", 8)["blocked_by"],
        json!([blocker(r, 9, closed, false)]),
        "{nw}"
    );
    assert_eq!(
        row_in(candidates, "o/bl", 1)["blocked_by"],
        json!([]),
        "{nw}"
    );

    let m = screen::model(&status, NOW_MS, &Words::new("en"));
    let not_ready = &m["ready"]["not_ready"];
    for issue in [5, 6, 7, 10, 11, 12] {
        assert_eq!(
            &row_in(not_ready, "o/bl", issue)["blocked_by"],
            blocked(issue),
            "{not_ready}"
        );
    }
}
