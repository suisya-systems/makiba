//! Issue 927: which runs of a range count toward its `budget_tasks` (docs/design/spec.md section
//! 5.8, docs/design/belt.md section 2.1).
//!
//! A run of a follow-up the range takes inside (`follow_ups` `inside`) and a run closed abandoned
//! with no pull request landed do not count: a range with `budget_tasks` N whose runs include
//! both still dispatches N of its own Issues.
//!
//! The harness is that of tests/belt.rs, cut down and kept inside this file: the daemon runs in
//! this process (`daemon::run_until`) on the stand-in base, with the test agent named and not
//! given (`MAKIBA_LAUNCH_AGENT=fake` without `MAKIBA_FAKE_AGENT`): a launch stops at
//! `settings_ready` and holds its slot. The door is called in this process with the person's, the
//! secretary's and the worker's keys. `gh` is a stand-in script (`MAKIBA_GH`) that answers from
//! files in a folder per repository and refuses anything else, so no test reaches the network.
//! The project has a real clone whose `origin` is a local bare repository.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);
const HEAD: &str = "Brief head of the range: design first, then code.";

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

/// An open Issue as `gh issue list` gives it, created at `created`.
fn issue(number: i64, body: &str, created: &str) -> Value {
    json!({"number": number, "title": format!("Issue {number}"), "body": body,
           "labels": [], "milestone": null, "createdAt": created, "updatedAt": created,
           "comments": []})
}

/// `issue` with the one label `label`.
fn labelled(mut issue: Value, label: &str) -> Value {
    issue["labels"] = json!([{"name": label}]);
    issue
}

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// One organization with one project `slug` (GitHub `o/<slug>`), its door and its daemon.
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
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag))
        };
        let org = Org {
            _tmp: tmp,
            db,
            answers,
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

    /// A worker key for the run of `task`, as its launch would issue it.
    fn worker(&self, task: &str) -> String {
        let w = StateWriter::open(&self.db).unwrap();
        let run: i64 = w
            .conn()
            .query_row("SELECT id FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .unwrap();
        issue_key(&w, Role::Worker, &format!("w-{task}"), Some(run), None).unwrap()
    }

    fn run_exists(&self, task: &str) -> bool {
        self.conn()
            .query_row("SELECT 1 FROM runs WHERE task_id = ?1", [task], |_| Ok(()))
            .optional()
            .unwrap()
            .is_some()
    }

    /// The task ids of every run, by id.
    fn tasks(&self) -> Vec<String> {
        let c = self.conn();
        let mut q = c.prepare("SELECT task_id FROM runs ORDER BY id").unwrap();
        q.query_map([], |r| r.get(0))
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
            .optional()
            .unwrap()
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

    /// Propose a range of `issues` and the condition `takes` with `at_once` 1 as the secretary;
    /// returns its id.
    fn propose(&self, issues: &[i64], takes: &str, budget: i64) -> i64 {
        let args = json!({"action": "propose", "project": self.slug, "issues": issues,
                          "takes": takes, "at_once": 1, "budget_tasks": budget,
                          "brief_head": HEAD});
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

    /// The worker of `task` reports done, then the secretary closes it.
    fn finish(&self, task: &str) {
        wait(&format!("{task} prepared"), || {
            self.stage(task).as_deref() == Some("settings_ready")
        });
        let worker = self.worker(task);
        self.call(
            &worker,
            "report",
            json!({"state": "done", "task": task, "text": "Done; ran the tests.",
                   "lessons": "Lessons: none matched"}),
        );
        self.call(&self.secretary, "close", json!({"task_id": task}));
    }

    /// The person closes `task` abandoned (Issue 2045): no done report, no pull request.
    fn abandon(&self, task: &str) {
        wait(&format!("{task} prepared"), || {
            self.stage(task).as_deref() == Some("settings_ready")
        });
        self.call(
            &self.person,
            "close",
            json!({"task_id": task, "abandon": true,
                   "reason": "the behaviour already held"}),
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

/// A range of three Issues with `budget_tasks` 2 and `follow_ups` `inside`: its first task is
/// closed abandoned with no pull request, its second gets a follow-up that the range takes inside
/// and dispatches, and still the range dispatches its third Issue, its second own task that
/// counts. Then the budget is spent: nothing else goes in.
///
/// The range names the first two in `issues` and takes the third by a label (`takes`): an Issue
/// named in `issues` goes in before any other (Issue 754), and a taken one keeps the clause
/// order, so the follow-up, which names a clause, goes in before the third.
#[test]
fn a_follow_up_taken_inside_and_an_abandoned_run_do_not_spend_the_budget() {
    let early = "2026-01-01T00:00:00Z";
    let own = [
        issue(1, "One.", early),
        issue(2, "Two.", early),
        labelled(issue(3, "Three.", early), "third"),
    ];
    let org = Org::new("counted", &own);
    let id = org.propose(&[1, 2], "label:third", 2);
    org.approve(id);
    assert_eq!(org.range(id)["follow_ups"], json!("inside"));
    let task = |n: i64| format!("r{id}-{n}");

    // The first task is closed abandoned, with no pull request: it does not count.
    wait("the first task dispatched", || org.run_exists(&task(1)));
    org.abandon(&task(1));

    // The second, while it runs, gets a follow-up created after the approval; it names a goal
    // clause, so the read puts it before the third Issue, taken by its label.
    wait("the second task dispatched", || org.run_exists(&task(2)));
    let follow = issue(
        9,
        "Seen in #2.\n\nTriage: now\nFollow-up of #2\n\n## Goal clause\n\n- G1 It runs its own development",
        "2099-01-01T00:00:00Z",
    );
    let mut all = own.to_vec();
    all.push(follow);
    org.set_issues(&all);
    wait("a read that admits the follow-up #9", || {
        org.candidate(id, 9)
            .is_some_and(|c| c["admitted"] == json!(true))
    });
    org.finish(&task(2));

    // The follow-up is dispatched although two runs carry the range's id: it does not count.
    wait("the follow-up #9 dispatched", || org.run_exists(&task(9)));
    org.finish(&task(9));

    // The third Issue goes in: the range dispatched its two own Issues that count.
    wait("the third task dispatched", || org.run_exists(&task(3)));
    assert_eq!(
        org.tasks(),
        vec![task(1), task(2), task(9), task(3)],
        "{}",
        org.range(id)
    );
}
