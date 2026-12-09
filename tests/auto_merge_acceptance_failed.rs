//! Issue 1784: makibad asks for the merge of a head whose only failed check is `acceptance` and
//! whose every `acceptance-check:` line is approvable, itself, through the door's `merge` verb as
//! `src/daemon/auto_merge.rs` does for a ready head.
//!
//! Both sides: the reading of the failed jobs (`prwatch::only_approvable_acceptance`) and the
//! pass of makibad's own requests (`AutoMerge::pass`) on the record that reading leaves
//! (`acceptance_approvable`), and the pull-request skill, which no longer has the secretary call
//! merge for it.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::auto_merge::AutoMerge;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prwatch::only_approvable_acceptance;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const HEAD: &str = "dddddddddddddddddddddddddddddddddddddddd";

/// `gh api repos/o/r/actions/jobs/<id>/logs` prints `<folder>/log.<id>`; anything else fails.
const STAND_IN: &str = r#"#!/bin/sh
case "$2" in
  repos/*/actions/jobs/*/logs) id=${2#repos/*/actions/jobs/}; id=${id%/logs}
    if [ -e "$FAKE_GH_DIR/log.$id" ]; then cat "$FAKE_GH_DIR/log.$id"; exit 0; fi ;;
esac
echo "unexpected call: $*" >&2; exit 2
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        std::fs::create_dir_all(home.path().join("repos")).unwrap();
        // SAFETY: set once, before this file's tests read the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "acceptance");
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

fn gh() -> String {
    init().join("gh").display().to_string()
}

// ---- the reading of the failed jobs ----------------------------------------------------------

fn job(name: &str, id: i64) -> Value {
    json!({"name": name, "status": "completed", "conclusion": "failure", "id": id,
           "app": "github-actions"})
}

fn log(id: i64, lines: &[&str]) {
    let text: String = lines
        .iter()
        .map(|l| format!("2026-11-05T01:00:00.000Z {l}\n"))
        .collect();
    std::fs::write(init().join(format!("log.{id}")), text).unwrap();
}

fn reads(entries: &[Value]) -> bool {
    only_approvable_acceptance(&gh(), "o/r", entries, &AtomicBool::new(false))
}

#[test]
fn acceptance_alone_with_approvable_lines_is_read_as_approvable() {
    log(
        101,
        &[
            "acceptance-check: approvable changed tests/test_calc.py",
            "acceptance-check: approvable ignored tests/slow.rs 2",
            "    acceptance-check: not approvable",
        ],
    );
    let pass = json!({"name": "test", "status": "completed", "conclusion": "success", "id": 5,
                      "app": "github-actions"});
    assert!(reads(&[job("acceptance", 101), pass]));
}

#[test]
fn a_line_not_approvable_another_failed_check_or_no_record_is_not() {
    log(
        102,
        &[
            "acceptance-check: approvable changed tests/test_calc.py",
            "acceptance-check: not approvable",
        ],
    );
    assert!(!reads(&[job("acceptance", 102)]));

    log(
        103,
        &["acceptance-check: approvable changed tests/test_calc.py"],
    );
    assert!(!reads(&[job("acceptance", 103), job("test", 103)]));
    assert!(!reads(&[job("test", 103)]));

    log(104, &["some other line"]);
    assert!(!reads(&[job("acceptance", 104)]));
    // A log GitHub does not give.
    assert!(!reads(&[job("acceptance", 999)]));
    // Nothing failed.
    assert!(!reads(&[]));
}

// ---- the pass ---------------------------------------------------------------------------------

struct Case {
    _tmp: tempfile::TempDir,
    repo: String,
    db: PathBuf,
    door: Arc<Door>,
}

impl Case {
    /// PR 7 of task `t1`, followed, at head HEAD, whose CI failed.
    fn new(name: &str) -> Case {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: name,
            title: Some("T"),
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
        w.conn()
            .execute(
                "INSERT OR IGNORE INTO projects (slug, display_name) VALUES (?1, ?1)",
                [name],
            )
            .unwrap();
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2 WHERE slug = ?1",
                [name, &format!("https://github.com/o/{name}")],
            )
            .unwrap();
        issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Arc::new(Door::new(w, Arc::new(Stub::new()), "claude_code".into()));
        let c = Case {
            _tmp: tmp,
            repo: format!("o/{name}"),
            db,
            door,
        };
        c.append(
            "pr_opened",
            json!({"repo": c.repo, "pr": 7, "head_oid": HEAD}),
        );
        c.append(
            "ci_completed",
            json!({"repo": c.repo, "pr": 7, "head_oid": HEAD, "status": "failed",
                   "fail_count": 1, "pending_count": 0, "total_checks": 2,
                   "probe_attempts": 1}),
        );
        c
    }

    fn append(&self, kind: &str, payload: Value) -> i64 {
        let w = StateWriter::open(&self.db).unwrap();
        w.append_event(&NewEvent {
            kind,
            actor: Some("makibad"),
            payload: Some(&payload),
            run_task_id: Some("t1"),
            ..Default::default()
        })
        .unwrap()
    }

    /// The PR watch's record that the failure is `acceptance` alone with approvable lines.
    fn approvable(&self) -> i64 {
        self.append(
            "acceptance_approvable",
            json!({"repo": self.repo, "pr": 7, "head_oid": HEAD}),
        )
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    /// The `merge` commands makibad made, oldest first.
    fn makibad_requests(&self) -> Vec<Value> {
        let db = self.conn();
        let mut st = db
            .prepare("SELECT args_json FROM commands WHERE verb = 'merge' AND actor = 'makibad' ORDER BY id")
            .unwrap();
        st.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
            .collect()
    }

    fn passes(&self, m: &mut AutoMerge, times: usize) {
        let w = StateWriter::open(&self.db).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        for _ in 0..times {
            loop {
                m.pass(&w).unwrap();
                if m.in_flight() == 0 {
                    break;
                }
                assert!(Instant::now() < deadline, "not done within 30 s");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

#[test]
fn a_failed_head_with_the_record_is_asked_for_once_by_makibad() {
    let c = Case::new("acc-ask");
    let mut m = AutoMerge::new(Arc::clone(&c.door), Duration::ZERO);
    c.passes(&mut m, 3);
    assert!(c.makibad_requests().is_empty(), "no record, no request");

    c.approvable();
    c.passes(&mut m, 5);
    let asked = c.makibad_requests();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0]["head"], json!(HEAD));
    assert_eq!(asked[0]["action"], json!("request"));
    // And the secretary is told of it, as for any request of makibad's.
    let told: i64 = c
        .conn()
        .query_row(
            "SELECT count(*) FROM events WHERE kind = 'merge_auto_requested'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(told, 1);
}

#[test]
fn a_newer_ci_result_or_a_request_already_made_leaves_it_alone() {
    // A newer result of the same head: the record is no longer the newest word on it.
    let c = Case::new("acc-newer");
    c.approvable();
    c.append(
        "ci_completed",
        json!({"repo": c.repo, "pr": 7, "head_oid": HEAD, "status": "failed",
               "fail_count": 2, "pending_count": 0, "total_checks": 2, "probe_attempts": 1}),
    );
    let mut m = AutoMerge::new(Arc::clone(&c.door), Duration::ZERO);
    c.passes(&mut m, 4);
    assert!(c.makibad_requests().is_empty());

    // A request the secretary already made for the head.
    let c = Case::new("acc-made");
    c.approvable();
    c.conn()
        .execute(
            "INSERT INTO commands (actor, verb, status, args_json)
             VALUES ('secretary', 'merge', 'rejected', ?1)",
            [json!({"action": "request", "repo": c.repo, "pr": 7, "head": HEAD}).to_string()],
        )
        .unwrap();
    let mut m = AutoMerge::new(Arc::clone(&c.door), Duration::ZERO);
    c.passes(&mut m, 4);
    assert!(c.makibad_requests().is_empty());
}

#[test]
fn a_hold_keeps_makibad_from_asking() {
    let c = Case::new("acc-hold");
    c.approvable();
    c.append(
        "merge_held",
        json!({"repo": c.repo, "pr": 7, "head": HEAD, "keep": true, "task": "t1"}),
    );
    let mut m = AutoMerge::new(Arc::clone(&c.door), Duration::ZERO);
    c.passes(&mut m, 4);
    assert!(c.makibad_requests().is_empty());
}

// ---- the secretary's skill -------------------------------------------------------------------

fn skill() -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/pull-request/SKILL.md");
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

#[test]
fn the_skill_does_not_have_the_secretary_ask_for_it() {
    let text = skill();
    let bullet = text
        .lines()
        .find(|l| l.contains("Failed only in `acceptance`"))
        .expect("the skill names the case");
    assert!(
        !bullet.contains("mcp__makiba__merge `request`"),
        "the skill still has the secretary call merge for it: {bullet}"
    );
    assert!(
        !bullet.contains("`makibad` asks for the merge of that head itself"),
        "the skill still says that makibad asks for it: {bullet}"
    );
    assert!(
        !text.contains("the two requests"),
        "the list of the secretary's own requests still counts this one"
    );
}
