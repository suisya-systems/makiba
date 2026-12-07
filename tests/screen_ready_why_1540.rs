//! Declared test of Issue 1540: the reason beside a ready Issue is in the person's language. The
//! scan records the facts its English sentence `why` is composed of (`why_facts`), and
//! `makiba screen model` says them in rows of `roles/locale/screen/`. A candidate without the
//! facts, or with facts that cannot be said whole, shows `why`. The two phrases that were the
//! same on every row (it can run beside other work; nothing it waits for is open) are not shown
//! (the owner's answer on the design).
//!
//! The scan test runs `makibad` in this process on the stand-in base, as
//! `tests/goal_clause_form.rs` does. The Japanese is written as escapes:
//! tools/check_language.py allows no Japanese under tests/ outside tests/fixtures/i18n/.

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

/// The recorded English sentence of every candidate built here.
const WHY: &str = "priority medium, parallelizable (can fill a free slot), effort M (estimated), \
                   dependencies resolved";

const PRIORITY_HIGH: &str = "\u{512a}\u{5148}\u{5ea6} \u{9ad8}";
const PRIORITY_MEDIUM: &str = "\u{512a}\u{5148}\u{5ea6} \u{4e2d}";
const PRIORITY_LOW: &str = "\u{512a}\u{5148}\u{5ea6} \u{4f4e}";
const RECENT_MERGE: &str =
    "\u{6700}\u{8fd1}\u{306e}\u{30de}\u{30fc}\u{30b8}\u{306e}\u{7d9a}\u{304d}";
const LINE_NOT_READ: &str =
    "\u{8aad}\u{3081}\u{306a}\u{304b}\u{3063}\u{305f}\u{5f85}\u{3061}\u{5148}\u{306e}\u{884c}: ";
const SIZE: &str = "\u{898f}\u{6a21} ";
const ESTIMATE: &str = "\u{ff08}\u{898b}\u{7a4d}\u{3082}\u{308a}\u{ff09}";

fn candidate(facts: Value) -> Value {
    let mut c = json!({"repo": "o/why", "issue": 5, "title": "T", "clause_id": null,
                       "clause_heading": null, "why": WHY, "size": "M", "size_estimated": true,
                       "recommended": false, "forwarded": false});
    if !facts.is_null() {
        c["why_facts"] = facts;
    }
    c
}

fn facts(priority: &str, recent_merge: bool, lines: &[&str]) -> Value {
    json!({"priority": priority, "recent_merge": recent_merge, "parallel": true,
           "lines_not_read": lines})
}

/// `ready.rows[0].why` of the model of a status holding the one candidate.
fn said(candidate: Value, lang: &str) -> Value {
    let status = json!({
        "makibad": {"pid": 4242, "heartbeat_at": "2026-11-24T09:59:57.000Z",
                    "subscribed": true, "running": true},
        "merge_approval_mode": "human", "merge_approval_mode_here": "human",
        "organization": "makiba", "projects": [], "runs": [], "terminals": [], "anomalies": [],
        "pending": [], "pr_watches": [], "pull_requests": [], "ranges": [], "belt": [],
        "next_work": {"scan_id": 1, "scanned_at": "2026-11-24T09:40:00.000Z",
                      "trigger": "run_closed", "status": "candidates_found", "error": null,
                      "candidate_count": 1, "input_truncated": "", "candidates": [candidate],
                      "candidates_not_recorded": 0, "left_out": [], "left_out_not_recorded": 0}
    });
    screen::model(&status, NOW_MS, &Words::new(lang))["ready"]["rows"][0]["why"].clone()
}

fn dots(parts: &[&str]) -> Value {
    json!(parts.join(" \u{b7} "))
}

#[test]
fn a_ready_rows_reason_comes_from_the_locale_rows() {
    let c = candidate(facts("medium", false, &[]));
    let size = format!("{SIZE}M{ESTIMATE}");
    assert_eq!(said(c.clone(), "ja"), dots(&[PRIORITY_MEDIUM, &size]));
    assert_eq!(
        said(c, "en"),
        dots(&["priority medium", "size M (estimate)"])
    );
}

#[test]
fn every_kind_of_fact_is_said() {
    let lines = ["It also depends on", "and requires"];
    let mut high = candidate(facts("high", true, &lines));
    high["size"] = json!("S");
    high["size_estimated"] = json!(false);
    let size = format!("{SIZE}S");
    let first = format!("{LINE_NOT_READ}{}", lines[0]);
    let second = format!("{LINE_NOT_READ}{}", lines[1]);
    assert_eq!(
        said(high.clone(), "ja"),
        dots(&[PRIORITY_HIGH, RECENT_MERGE, &size, &first, &second])
    );
    assert_eq!(
        said(high, "en"),
        dots(&[
            "priority high",
            "follows a recent merge",
            "size S",
            "a line about what it waits for was not read: It also depends on",
            "a line about what it waits for was not read: and requires",
        ])
    );
    let low = candidate(facts("low", false, &[]));
    let size = format!("{SIZE}M{ESTIMATE}");
    assert_eq!(said(low.clone(), "ja"), dots(&[PRIORITY_LOW, &size]));
    assert_eq!(
        said(low, "en"),
        dots(&["priority low", "size M (estimate)"])
    );
}

#[test]
fn a_scan_without_the_facts_shows_why() {
    for lang in ["ja", "en"] {
        assert_eq!(said(candidate(Value::Null), lang), json!(WHY));
    }
}

#[test]
fn facts_that_cannot_be_said_whole_show_why() {
    let mut no_size = candidate(facts("medium", false, &[]));
    no_size["size"] = Value::Null;
    let bad = [
        candidate(facts("urgent", false, &[])),
        candidate(json!({"priority": "medium", "lines_not_read": []})),
        candidate(json!({"priority": "medium", "recent_merge": false})),
        candidate(json!({"priority": "medium", "recent_merge": false, "lines_not_read": [1]})),
        candidate(json!("medium")),
        no_size,
    ];
    for c in bad {
        assert_eq!(said(c.clone(), "ja"), json!(WHY), "{c}");
    }
}

const STAND_IN: &str = r#"#!/bin/sh
# gh <issue|pr> list --repo github.com/<owner>/<name> --state <s> [...]: the file of that read.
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

/// The one test of this file that sets the environment and starts `makibad`; the others call only
/// the pure model, which reads none of it.
#[test]
fn a_scan_records_the_facts_and_the_screen_says_them() {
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
        home.join("goals/o/why.md"),
        "# Goals\n\n## G1 It is quiet\n- unmet if: it is loud\n",
    )
    .unwrap();
    let issues = json!([{
        "number": 5, "title": "Quiet it", "labels": [], "milestone": null, "comments": [],
        "body": "Do it.\n\nIt also depends on\n#3 some day.\n",
        "updatedAt": "2026-11-20T10:00:00Z", "createdAt": "2026-11-01T10:00:00Z"
    }]);
    std::fs::write(home.join("answers/issue-open.json"), issues.to_string()).unwrap();

    let w = StateWriter::open(&dir.join("state.db")).unwrap();
    w.ensure_project("why", None, Some("https://github.com/o/why"))
        .unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: "why",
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
    let recorded = &status["next_work"]["candidates"][0];
    assert_eq!(
        recorded["why_facts"],
        json!({"priority": "medium", "recent_merge": false, "parallel": true,
               "lines_not_read": ["It also depends on"]}),
        "{recorded}"
    );
    // The English sentence is recorded as before.
    let why = recorded["why"].as_str().unwrap_or("");
    assert!(why.starts_with("priority medium, parallelizable"), "{why}");
    assert!(
        why.ends_with("; dependency line not read: It also depends on"),
        "{why}"
    );

    let model = screen::model(&status, NOW_MS, &Words::new("ja"));
    let size = format!("{SIZE}S{ESTIMATE}");
    let line = format!("{LINE_NOT_READ}It also depends on");
    assert_eq!(
        model["ready"]["rows"][0]["why"],
        dots(&[PRIORITY_MEDIUM, &size, &line])
    );
}
