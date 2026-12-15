//! Issue 745: the triage scan leaves out an open Issue that a merged pull request already built.
//!
//! An open Issue whose number a merged pull request of the same repository names as built (in its
//! title, or with a closing keyword) is not a candidate: it is listed under `left_out` with that
//! pull request's number, so the secretary closes the Issue instead of dispatching it. Range 40
//! dispatched Issue 573 although #611 had built it some forty merges earlier, so the merge here
//! sits behind more merges than the scan's ten recent ones. A title alone does not count when
//! the pull request's body says it is only `Part of` the Issue (Issue 2169).
//!
//! `makibad` runs in this process on the stand-in base, as in `tests/goal_clause_form.rs`: a close
//! is a `run_closed` appended here, and `gh` is a stand-in script (`MAKIBA_GH`) that answers
//! `issue list` / `pr list` from files, honours `--limit`, and refuses any other call, so no test
//! reaches the network.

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

/// Merged pull requests newer than the ones that name the Issues: more than the scan's recent
/// merges read (ten, read three times over).
const NEWER_MERGES: i64 = 45;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();
static SCANNED: OnceLock<Value> = OnceLock::new();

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

fn issue(number: i64, title: &str, body: &str, created: &str) -> Value {
    json!({"number": number, "title": title, "body": body, "labels": [],
           "updatedAt": format!("2026-11-{:02}T10:00:00Z", number % 20 + 1),
           "createdAt": created, "milestone": null, "comments": []})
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

/// `next_work` of `makiba status --json` after one scan of project `built` (repository
/// `o/built`, with a ledger); made once for the tests of this file.
fn next_work() -> &'static Value {
    SCANNED.get_or_init(|| {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        w.ensure_project("built", None, Some("https://github.com/o/built"))
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "built",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        std::fs::write(home.join("goals/o/built.md"), LEDGER).unwrap();
        let early = "2026-09-01T10:00:00Z";
        let issues = [
            issue(91, "Named in a merged title", "Do it.\n", early),
            issue(92, "Closed by a merged keyword", "Do it.\n", early),
            issue(93, "Named by nobody", "Do it.\n", early),
            issue(94, "Named only in another repository", "Do it.\n", early),
            issue(95, "Waits on the built one", "Depends on #91\n", early),
            issue(96, "Only partly built", "Do it.\n", early),
            issue(
                98,
                "Opened after the merge naming it",
                "Do it.\n",
                "2026-11-20T10:00:00Z",
            ),
        ];
        // Newest first, as `--search sort:updated-desc` gives them.
        let mut prs: Vec<Value> = (0..NEWER_MERGES)
            .map(|i| {
                merged(
                    300 + i,
                    "Other work",
                    "",
                    &format!("2026-11-{:02}T{:02}:00:00Z", 28 - i / 24, 23 - i % 24),
                )
            })
            .collect();
        prs.extend([
            merged(
                200,
                "Do the thing (#91, corrected test)",
                "",
                "2026-10-05T10:00:00Z",
            ),
            merged(
                201,
                "Another thing",
                "It was done.\n\nCloses #92\n",
                "2026-10-04T10:00:00Z",
            ),
            merged(202, "Port it (o/other#94)", "", "2026-10-03T10:00:00Z"),
            merged(203, "Older work (#98)", "", "2026-10-02T10:00:00Z"),
            merged(
                204,
                "One site of the sweep (#96)",
                "Part of #96 (the Issue stays open; the other sites are left).\n",
                "2026-10-01T10:00:00Z",
            ),
        ]);
        let answers = home.join("answers").join("o_built");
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

/// The one `left_out` entry of Issue `n`.
fn left(v: &Value, n: i64) -> &Value {
    let e = with_issue(v, "left_out", n);
    assert_eq!(e.len(), 1, "left_out entries of #{n}: {v}");
    e[0]
}

fn reason(e: &Value) -> &str {
    e["reason"].as_str().unwrap_or("")
}

/// An open Issue a merged pull request names in its title is no candidate: it is left out with
/// that pull request's number, though more merges than the recent ones came after it.
#[test]
fn an_issue_named_in_a_merged_title_is_left_out_with_the_pr() {
    let v = next_work();
    assert!(with_issue(v, "candidates", 91).is_empty(), "{v}");
    let e = left(v, 91);
    assert_eq!(e["kind"], json!("built_by_merged_pr"), "{v}");
    assert_eq!(e["title"], json!("Named in a merged title"), "{v}");
    assert_eq!(e["project"], json!("built"), "{v}");
    assert!(reason(e).contains("#200"), "{v}");
}

/// A closing keyword in a merged pull request's body names the Issue as built too.
#[test]
fn an_issue_closed_by_a_merged_keyword_is_left_out_with_the_pr() {
    let v = next_work();
    assert!(with_issue(v, "candidates", 92).is_empty(), "{v}");
    let e = left(v, 92);
    assert_eq!(e["kind"], json!("built_by_merged_pr"), "{v}");
    assert!(reason(e).contains("#201"), "{v}");
}

/// An Issue no merged pull request names, one named only in another repository's form, and one
/// opened after the merge that names its number stay candidates.
#[test]
fn an_issue_not_built_here_stays_a_candidate() {
    let v = next_work();
    for n in [93, 94, 98] {
        assert_eq!(with_issue(v, "candidates", n).len(), 1, "#{n}: {v}");
        assert!(with_issue(v, "left_out", n).is_empty(), "#{n}: {v}");
    }
}

/// Issue 2169: a merged pull request that names an Issue in its title and says in its body that
/// it is only part of it does not build the Issue.
#[test]
fn an_issue_a_merged_pr_is_only_part_of_stays_a_candidate() {
    let v = next_work();
    assert_eq!(with_issue(v, "candidates", 96).len(), 1, "{v}");
    assert!(with_issue(v, "left_out", 96).is_empty(), "{v}");
}

/// An Issue that waits on the built one is no longer held by it.
#[test]
fn an_issue_waiting_on_the_built_one_is_a_candidate() {
    let v = next_work();
    assert_eq!(with_issue(v, "candidates", 95).len(), 1, "{v}");
    assert!(with_issue(v, "left_out", 95).is_empty(), "{v}");
}
