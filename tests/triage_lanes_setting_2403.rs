//! Issue 2403: the person sets how many triage lanes run at once for a project, in their own shell
//! (`makiba config set triage_lanes N --project <slug>`). One lane keeps up to N counted runs;
//! each takes the next ledger-ordered Issue not taken by another. Unset, it is 1, as before.
//!
//! No daemon runs: each test opens a state of its own with a project of its own, and the belt's
//! `gh` is a stand-in script answering from files, so no test reaches the network.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::belt::{self, Belt};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::{DoorError, Role};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

/// A hang watchdog only: every wait below waits for a recorded event.
const WAIT: Duration = Duration::from_secs(60);
const KEY: &str = "triage_lane";
const LANES: &str = "triage_lanes";
const LEDGER: &str = "# Goals\n\n## G1 Ship small\n\n- unmet if: a task waits\n\n## G2 Keep it safe\n\n- unmet if: a gate is open\n";

/// `gh issue|pr list --repo github.com/<o>/<n> --state <s> ...`: the file `<what>-<state>.json`
/// of the repository's folder, else `[]`; `gh issue|pr view <n> ...`: the file `<what>-<n>.json`,
/// else a failure. Anything else is refused.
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

/// The folder the tests share: the stand-in, its answers, the goal ledgers, the clones and the
/// workplaces. Each test has a project of its own, so their answers and ledgers do not meet.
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

/// An open Issue of the stand-in that serves clause G`clause` of the ledger.
fn issue(n: i64, clause: u32) -> Value {
    let body = format!("Do {n}.\n\n## Goal clause\n\n- G{clause} the clause it serves\n");
    json!({"number": n, "title": format!("Issue {n}"), "body": body, "labels": [],
           "milestone": null, "createdAt": "2026-11-01T00:00:00Z",
           "updatedAt": "2026-11-01T00:00:00Z", "comments": []})
}

struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    slug: String,
    w: StateWriter,
    door: Door,
    person: String,
    operator: String,
    secretary: String,
    worker: String,
}

impl Org {
    fn new(slug: &str) -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let operator = issue_key(&w, Role::Person, "operator", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let worker = issue_key(&w, Role::Worker, "w-t1", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let w = StateWriter::open(&db).unwrap();
        let org = Org {
            _tmp: tmp,
            db,
            slug: slug.into(),
            w,
            door,
            person,
            operator,
            secretary,
            worker,
        };
        let dir = init().join(format!("answers/o_{slug}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("issue-open.json"), "[]").unwrap();
        let _ = std::fs::remove_file(org.ledger_path());
        org
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    fn issues(&self, open: &[Value]) {
        let dir = init().join(format!("answers/o_{}", self.slug));
        std::fs::write(dir.join("issue-open.json"), json!(open).to_string()).unwrap();
    }

    fn ledger_path(&self) -> PathBuf {
        init().join(format!("goals/o/{}.md", self.slug))
    }

    fn config(
        &self,
        key: &str,
        action: &str,
        setting: &str,
        value: Option<&str>,
        project: Option<&str>,
    ) -> Result<Value, DoorError> {
        let args = json!({"action": action, "key": setting, "value": value, "project": project});
        self.door.handle(Some(key), "config", args, None, false)
    }

    /// The person sets `triage_lane` of the project.
    fn on(&self) {
        self.config(&self.person, "set", KEY, Some("on"), Some(&self.slug))
            .unwrap_or_else(|e| panic!("set on: {e:?}"));
    }

    fn set_lanes(&self, value: &str) -> Result<Value, DoorError> {
        self.config(&self.person, "set", LANES, Some(value), Some(&self.slug))
    }

    fn capacity(&self, n: &str) {
        self.config(&self.person, "set", "max_concurrent_workers", Some(n), None)
            .unwrap();
    }

    fn pass(&self, belt: &mut Belt) {
        self.w
            .transaction(|w| belt.pass(w))
            .unwrap_or_else(|e| panic!("pass: {e:?}"));
    }

    fn fill(&self) {
        self.w
            .transaction(|w| belt::fill(w, "fake"))
            .unwrap_or_else(|e| panic!("fill: {e:?}"));
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn config_sets(&self) -> i64 {
        self.count("SELECT count(*) FROM events WHERE kind = 'config_set'")
    }

    fn at_once(&self, range: i64) -> i64 {
        self.count(&format!("SELECT at_once FROM ranges WHERE id = {range}"))
    }

    /// The only range of the project that is not ended.
    fn live(&self) -> i64 {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT id FROM ranges WHERE status != 'ended' ORDER BY id")
            .unwrap();
        let live: Vec<i64> = q
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(live.len(), 1, "{live:?}");
        live[0]
    }

    /// The (range, issue) of each `belt_dispatched`, oldest first.
    fn dispatched(&self) -> Vec<(i64, i64)> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT json_extract(payload_json, '$.range_id'), json_extract(payload_json, '$.issue')
                 FROM events WHERE kind = 'belt_dispatched' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn until_dispatched(&self, belt: &mut Belt, range: i64, issue: i64) {
        let start = Instant::now();
        while !self.dispatched().contains(&(range, issue)) {
            assert!(
                start.elapsed() < WAIT,
                "watchdog: #{issue} was not dispatched in {range}: {:?}",
                self.dispatched()
            );
            self.pass(belt);
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Passes a few times more, so that a dispatch that would come has come.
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

/// Three independent ready Issues of clause G1, and a ledger that reads.
fn three(org: &Org) {
    std::fs::write(org.ledger_path(), LEDGER).unwrap();
    org.issues(&[issue(1, 1), issue(2, 1), issue(3, 1)]);
}

/// With N = 2 and three independent ready Issues, two workers start at once; a third starts when
/// one ends.
#[test]
fn two_lanes_take_two_issues_and_the_third_when_one_ends() {
    let org = Org::new("two");
    three(&org);
    org.capacity("3");
    let v = org.set_lanes("2").unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(v["value"], json!("2"), "{v}");
    org.on();
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let l = org.live();
    assert_eq!(org.at_once(l), 2);
    org.until_dispatched(&mut belt, l, 1);
    org.until_dispatched(&mut belt, l, 2);
    org.settle(&mut belt);
    assert_eq!(
        org.dispatched(),
        vec![(l, 1), (l, 2)],
        "two at once, not three"
    );
    org.set_run(l, 1, "completed");
    org.until_dispatched(&mut belt, l, 3);
    assert_eq!(org.dispatched(), vec![(l, 1), (l, 2), (l, 3)]);
}

/// Unset, the setting is 1: one worker, as today.
#[test]
fn unset_keeps_one_worker() {
    let org = Org::new("unset");
    three(&org);
    org.capacity("3");
    org.on();
    let clones = tempfile::tempdir().unwrap();
    let mut belt = Belt::from_env(clones.path().to_path_buf());
    let l = org.live();
    assert_eq!(org.at_once(l), 1);
    org.until_dispatched(&mut belt, l, 1);
    org.settle(&mut belt);
    assert_eq!(org.dispatched(), vec![(l, 1)]);
    let v = org
        .config(&org.person, "get", LANES, None, Some(&org.slug))
        .unwrap();
    assert_eq!(v["value"], json!("1"), "{v}");
}

/// A later set moves the running lane's count; only the person sets it, a whole number from 1 to
/// `max_concurrent_workers`, and for a project.
#[test]
fn a_later_set_moves_the_running_lane_and_bad_sets_are_refused() {
    let org = Org::new("later");
    three(&org);
    org.capacity("3");
    org.on();
    let l = org.live();
    assert_eq!(org.at_once(l), 1);
    org.set_lanes("3").unwrap();
    org.fill();
    assert_eq!(org.at_once(l), 3);
    org.set_lanes("2").unwrap();
    org.fill();
    assert_eq!(org.at_once(l), 2);

    let before = org.config_sets();
    for bad in ["0", "4", "x", "-1", ""] {
        assert!(org.set_lanes(bad).is_err(), "{bad:?} was taken");
    }
    for key in [&org.secretary, &org.worker, &org.operator] {
        let r = org.config(key, "set", LANES, Some("2"), Some(&org.slug));
        assert!(r.is_err(), "{r:?}");
    }
    let r = org.config(&org.person, "set", LANES, Some("2"), None);
    assert!(r.is_err(), "needs --project: {r:?}");
    assert_eq!(org.config_sets(), before, "nothing refused was written");
    assert_eq!(org.at_once(l), 2);
}
