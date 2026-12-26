//! Issue 755: a range candidate that another open run names reads why it is not in, naming that
//! run, instead of `no_slot` (docs/design/belt.md sections 3.4 and 7.1; spec section 12, table
//! "Range field").
//!
//! The read leaves a candidate out with `run <task>` when an open run already names its Issue;
//! the case here is a run that opens, naming the Issue, after the read admitted the candidate.
//! The fill passes such a candidate over (`pick`), and the range's read says so with the run's
//! task id, even when both counts have room.
//!
//! The harness is that of tests/belt_read_why.rs, kept inside this file: the daemon runs in this
//! process (`daemon::run_until`) on the stand-in base, with the test agent named and not given
//! (`MAKIBA_LAUNCH_AGENT=fake` without `MAKIBA_FAKE_AGENT`), so a launch stops at
//! `settings_ready` and holds its slot. `max_concurrent_workers` is 1. The door is called in this
//! process with the person's and the secretary's keys. The GitHub CLI is a stand-in script
//! (`MAKIBA_GH`) that answers from files in a folder per repository and refuses anything else, so
//! no test reaches the network. The project has a real clone.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);
const HEAD: &str = "Brief head of the range: design first, then code; stop and ask before anything outside the issue.";

const STAND_IN: &str = r#"#!/bin/sh
# gh issue|pr list --repo [github.com/]<o>/<n> --state <s> ...: the file <what>-<state>.json, else [].
# gh issue|pr view <n> --repo [github.com/]<o>/<n> ...: the file <what>-<n>.json, else a failure.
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

/// The folder the tests share: the stand-in and its answers, the repositories, the workplaces.
/// Each test uses a project of its own in it.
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
            "answers", "goals", "repos", "origins", "workers", "docs", "share", "config",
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
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "1");
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "human");
            std::env::set_var("MAKIBA_RANGE_READ_INTERVAL_MS", "500");
            std::env::set_var("MAKIBA_LANDING_RETRY_MS", "300");
            std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "1000");
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "200");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args([
            "-c",
            "init.defaultBranch=main",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn issue(number: i64, title: &str, body: &str) -> Value {
    json!({"number": number, "title": title, "body": body, "labels": [], "milestone": null,
           "createdAt": "2026-11-01T00:00:00Z", "updatedAt": "2026-11-01T00:00:00Z",
           "comments": []})
}

/// One organization with one project `slug` (GitHub `o/<slug>`), its door and its daemon.
struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    person: String,
    secretary: String,
    slug: String,
    stop: Arc<AtomicBool>,
    daemon: Option<JoinHandle<Result<(), String>>>,
}

impl Org {
    /// `issues`: the open Issues the stand-in answers.
    fn new(slug: &str, issues: &[Value]) -> Org {
        let home = init();
        let repo = home.join("repos").join(slug);
        let origin = home.join("origins").join(format!("{slug}.git"));
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
        git(&home, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let answers = home.join("answers").join(format!("o_{slug}"));
        std::fs::create_dir_all(&answers).unwrap();
        std::fs::write(
            answers.join("issue-open.json"),
            Value::Array(issues.to_vec()).to_string(),
        )
        .unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(tmp.path()).unwrap().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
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
            slug: slug.into(),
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

    /// Stop the daemon and wait for it to end: nothing reads or dispatches after this.
    fn stop_daemon(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(d) = self.daemon.take() {
            let _ = d.join();
        }
    }

    /// The payloads of the events of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<Value> {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| {
            let p: String = r.get(0)?;
            Ok(serde_json::from_str(&p).unwrap())
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    fn stage(&self, task: &str) -> Option<String> {
        self.conn()
            .query_row(
                "SELECT l.stage FROM run_launch l JOIN runs r ON r.id = l.run_id
                 WHERE r.task_id = ?1 ORDER BY l.id DESC LIMIT 1",
                [task],
                |r| r.get(0),
            )
            .ok()
    }

    fn has_run(&self, task: &str) -> bool {
        self.conn()
            .query_row(
                "SELECT count(*) FROM runs WHERE task_id = ?1",
                [task],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
            > 0
    }

    /// The person's `status --json`, through the door.
    fn status(&self) -> Value {
        self.call(&self.person, "status", json!({}))
    }

    /// The range `id` on the read surface.
    fn range(&self, id: i64) -> Value {
        let s = self.status();
        s["ranges"]
            .as_array()
            .unwrap_or_else(|| panic!("status has no ranges[]: {s}"))
            .iter()
            .find(|r| r["id"] == json!(id))
            .cloned()
            .unwrap_or_else(|| panic!("range {id} not listed: {s}"))
    }

    /// A complete read of range `id` exists.
    fn read_done(&self, id: i64) -> bool {
        self.events("range_read")
            .iter()
            .any(|p| p["range_id"] == json!(id) && p["complete"] == json!(true))
    }

    /// A complete read of range `id` made after its approval.
    fn read_since_approval(&self, id: i64) -> bool {
        let Some(approved) = self
            .conn()
            .query_row(
                "SELECT max(id) FROM events WHERE kind = 'range_approved'
                   AND json_extract(payload_json, '$.range_id') = ?1",
                [id],
                |r| r.get::<_, Option<i64>>(0),
            )
            .unwrap()
        else {
            return false;
        };
        self.events("range_read").iter().any(|p| {
            p["range_id"] == json!(id)
                && p["complete"] == json!(true)
                && p["activation"] == json!(approved)
        })
    }

    /// Propose a range of `issues` as the secretary; returns its id.
    fn propose(&self, issues: &[i64], at_once: i64, budget: i64) -> i64 {
        let r = self.call(
            &self.secretary,
            "range",
            json!({"action": "propose", "project": self.slug, "issues": issues,
                   "at_once": at_once, "budget_tasks": budget, "brief_head": HEAD}),
        );
        r["id"]
            .as_i64()
            .unwrap_or_else(|| panic!("no range id: {r}"))
    }

    /// Approve range `id` with the person key, on its newest complete read (which must exist).
    fn approve_now(&self, id: i64) {
        let range = self.range(id);
        let (read, mode) = (range["read_id"].clone(), range["approves_under"].clone());
        self.call(
            &self.person,
            "range",
            json!({"action": "approve", "id": id, "read": read, "approval_mode": mode}),
        );
    }

    /// Approve range `id` once its draft has been read.
    fn approve(&self, id: i64) {
        wait("the read of the draft", || self.read_done(id));
        self.approve_now(id);
    }
}

impl Drop for Org {
    fn drop(&mut self) {
        self.stop_daemon();
    }
}

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The item of Issue `issue` in the range's list.
fn item(range: &Value, issue: i64) -> Value {
    range["items"]
        .as_array()
        .unwrap_or_else(|| panic!("no items[]: {range}"))
        .iter()
        .find(|i| i["issue"] == json!(issue))
        .cloned()
        .unwrap_or_else(|| panic!("no item #{issue}: {range}"))
}

/// makibad's one slot is taken by a one-off while the range is approved and read, so #61 is
/// admitted and not in. With the daemon stopped, the one-off ends and a run `other`, open but
/// holding no slot, comes to name #61: both counts have room, yet the fill would pass #61 over for
/// `other`, and the read says so.
#[test]
fn a_candidate_another_open_run_names_reads_that_run() {
    let mut org = Org::new("named", &[issue(61, "Sixty-one", "Plain work.")]);
    org.call(
        &org.secretary,
        "dispatch",
        json!({"kind": "code", "project": "named", "task_id": "solo",
               "title": "A one-off", "brief": "Do the one-off."}),
    );
    wait("the one-off prepared", || {
        org.stage("solo").as_deref() == Some("settings_ready")
    });
    let id = org.propose(&[61], 1, 1);
    org.approve(id);
    wait("a read since the approval", || org.read_since_approval(id));
    org.stop_daemon();
    assert!(!org.has_run(&format!("r{id}-61")), "#61 went in");
    {
        let w = StateWriter::open(&org.db).unwrap();
        w.upsert_run(&RunUpsert {
            task_id: "solo",
            project_slug: &org.slug,
            status: Some("completed"),
            ..Default::default()
        })
        .unwrap();
        let refs = [format!("{}#61", org.slug)];
        let refs: Vec<&str> = refs.iter().map(String::as_str).collect();
        w.upsert_run(&RunUpsert {
            task_id: "other",
            project_slug: &org.slug,
            title: Some("Another run on sixty-one"),
            status: Some("suspended"),
            issue_refs: Some(&refs),
            ..Default::default()
        })
        .unwrap();
    }
    let range = org.range(id);
    assert_eq!(range["slots"]["busy"], json!(0), "{range}");
    assert_eq!(range["slots"]["in_range"], json!(0), "{range}");
    assert_eq!(item(&range, 61)["why"], json!("run other"), "{range}");
}
