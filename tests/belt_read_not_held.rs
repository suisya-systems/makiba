//! Issue 1157: a fresh draft is read while another job of the belt hangs.
//!
//! The belt read one range at a time, and its clone checks in the same job, with no bound on the
//! job: a read or a clone check that hung held back every other range's read. Here the GitHub CLI
//! hangs for one call, and a draft proposed meanwhile in another project must still get its
//! complete read within `FRESH_WAIT` (each call's own timeout, 120 s, is well past it):
//!
//! - a hung read of an older draft (its `issue list` never answers);
//! - a hung clone check of an active range (the `pr view` that reads again the merge commit of a
//!   dependency's merge recorded without one, Issue 490).
//!
//! The daemon runs in this process (`daemon::run_until`) on the stand-in base, with the test
//! agent named and not given (`MAKIBA_LAUNCH_AGENT=fake` without `MAKIBA_FAKE_AGENT`). The door is
//! called in this process with the person's and the secretary's keys. The GitHub CLI is a
//! stand-in script (`MAKIBA_GH`) that answers from files in a folder per repository and refuses
//! anything else, so no test reaches the network. When the repository's folder holds a file
//! `hang` whose text is the call (`issue list`, `pr view`), that call writes `called` there and
//! waits while `hang` exists.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long a setup step may take.
const WAIT: Duration = Duration::from_secs(60);
/// How long the fresh draft's read may take while the other job hangs.
const FRESH_WAIT: Duration = Duration::from_secs(30);
const HEAD: &str = "Brief head of the range: design first, then code; stop and ask before anything outside the issue.";

const STAND_IN: &str = r##"#!/bin/sh
# gh issue|pr list --repo [github.com/]<o>/<n> --state <s> ...: the file <what>-<state>.json, else [].
# gh issue|pr view <n> --repo [github.com/]<o>/<n> ...: the file <what>-<n>.json, else a failure.
# A file `hang` in the repository's folder whose text is the call: write `called`, wait while
# `hang` exists.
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
case "$repo" in */*) ;; *) echo "unexpected repo: $repo" >&2; exit 2 ;; esac
r=${repo#github.com/}
dir="$FAKE_GH_DIR/${r%%/*}_${r#*/}"
mkdir -p "$dir"
if [ -e "$dir/hang" ] && [ "$(cat "$dir/hang")" = "$what" ]; then
  : > "$dir/called"
  while [ -e "$dir/hang" ]; do sleep 0.1; done
fi
if [ -n "$num" ]; then
  f="$dir/${what%% *}-$num.json"
  if [ -e "$f" ]; then cat "$f"; else echo "not found" >&2; exit 1; fi
  exit 0
fi
f="$dir/${what%% *}-$state.json"
if [ -e "$f" ]; then cat "$f"; else echo '[]'; fi
"##;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The folder the tests share: the stand-in and its answers. Each test uses projects of its own.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(
            &script,
            common::issue_authors::answers(STAND_IN, common::issue_authors::Known::PerRepository),
        );
        for d in [
            "answers", "goals", "repos", "workers", "docs", "share", "config",
        ] {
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
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
            std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
            std::env::remove_var("MAKIBA_FAKE_AGENT");
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "3");
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "human");
            std::env::set_var("MAKIBA_RANGE_READ_INTERVAL_MS", "500");
            std::env::set_var("MAKIBA_LANDING_RETRY_MS", "300");
            std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "1000");
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "200");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

fn issue(number: i64, title: &str, body: &str) -> Value {
    json!({"number": number, "title": title, "body": body, "labels": [], "milestone": null,
           "createdAt": "2026-11-01T00:00:00Z", "updatedAt": "2026-11-01T00:00:00Z",
           "comments": []})
}

/// The stand-in's folder of the repository `o/<slug>`.
fn answers(slug: &str) -> PathBuf {
    init().join("answers").join(format!("o_{slug}"))
}

/// One organization with the projects `slugs` (GitHub `o/<slug>`), its door and its daemon.
struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    person: String,
    secretary: String,
    slugs: Vec<String>,
    stop: Arc<AtomicBool>,
    daemon: Option<JoinHandle<Result<(), String>>>,
}

impl Org {
    /// `projects`: each slug with the open Issues the stand-in answers for it. `before` runs on
    /// the state before the daemon starts.
    fn new(projects: &[(&str, &[Value])], before: impl FnOnce(&StateWriter)) -> Org {
        init();
        let tmp = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(tmp.path()).unwrap().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        for (slug, issues) in projects {
            let a = answers(slug);
            std::fs::create_dir_all(&a).unwrap();
            std::fs::write(
                a.join("issue-open.json"),
                Value::from(issues.to_vec()).to_string(),
            )
            .unwrap();
            w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
                .unwrap();
        }
        before(&w);
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
        let stop = Arc::new(AtomicBool::new(false));
        let daemon = {
            let (dir, flag) = (dir.clone(), Arc::clone(&stop));
            Some(std::thread::spawn(move || {
                makibad::run_until(&dir, &|| Box::new(Stub::new()), flag)
            }))
        };
        Org {
            _tmp: tmp,
            db,
            door,
            person,
            secretary,
            slugs: projects.iter().map(|(s, _)| s.to_string()).collect(),
            stop,
            daemon,
        }
    }

    fn handle(&self, key: &str, verb: &str, args: Value) -> Response {
        self.door.handle(Some(key), verb, args, None, true)
    }

    fn call(&self, key: &str, verb: &str, args: Value) -> Value {
        self.handle(key, verb, args.clone())
            .unwrap_or_else(|e| panic!("{verb} {args} refused: {e:?}"))
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    /// The `range_read` payloads of range `id`, oldest first.
    fn reads(&self, id: i64) -> Vec<Value> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT payload_json FROM events WHERE kind = 'range_read'
                   AND json_extract(payload_json, '$.range_id') = ?1 ORDER BY id",
            )
            .unwrap();
        q.query_map([id], |r| {
            let p: String = r.get(0)?;
            Ok(serde_json::from_str(&p).unwrap())
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    fn read_done(&self, id: i64) -> bool {
        self.reads(id).iter().any(|p| p["complete"] == json!(true))
    }

    /// Propose a range of `issues` in project `slug` as the secretary; returns its id.
    fn propose(&self, slug: &str, issues: &[i64]) -> i64 {
        let r = self.call(
            &self.secretary,
            "range",
            json!({"action": "propose", "project": slug, "issues": issues,
                   "at_once": 1, "budget_tasks": 1, "brief_head": HEAD}),
        );
        r["id"]
            .as_i64()
            .unwrap_or_else(|| panic!("no range id: {r}"))
    }

    /// Approve range `id` with the person key, on its newest complete read.
    fn approve_now(&self, id: i64) {
        let s = self.call(&self.person, "status", json!({}));
        let range = s["ranges"]
            .as_array()
            .unwrap_or_else(|| panic!("status has no ranges[]: {s}"))
            .iter()
            .find(|r| r["id"] == json!(id))
            .cloned()
            .unwrap_or_else(|| panic!("range {id} not listed: {s}"));
        let (read, mode) = (range["read_id"].clone(), range["approves_under"].clone());
        self.call(
            &self.person,
            "range",
            json!({"action": "approve", "id": id, "read": read, "approval_mode": mode}),
        );
    }
}

impl Drop for Org {
    fn drop(&mut self) {
        // The hung call ends first, so that nothing waits on it while the daemon stops.
        for slug in &self.slugs {
            let _ = std::fs::remove_file(answers(slug).join("hang"));
        }
        self.stop.store(true, Ordering::SeqCst);
        if let Some(d) = self.daemon.take() {
            let _ = d.join();
        }
    }
}

fn wait(what: &str, limit: Duration, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + limit;
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The call `what` of the repository `o/<slug>` hangs from now on.
fn hang(slug: &str, what: &str) {
    std::fs::write(answers(slug).join("hang"), what).unwrap();
}

fn called(slug: &str) -> bool {
    answers(slug).join("called").exists()
}

/// An older draft's read hangs on its first call: a draft proposed in another project meanwhile
/// is read all the same, while the older one still has no read.
#[test]
fn a_hung_read_of_another_range_does_not_hold_back_a_fresh_draft() {
    let org = Org::new(
        &[
            ("hung-read", &[issue(1, "One", "Plain work.")]),
            ("fresh-read", &[issue(2, "Two", "Plain work.")]),
        ],
        |_| {},
    );
    hang("hung-read", "issue list");
    let slow = org.propose("hung-read", &[1]);
    wait("the older draft's read to hang", WAIT, || {
        called("hung-read")
    });

    let fresh = org.propose("fresh-read", &[2]);
    wait(
        "the fresh draft's read while the other read hangs",
        FRESH_WAIT,
        || org.read_done(fresh),
    );
    assert!(
        org.reads(slow).is_empty(),
        "the hung read was recorded: {:?}",
        org.reads(slow)
    );
}

/// A clone check of an active range hangs (the merge commit of its held candidate's dependency,
/// recorded without one, is read again with `gh pr view`): a draft proposed in another project
/// meanwhile is read all the same.
#[test]
fn a_hung_clone_check_does_not_hold_back_a_fresh_draft() {
    let org = Org::new(
        &[
            (
                "hung-clone",
                &[issue(6, "Six", "Depends on #5\n\nWork on top of five.")],
            ),
            ("fresh-clone", &[issue(7, "Seven", "Plain work.")]),
        ],
        |w| {
            // A completed run of the project that names #5, whose pull request merged with no
            // merge commit recorded: the held candidate #6's clone check reads it again.
            let c = w.conn();
            c.execute(
                "INSERT INTO runs (task_id, project_id, pattern, title, status, issue_refs)
                 SELECT 'dep-5', id, 'B', 'dep-5', 'completed', '[\"hung-clone#5\"]'
                 FROM projects WHERE slug = 'hung-clone'",
                [],
            )
            .unwrap();
            for (kind, payload) in [
                (
                    "pr_opened",
                    json!({"task_id": "dep-5", "repo": "o/hung-clone", "pr": 9}),
                ),
                (
                    "pr_merged",
                    json!({"task_id": "dep-5", "repo": "o/hung-clone", "pr": 9}),
                ),
            ] {
                c.execute(
                    "INSERT INTO events (actor, kind, run_id, payload_json)
                     SELECT 'test', ?1, id, ?2 FROM runs WHERE task_id = 'dep-5'",
                    rusqlite::params![kind, payload.to_string()],
                )
                .unwrap();
            }
        },
    );
    std::fs::write(
        answers("hung-clone").join("issue-5.json"),
        json!({"number": 5, "title": "Five", "state": "CLOSED", "body": ""}).to_string(),
    )
    .unwrap();
    hang("hung-clone", "pr view");
    let active = org.propose("hung-clone", &[6]);
    wait("the draft's read", WAIT, || org.read_done(active));
    org.approve_now(active);
    wait("the clone check to hang", WAIT, || called("hung-clone"));

    let fresh = org.propose("fresh-clone", &[7]);
    wait(
        "the fresh draft's read while the clone check hangs",
        FRESH_WAIT,
        || org.read_done(fresh),
    );
}
