//! Issue 803: a range's follow-up intake keeps out backlog follow-ups (docs/design/belt.md
//! section 2.1, spec section 5.8; the triage rule of skills/issue).
//!
//! With `follow_ups` `inside`, an Issue created after the approval with a line `Follow-up of #<n>`
//! naming an Issue of the range goes in by itself, unless it is marked `Triage: backlog` or
//! carries the label `backlog`: then the range's read lists it, not admitted, as
//! `follow_up (backlog)`, and its own follow-ups are not taken through it. One marked
//! `Triage: now` still goes in.
//!
//! The harness is that of tests/belt_ahead.rs, cut down and kept inside this file: the daemon
//! runs in this process on `Local` with the test agent, the door is called with the person's and
//! the secretary's keys, and `gh` is a stand-in script (`MAKIBA_GH`) that answers from files in a
//! folder per repository and refuses anything else, so no test reaches the network. The project
//! has a real clone whose `origin` is a local bare repository.

mod common;

use common::local::Local;
use common::makibad;
use makiba::base::Base;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const AGENT: &str = env!("CARGO_BIN_EXE_makiba-fake-agent");
const WAIT: Duration = Duration::from_secs(60);
const HEAD: &str = "Brief head of the range: design first, have it read, then code.";
/// The conversation id the test agent names in every workplace of this project.
const CONVERSATION: &str = "conv-backlog";

const STAND_IN: &str = r#"#!/bin/sh
# gh issue|pr list --repo github.com/<o>/<n> --state <s> ...: the file <what>-<state>.json, else [].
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

/// The folder the test uses (the stand-in and its answers, the repositories, the workplaces) and
/// the environment, set once before the test starts a thread.
fn init() -> PathBuf {
    INIT.call_once(|| {
        makibad::process_knowledge();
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
        let agent = json!([AGENT, "record", "working", "idle", "hang"]).to_string();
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
            std::env::set_var("MAKIBA_FAKE_AGENT", agent);
            std::env::set_var("MAKIBA_VERIFY_TIMEOUT_MS", "3000");
            std::env::set_var("MAKIBA_PARK_AFTER_MS", "300");
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "2");
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "human");
            std::env::set_var("MAKIBA_RANGE_READ_INTERVAL_MS", "500");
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

/// An open Issue as `gh issue list` gives it, created at `created`, with `labels`.
fn issue(number: i64, body: &str, labels: &[&str], created: &str) -> Value {
    let labels: Vec<Value> = labels.iter().map(|l| json!({"name": l})).collect();
    json!({"number": number, "title": format!("Issue {number}"), "body": body,
           "labels": labels, "milestone": null, "createdAt": created, "updatedAt": created,
           "comments": []})
}

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Ends every terminal of the base when the test ends, passed or failed.
struct EndAll(Local);

impl Drop for EndAll {
    fn drop(&mut self) {
        for t in self.0.list().unwrap_or_default() {
            let _ = self.0.end(&t.id);
        }
    }
}

/// One organization with one project `slug` (GitHub `o/<slug>`), its door and its daemon on
/// `Local`.
struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    answers: PathBuf,
    door: Door,
    person: String,
    secretary: String,
    slug: String,
    stop: Arc<AtomicBool>,
    daemon: Option<JoinHandle<Result<(), String>>>,
    _end_all: EndAll,
}

impl Org {
    /// `issues`: the open Issues the stand-in answers.
    fn new(slug: &str, issues: &[Value]) -> Org {
        let home = init();
        let repo = home.join("repos").join(slug);
        let origin = home.join("origins").join(format!("{slug}.git"));
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join(".fake-conversation"), CONVERSATION).unwrap();
        std::fs::write(repo.join(CONVERSATION), "[]").unwrap();
        std::fs::write(repo.join(".gitignore"), "record\n").unwrap();
        git(
            &repo,
            &["add", ".fake-conversation", CONVERSATION, ".gitignore"],
        );
        git(&repo, &["commit", "-q", "-m", "first"]);
        git(&home, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let answers = home.join("answers").join(format!("o_{slug}"));
        std::fs::create_dir_all(&answers).unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(tmp.path()).unwrap().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
            .unwrap();
        let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let local = Local::new();
        let door = Door::new(w, Arc::new(local.clone()), "fake".into());
        let stop = Arc::new(AtomicBool::new(false));
        let daemon = {
            let (dir, flag, local) = (dir.clone(), Arc::clone(&stop), local.clone());
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(local.clone()), flag))
        };
        let org = Org {
            _tmp: tmp,
            db,
            answers,
            _end_all: EndAll(local),
            door,
            person,
            secretary,
            slug: slug.into(),
            stop,
            daemon: Some(daemon),
        };
        org.set_issues(issues);
        org
    }

    fn set_issues(&self, issues: &[Value]) {
        std::fs::write(
            self.answers.join("issue-open.json"),
            Value::Array(issues.to_vec()).to_string(),
        )
        .unwrap();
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

    fn run_status(&self, task: &str) -> Option<String> {
        self.conn()
            .query_row("SELECT status FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .ok()
    }

    /// The payloads of the events of `kind`, oldest first.
    fn events(&self, kind: &str) -> Vec<Value> {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| {
            let p: Option<String> = r.get(0)?;
            Ok(serde_json::from_str(&p.unwrap_or_default()).unwrap_or(Value::Null))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    /// The `belt_dispatched` events of `issue`.
    fn dispatched(&self, issue: i64) -> Vec<Value> {
        self.events("belt_dispatched")
            .into_iter()
            .filter(|p| p["issue"] == json!(issue))
            .collect()
    }

    /// The range `id` on the read surface (the person's `status --json`, through the door).
    fn range(&self, id: i64) -> Value {
        let s = self.call(&self.person, "status", json!({}));
        s["ranges"]
            .as_array()
            .unwrap_or_else(|| panic!("status has no ranges[]: {s}"))
            .iter()
            .find(|r| r["id"] == json!(id))
            .cloned()
            .unwrap_or_else(|| panic!("range {id} not listed: {s}"))
    }

    /// The candidate `issue` of the newest read of range `id`, if it is one.
    fn candidate(&self, id: i64, issue: i64) -> Option<Value> {
        self.range(id)["candidates"]
            .as_array()
            .unwrap_or_else(|| panic!("no candidates[] in range {id}"))
            .iter()
            .find(|c| c["issue"] == json!(issue))
            .cloned()
    }

    fn read_done(&self, id: i64) -> bool {
        self.events("range_read")
            .iter()
            .any(|p| p["range_id"] == json!(id) && p["complete"] == json!(true))
    }

    /// Propose a range of `issues` as the secretary; returns its id.
    fn propose(&self, issues: &[i64], at_once: i64, budget: i64) -> i64 {
        let args = json!({"action": "propose", "project": self.slug, "issues": issues,
                          "at_once": at_once, "budget_tasks": budget, "brief_head": HEAD});
        let r = self.call(&self.secretary, "range", args);
        r["id"]
            .as_i64()
            .unwrap_or_else(|| panic!("no range id: {r}"))
    }

    /// Approve range `id` with the person key, on the read the read surface shows.
    fn approve(&self, id: i64) {
        wait("the read of the draft", || self.read_done(id));
        let range = self.range(id);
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
        self.stop.store(true, Ordering::SeqCst);
        if let Some(d) = self.daemon.take() {
            let _ = d.join();
        }
    }
}

// ---- the definition of done ----------------------------------------------------------------

/// A follow-up marked `Triage: backlog` or labelled `backlog` stays out of an `inside` range and
/// is listed as `follow_up (backlog)`, and its own follow-ups are not taken through it; one
/// marked `Triage: now` goes in.
#[test]
fn a_backlog_follow_up_is_kept_out_of_an_inside_range_and_a_now_one_goes_in() {
    let first = issue(1, "The first task.", &[], "2026-01-01T00:00:00Z");
    let org = Org::new("backlog", std::slice::from_ref(&first));
    let id = org.propose(&[1], 2, 4);
    wait("the read of the draft", || org.read_done(id));
    assert_eq!(org.range(id)["follow_ups"], json!("inside"));
    org.approve(id);
    wait("r1-1 dispatched", || org.run_status("r1-1").is_some());

    let later = "2099-01-01T00:00:00Z";
    org.set_issues(&[
        first,
        issue(3, "Seen in #1.\n\nTriage: now\nFollow-up of #1", &[], later),
        issue(
            4,
            "Seen in #1.\n\nTriage: backlog\nTaken up when: a second user asks.\nFollow-up of #1",
            &["backlog"],
            later,
        ),
        issue(
            5,
            "Seen in #1.\n\nTaken up when: a second user asks.\nFollow-up of #1",
            &["backlog"],
            later,
        ),
        issue(
            6,
            "Seen in #1.\n\ntriage: Backlog\nFollow-up of #1",
            &[],
            later,
        ),
        issue(7, "Seen in #4.\n\nTriage: now\nFollow-up of #4", &[], later),
    ]);
    wait("a read that lists #4, #5 and #6", || {
        [4, 5, 6].iter().all(|n| org.candidate(id, *n).is_some())
    });
    for n in [4, 5, 6] {
        let c = org.candidate(id, n).unwrap();
        assert_eq!(c["admitted"], json!(false), "#{n}: {c}");
        assert_eq!(c["left_out_why"], json!("follow_up (backlog)"), "#{n}: {c}");
    }
    assert!(
        org.candidate(id, 7).is_none(),
        "#7 is taken only through a backlog follow-up: {}",
        org.range(id)
    );
    wait("the follow-up #3 dispatched", || {
        !org.dispatched(3).is_empty()
    });
    let d = org.dispatched(3);
    assert_eq!(d.len(), 1, "{d:?}");
    assert_eq!(d[0]["task_id"], json!(format!("r{id}-3")), "{d:?}");
    for n in [4, 5, 6] {
        assert!(org.dispatched(n).is_empty(), "#{n} dispatched");
    }
}
