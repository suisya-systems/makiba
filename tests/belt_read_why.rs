//! Issue 613: a range's read says which bound keeps an admitted candidate out, and the order a
//! free slot follows is the one the person named (docs/design/belt.md sections 3.4 and 7.1; spec
//! section 12, table "Range field").
//!
//! - With makibad's one slot taken by a run with no range, an admitted candidate whose range has
//!   room reads `max_concurrent_workers`, and `ranges[].slots` shows the counts it compared.
//! - A ready candidate whose dependency is merged, but whose merge the project's clone does not
//!   hold, reads `waits_landing #<n>`.
//! - Right after the approval, before any read made since, a candidate reads
//!   `not read since approval`.
//! - Of two ready candidates of the same goal clause, the one named first in the range's `issues`
//!   goes in first, and the other reads `at_once`; the approval's `candidates` lists them in
//!   that order.
//!
//! The harness is that of tests/belt_read.rs, kept inside this file: the daemon runs in this
//! process (`daemon::run_until`) on the stand-in base, with the test agent named and not given
//! (`MAKIBA_LAUNCH_AGENT=fake` without `MAKIBA_FAKE_AGENT`), so a launch stops at
//! `settings_ready` and holds its slot. `max_concurrent_workers` is 1. The door is called in this
//! process with the person's and the secretary's keys. The GitHub CLI is a stand-in script
//! (`MAKIBA_GH`) that answers from files in a folder per repository and refuses anything else, so
//! no test reaches the network. Each test has a project of its own, with a real clone.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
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
    answers: PathBuf,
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
            answers,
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

    /// The stand-in's answer to `gh <what> view <n>`.
    fn answer_view(&self, what: &str, n: i64, v: Value) {
        std::fs::write(self.answers.join(format!("{what}-{n}.json")), v.to_string()).unwrap();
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

/// makibad's one slot is taken by a run with no range: the range has room under its `at_once`, so
/// the candidate reads `max_concurrent_workers`, and `slots` shows both counts it compared.
///
/// The Issue asks for `at_once` 2 under `max_concurrent_workers` 1; `propose` refuses an
/// `at_once` above `max_concurrent_workers`, so the range here has `at_once` 1 with its slot free.
#[test]
fn a_candidate_kept_out_by_makibads_count_reads_max_concurrent_workers() {
    let org = Org::new("mcw", &[issue(61, "Sixty-one", "Plain work.")]);
    org.call(
        &org.secretary,
        "dispatch",
        json!({"kind": "code", "project": "mcw", "task_id": "solo",
               "title": "A one-off", "brief": "Do the one-off."}),
    );
    wait("the one-off prepared", || {
        org.stage("solo").as_deref() == Some("settings_ready")
    });
    let id = org.propose(&[61], 1, 1);
    org.approve(id);
    wait("a read since the approval", || org.read_since_approval(id));
    let range = org.range(id);
    assert!(!org.has_run(&format!("r{id}-61")), "#61 went in: {range}");
    assert_eq!(
        item(&range, 61)["why"],
        json!("max_concurrent_workers"),
        "{range}"
    );
    assert_eq!(
        range["slots"],
        json!({"in_range": 0, "at_once": 1, "busy": 1, "max_concurrent_workers": 1}),
        "{range}"
    );
}

/// A ready candidate whose dependency's merge is recorded but not yet in the project's clone is
/// held for that landing, and reads `waits_landing #<n>`.
#[test]
fn a_candidate_held_for_its_dependencys_landing_reads_waits_landing() {
    let org = Org::new(
        "landing",
        &[issue(72, "Seventy-two", "Builds on #71.\n\nDepends on #71")],
    );
    org.answer_view(
        "issue",
        71,
        json!({"number": 71, "title": "Seventy-one", "state": "CLOSED"}),
    );
    // The run that did #71, with no range: its pull request merged with a commit the clone's
    // origin never holds.
    {
        let w = StateWriter::open(&org.db).unwrap();
        let refs = [format!("{}#71", org.slug)];
        let refs: Vec<&str> = refs.iter().map(String::as_str).collect();
        w.upsert_run(&RunUpsert {
            task_id: "dep71",
            project_slug: &org.slug,
            title: Some("Seventy-one"),
            status: Some("completed"),
            issue_refs: Some(&refs),
            ..Default::default()
        })
        .unwrap();
        let repo = format!("o/{}", org.slug);
        for (kind, payload) in [
            (
                "pr_opened",
                json!({"repo": repo, "pr": 9, "head_oid": "a".repeat(40), "task_id": "dep71"}),
            ),
            (
                "pr_merged",
                json!({"repo": repo, "pr": 9, "merge_commit": "f".repeat(40),
                       "title": "Seventy-one", "task_id": "dep71"}),
            ),
        ] {
            w.append_event(&NewEvent {
                kind,
                actor: Some("makibad"),
                payload: Some(&payload),
                run_task_id: Some("dep71"),
                ..Default::default()
            })
            .unwrap();
        }
    }
    let id = org.propose(&[72], 1, 1);
    org.approve(id);
    wait("a read since the approval", || org.read_since_approval(id));
    let range = org.range(id);
    let c = range["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["issue"] == json!(72))
        .cloned()
        .unwrap_or_else(|| panic!("#72 not a candidate: {range}"));
    assert_eq!(c["admitted"], json!(true), "{range}");
    assert!(!org.has_run(&format!("r{id}-72")), "#72 went in: {range}");
    assert_eq!(
        item(&range, 72)["why"],
        json!("waits_landing #71"),
        "{range}"
    );
}

/// Right after the approval, before makibad has read the range again, a candidate reads
/// `not read since approval`.
#[test]
fn a_candidate_right_after_the_approval_reads_not_read_since_approval() {
    let mut org = Org::new("unread", &[issue(91, "Ninety-one", "Plain work.")]);
    let id = org.propose(&[91], 1, 1);
    wait("the read of the draft", || org.read_done(id));
    org.stop_daemon();
    org.approve_now(id);
    let range = org.range(id);
    assert_eq!(range["status"], json!("active"), "{range}");
    assert_eq!(
        item(&range, 91)["why"],
        json!("not read since approval"),
        "{range}"
    );
}

/// Two ready candidates of the same clause: the one the range's `issues` names first goes in
/// first, whatever its number, and the approval lists the candidates in that order.
#[test]
fn the_issue_named_first_goes_in_first() {
    let org = Org::new(
        "order",
        &[
            issue(81, "Eighty-one", "Plain work."),
            issue(82, "Eighty-two", "Plain work."),
        ],
    );
    let id = org.propose(&[82, 81], 1, 2);
    wait("the read of the draft", || org.read_done(id));
    let order: Vec<Value> = org.range(id)["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["issue"].clone())
        .collect();
    assert_eq!(order, vec![json!(82), json!(81)]);
    org.approve_now(id);
    let (first, second) = (format!("r{id}-82"), format!("r{id}-81"));
    wait("a task of the range dispatched", || {
        org.has_run(&first) || org.has_run(&second)
    });
    wait("a read since the approval", || org.read_since_approval(id));
    let range = org.range(id);
    assert!(org.has_run(&first), "#82 did not go in first: {range}");
    assert!(!org.has_run(&second), "#81 went in first: {range}");
    assert_eq!(item(&range, 81)["why"], json!("at_once"), "{range}");
}
