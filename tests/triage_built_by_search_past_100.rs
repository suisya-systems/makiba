//! Issue 1072: the triage scan's search by number (Issue 783) when it returns 100 rows.
//!
//! The scan searches the merged pull requests by an Issue's number to find the one that built it.
//! Here 100 merged pull requests hold `#91` in their body without building it, and the one that
//! builds #91 is the 101st row of that search: the scan leaves #91 out as `built_by_merged_pr`.
//! And 1000 merged pull requests hold `#92` ahead of the one that builds #92, more than one search
//! returns: #92 stays a candidate, since it cannot be told built, and the scan marks its input as
//! cut short (`input_truncated` holds `naming_merges`). All of them sit behind 120 newer merges
//! that name no Issue, so the window of the last 100 merges holds none of them.
//!
//! `makibad` runs in this process on the stand-in base, as in `tests/triage_built_by_search.rs`:
//! a close is a `run_closed` appended here, and the GitHub CLI is a stand-in script (`MAKIBA_GH`)
//! that answers `issue list` / `pr list` from files, honours `--limit`, gives for a `--search` that
//! starts with a number only the rows holding `#<number>` (a stand-in of GitHub's search), and
//! refuses any other call, so no test reaches the network.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

/// The answer files hold one row per line between `[` and `]`; the first `--limit` rows are given,
/// after a search by number keeps only the rows that hold `#<number>`.
const STAND_IN: &str = r##"#!/bin/sh
# <issue|pr> list --repo github.com/<owner>/<name> --state <s> [...]: the file of that read.
what="$1 $2"; shift 2
case "$what" in "issue list"|"pr list") ;; *) echo "unexpected call: $what" >&2; exit 2 ;; esac
repo=; state=; limit=1000000; num=
while [ $# -gt 0 ]; do
  case "$1" in
    --repo) repo=$2; shift 2 ;;
    --state) state=$2; shift 2 ;;
    --limit) limit=$2; shift 2 ;;
    --search)
      case "$2" in [0-9]*) num=${2%% *} ;; esac
      shift 2 ;;
    --json|--base) shift 2 ;;
    *) echo "unexpected argument: $1" >&2; exit 2 ;;
  esac
done
case "$repo" in github.com/*/*) ;; *) echo "unexpected repo: $repo" >&2; exit 2 ;; esac
r=${repo#github.com/}
f="$FAKE_GH_DIR/${r%%/*}_${r#*/}/${what%% *}-$state.json"
if [ ! -e "$f" ]; then echo '[]'; exit 0; fi
awk -v n="$limit" -v num="$num" '
  NR == 1 { print; next }
  /^\]/ { print; exit }
  num != "" && $0 !~ ("#" num "([^0-9]|$)") { next }
  { c++; if (c <= n) { l = $0; sub(/,$/, "", l); printf "%s%s\n", (c > 1 ? "," : ""), l } }
' "$f"
"##;

const LEDGER: &str = "# Goals\n\n## G1 It runs its own development\n- unmet if: nothing is proposed\n\n\
                      ## G2 It is quiet\n- unmet if: it is loud\n";

/// Merged pull requests newer than the ones that name the Issues: more than the window of 100.
const NEWER_MERGES: i64 = 120;

/// Merged pull requests that hold `#91` without building it, ahead of the one that does: its
/// search by number gives that one as its 101st row.
const AHEAD_OF_91: i64 = 100;

/// Merged pull requests that hold `#92` without building it, ahead of the one that does: more
/// than one search by number returns.
const AHEAD_OF_92: i64 = 1000;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();
static SCANNED: OnceLock<Value> = OnceLock::new();

/// The shared folder: the stand-in and its answers, the goal ledgers, the repositories.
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

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(30);
    while Instant::now() < until {
        if ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("timed out waiting for {what}");
}

/// An open Issue naming goal clause `clause` (`1` or `2`).
fn issue(number: i64, title: &str, clause: u32) -> Value {
    let body = if clause == 1 {
        "Do it.\n\n## Goal clause\n\n- G1 It runs its own development\n"
    } else {
        "Do it.\n\n## Goal clause\n\n- G2 It is quiet\n"
    };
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

/// `next_work` of `makiba status --json` after one scan of project `deep` (repository `o/deep`,
/// with a ledger); made once for the tests of this file.
fn next_work() -> &'static Value {
    SCANNED.get_or_init(|| {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        w.ensure_project("deep", None, Some("https://github.com/o/deep"))
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "deep",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        std::fs::write(home.join("goals/o/deep.md"), LEDGER).unwrap();
        let issues = [
            issue(91, "Built by the 101st row of its search", 1),
            issue(92, "Built past the rows of its search", 1),
            issue(93, "Plain work", 2),
        ];
        // Newest first, as `--search sort:updated-desc` gives them; every merge after the
        // Issues were opened. The minute counts down from the newest.
        let at = |k: i64| {
            let m = 20 * 24 * 60 - k;
            format!(
                "2026-10-{:02}T{:02}:{:02}:00Z",
                m / (24 * 60) + 1,
                m / 60 % 24,
                m % 60
            )
        };
        let mut prs: Vec<Value> = Vec::new();
        for _ in 0..NEWER_MERGES {
            let k = prs.len() as i64;
            prs.push(merged(3000 + k, "Other work", "", &at(k)));
        }
        for _ in 0..AHEAD_OF_91 {
            let k = prs.len() as i64;
            prs.push(merged(
                3000 + k,
                "Related work",
                "See #91 for the context.",
                &at(k),
            ));
        }
        let k = prs.len() as i64;
        prs.push(merged(200, "Do the thing (#91)", "", &at(k)));
        for _ in 0..AHEAD_OF_92 {
            let k = prs.len() as i64;
            prs.push(merged(
                3000 + k,
                "Related work",
                "See #92 for the context.",
                &at(k),
            ));
        }
        let k = prs.len() as i64;
        prs.push(merged(201, "Another thing", "Closes #92", &at(k)));
        let answers = home.join("answers").join("o_deep");
        std::fs::create_dir_all(&answers).unwrap();
        std::fs::write(answers.join("issue-open.json"), rows(&issues)).unwrap();
        std::fs::write(answers.join("pr-merged.json"), rows(&prs)).unwrap();
        {
            let _d = Daemon::start(&dir);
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
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "status --json printed no JSON ({e}): {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )
        });
        v["next_work"].clone()
    })
}

/// The entries of `array` in `v` whose `issue` is `n`.
fn with_issue<'a>(v: &'a Value, array: &str, n: i64) -> Vec<&'a Value> {
    v[array]
        .as_array()
        .unwrap_or_else(|| panic!("no array {array}: {v}"))
        .iter()
        .filter(|e| e["issue"] == json!(n))
        .collect()
}

/// The Issue whose building merge is the 101st row of its search by number is left out with that
/// pull request's number and is no candidate.
#[test]
fn an_issue_built_by_the_101st_row_of_its_search_is_left_out() {
    let v = next_work();
    assert!(with_issue(v, "candidates", 91).is_empty(), "#91: {v}");
    let e = with_issue(v, "left_out", 91);
    assert_eq!(e.len(), 1, "left_out entries of #91: {v}");
    assert_eq!(e[0]["kind"], json!("built_by_merged_pr"), "#91: {v}");
    let reason = e[0]["reason"].as_str().unwrap_or("");
    assert!(reason.contains("#200"), "#91: {v}");
}

/// The Issue whose search by number returns as many rows as it asked for, none building it, is
/// not taken as unbuilt in silence: the scan marks the search as cut short.
#[test]
fn a_search_by_number_cut_short_marks_the_scan_input_truncated() {
    let v = next_work();
    let cut = v["input_truncated"].as_str().unwrap_or("");
    assert!(
        cut.split(',').any(|k| k == "naming_merges"),
        "input_truncated does not hold naming_merges: {v}"
    );
    assert_eq!(with_issue(v, "candidates", 92).len(), 1, "#92: {v}");
}

/// The Issue no merge names stays a candidate.
#[test]
fn the_plain_issue_is_a_candidate() {
    let v = next_work();
    assert_eq!(with_issue(v, "candidates", 93).len(), 1, "#93: {v}");
    assert!(with_issue(v, "left_out", 93).is_empty(), "#93: {v}");
}
