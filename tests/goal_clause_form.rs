//! Issue 684: a `## Goal clause` section the scan cannot read is not read as naming no clause.
//!
//! The scan reads an Issue's clause from the first list line `- G<number> ...` under its
//! `## Goal clause` heading. A section with no such line (a bare `G2 ...`, nothing at all, or a
//! number that does not parse) leaves the Issue out of `next_work` as `goal_clause_unreadable`
//! with the line it read; an Issue with no section still ranks as naming none. The `issue` skill
//! shows the exact form.
//!
//! `makibad` runs in this process on the stand-in base, as in `tests/candidates_read.rs`: a close
//! is a `run_closed` appended here, and `gh` is a stand-in script (`MAKIBA_GH`) that answers
//! `issue list` / `pr list` from files and refuses any other call, so no test reaches the network.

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
const SKILL: &str = include_str!("../skills/issue/SKILL.md");

const STAND_IN: &str = r#"#!/bin/sh
# gh <issue|pr> list --repo github.com/<owner>/<name> --state <s> [...]: the file of that read.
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
case "$repo" in github.com/*/*) ;; *) echo "unexpected repo: $repo" >&2; exit 2 ;; esac
r=${repo#github.com/}
f="$FAKE_GH_DIR/${r%%/*}_${r#*/}/${what%% *}-$state.json"
if [ -e "$f" ]; then cat "$f"; else echo '[]'; fi
"#;

const LEDGER: &str = "# Goals\n\n## G1 It runs its own development\n- unmet if: nothing is proposed\n\n\
                      ## G2 It is quiet\n- unmet if: it is loud\n";

const FORM: &str = "goal clause not in the form `- G<number> ...`";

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

fn issue(number: i64, title: &str, body: &str) -> Value {
    json!({"number": number, "title": title, "body": body, "labels": [],
           "updatedAt": format!("2026-11-{:02}T10:00:00Z", number % 20 + 1),
           "createdAt": "2026-11-01T10:00:00Z", "milestone": null, "comments": []})
}

/// `next_work` of `makiba status --json` after one scan of project `form` (repository `o/form`,
/// with a ledger) and its five Issues; made once for the tests of this file.
fn next_work() -> &'static Value {
    SCANNED.get_or_init(|| {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let w = StateWriter::open(&dir.join("state.db")).unwrap();
        w.ensure_project("form", None, Some("https://github.com/o/form"))
            .unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "form",
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        std::fs::write(home.join("goals/o/form.md"), LEDGER).unwrap();
        let issues = [
            issue(
                81,
                "Bare clause",
                "Do it.\n\n## Goal clause\n\nG2 It is quiet\n",
            ),
            issue(
                82,
                "Listed clause",
                "Do it.\n\n## Goal clause\n\n- G2 It is quiet\n",
            ),
            issue(83, "No section", "Do it.\n"),
            issue(
                84,
                "Empty section",
                "Do it.\n\n## Goal clause\n\n## Notes\n\n- G2 It is quiet\n",
            ),
            issue(
                85,
                "Overflowing number",
                "Do it.\n\n## Goal clause\n\n- G4294967296 It is quiet\n",
            ),
        ];
        let answers = home.join("answers").join("o_form");
        std::fs::create_dir_all(&answers).unwrap();
        std::fs::write(
            answers.join("issue-open.json"),
            serde_json::to_string(&issues).unwrap(),
        )
        .unwrap();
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

/// A bare `G2 ...` line is reported with the reason and the line, not ordered as naming none; a
/// list line still names its clause, and no section still names none.
#[test]
fn a_bare_clause_line_is_left_out_with_the_reason() {
    let v = next_work();
    let bare = left(v, 81);
    assert_eq!(bare["kind"], json!("goal_clause_unreadable"), "{v}");
    assert_eq!(bare["title"], json!("Bare clause"), "{v}");
    assert!(reason(bare).contains(FORM), "{v}");
    assert!(reason(bare).contains("G2 It is quiet"), "{v}");
    assert!(with_issue(v, "candidates", 81).is_empty(), "{v}");

    let listed = with_issue(v, "candidates", 82);
    assert_eq!(listed.len(), 1, "{v}");
    assert_eq!(listed[0]["clause_id"], json!("G2"), "{v}");
    let none = with_issue(v, "candidates", 83);
    assert_eq!(none.len(), 1, "{v}");
    assert_eq!(none[0]["clause_id"], Value::Null, "{v}");
    assert!(with_issue(v, "left_out", 82).is_empty(), "{v}");
    assert!(with_issue(v, "left_out", 83).is_empty(), "{v}");
}

/// A section with no line before the next heading, or with a number that does not parse, is
/// reported too.
#[test]
fn an_empty_or_unparsable_clause_section_is_left_out() {
    let v = next_work();
    let empty = left(v, 84);
    assert_eq!(empty["kind"], json!("goal_clause_unreadable"), "{v}");
    assert!(reason(empty).contains(FORM), "{v}");
    assert!(reason(empty).contains("(empty)"), "{v}");
    let over = left(v, 85);
    assert_eq!(over["kind"], json!("goal_clause_unreadable"), "{v}");
    assert!(reason(over).contains("- G4294967296 It is quiet"), "{v}");
    assert!(with_issue(v, "candidates", 84).is_empty(), "{v}");
    assert!(with_issue(v, "candidates", 85).is_empty(), "{v}");
}

/// The `issue` skill shows the exact form of the clause line.
#[test]
fn the_issue_skill_shows_the_list_form() {
    assert!(
        SKILL.contains("`- G<number> <heading>`"),
        "skills/issue/SKILL.md does not show the form `- G<number> <heading>`"
    );
}
