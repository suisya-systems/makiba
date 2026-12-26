//! Issue 2403: the number of runs a setting lane keeps follows `triage_lanes` and
//! `max_concurrent_workers` before the belt dispatches, and runs above a lowered number finish and
//! are not replaced.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::belt::{self, Belt};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

/// A hang watchdog only: every wait below waits for a recorded event.
const WAIT: Duration = Duration::from_secs(60);
const LEDGER: &str = "# Goals\n\n## G1 Ship small\n\n- unmet if: a task waits\n";

const STAND_IN: &str = r#"#!/bin/sh
what="$1 $2"; shift 2
num=
case "$what" in
  "issue list"|"pr list") ;;
  "issue view"|"pr view") num=$1; shift ;;
  *) echo "unexpected call: $what" >&2; exit 2 ;;
esac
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
dir="$FAKE_GH_DIR/${r%%/*}_${r#*/}"
mkdir -p "$dir"
if [ -n "$num" ]; then
  f="$dir/${what%% *}-$num.json"
  if [ -e "$f" ]; then cat "$f"; else echo "not found" >&2; exit 1; fi
else
  f="$dir/${what%% *}-$state.json"
  if [ -e "$f" ]; then cat "$f"; else echo '[]'; fi
fi
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(
            &script,
            common::issue_authors::answers(STAND_IN, common::issue_authors::Known::PerRepository),
        );
        for d in ["answers", "goals/o", "repos", "workers", "docs"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", root.join("answers"));
            std::env::set_var("MAKIBA_GOALS_DIR", root.join("goals"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "1");
            std::env::set_var(belt::READ_INTERVAL_ENV, "200");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

fn issue(n: i64) -> Value {
    let body = format!("Do {n}.\n\n## Goal clause\n\n- G1 the clause it serves\n");
    json!({"number": n, "title": format!("Issue {n}"), "body": body, "labels": [],
           "milestone": null, "createdAt": "2026-11-01T00:00:00Z",
           "updatedAt": "2026-11-01T00:00:00Z", "comments": []})
}

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    w: StateWriter,
    door: Door,
    person: String,
}

impl Org {
    fn new(slug: &str, issues: i64) -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        let org = Org {
            _tmp: tmp,
            db,
            w,
            door,
            person,
        };
        let dir = init().join(format!("answers/o_{slug}"));
        std::fs::create_dir_all(&dir).unwrap();
        let open: Vec<Value> = (1..=issues).map(issue).collect();
        std::fs::write(dir.join("issue-open.json"), json!(open).to_string()).unwrap();
        std::fs::write(init().join(format!("goals/o/{slug}.md")), LEDGER).unwrap();
        org
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    fn set(&self, key: &str, value: &str, project: Option<&str>) {
        let args = json!({"action": "set", "key": key, "value": value, "project": project});
        self.door
            .handle(Some(&self.person), "config", args, None, false)
            .unwrap_or_else(|e| panic!("set {key} {value}: {e:?}"));
    }

    fn pass(&self, belt: &mut Belt) {
        self.w
            .transaction(|w| belt.pass(w))
            .unwrap_or_else(|e| panic!("pass: {e:?}"));
    }

    fn live(&self) -> i64 {
        self.conn()
            .query_row("SELECT id FROM ranges WHERE status != 'ended'", [], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn dispatched(&self) -> Vec<i64> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT json_extract(payload_json, '$.issue') FROM events
                 WHERE kind = 'belt_dispatched' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn until_dispatched(&self, belt: &mut Belt, n: usize) {
        let start = Instant::now();
        while self.dispatched().len() < n {
            assert!(start.elapsed() < WAIT, "watchdog: {:?}", self.dispatched());
            self.pass(belt);
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn settle(&self, belt: &mut Belt) {
        for _ in 0..8 {
            self.pass(belt);
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn set_run(&self, range: i64, issue: i64, status: &str) {
        self.w
            .conn()
            .execute(
                "UPDATE runs SET status = ?2 WHERE task_id = ?1",
                params![format!("r{range}-{issue}"), status],
            )
            .unwrap();
    }
}

/// A lowered `max_concurrent_workers` holds the lane before its next dispatch.
#[test]
fn a_lowered_capacity_holds_the_lane_before_it_dispatches() {
    let org = Org::new("cap", 3);
    org.set("max_concurrent_workers", "3", None);
    org.set("triage_lanes", "3", Some("cap"));
    org.set("triage_lane", "on", Some("cap"));
    org.live();
    org.set("max_concurrent_workers", "1", None);
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    org.until_dispatched(&mut belt, 1);
    org.settle(&mut belt);
    assert_eq!(
        org.dispatched(),
        vec![1],
        "one at once under the lowered cap"
    );
}

/// Runs above a lowered `triage_lanes` finish and are not replaced until the count is below it.
#[test]
fn runs_above_a_lowered_number_are_not_replaced() {
    let org = Org::new("lower", 4);
    org.set("max_concurrent_workers", "3", None);
    org.set("triage_lanes", "3", Some("lower"));
    org.set("triage_lane", "on", Some("lower"));
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let l = org.live();
    org.until_dispatched(&mut belt, 3);
    org.set("triage_lanes", "2", Some("lower"));
    org.settle(&mut belt);
    assert_eq!(org.dispatched(), vec![1, 2, 3]);
    org.set_run(l, 1, "completed");
    org.settle(&mut belt);
    assert_eq!(org.dispatched(), vec![1, 2, 3], "two still count, as set");
    org.set_run(l, 2, "completed");
    org.until_dispatched(&mut belt, 4);
    assert_eq!(org.dispatched(), vec![1, 2, 3, 4]);
}
