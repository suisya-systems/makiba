//! Issue 542: a design-only wait follows a re-cut made after the pull request exists
//! (docs/design/task-cut.md section 5.4, docs/design/spec.md section 5.8).
//!
//! A design-only run waits for #1. #1 is split after its pull request exists: its definition of
//! done keeps a first slice and a follow-up (`Follow-up of #1`) carries the rest, and the waiting
//! Issue's dependency line is rewritten to name the follow-up. The landing of #1's first slice
//! does not wake the run: before a wait settles as landed, the waiting Issue's current dependency
//! lines are read, and every Issue they name that descends from an Issue the run waits for by a
//! chain of `Follow-up of` lines, open or closed, is waited for too, until it lands as any task
//! waited for lands (a completed run, its pull request merged, the merge in the project's clone).
//! An Issue closed on GitHub is not by that alone a landing.
//!
//! - `a_follow_up_named_after_a_re_cut_is_waited_for_until_it_is_in_the_clone`: #1 split into
//!   #1 and #3, #2 rewritten to `Depends on #3` after #1's task closed and before its landing,
//!   with no read in between. #1's landing does not wake the run; #3 closed and merged but not in
//!   the clone does not; #3 in the clone does.
//! - `two_splits_between_two_reads_are_followed_to_the_last_slice`: #1 split into #3, and #3 into
//!   #4, seen by one read, #2 rewritten to `Depends on #4`. The landings of #1 and #3 do not wake
//!   the run; the landing of #4 does.
//! - `a_chain_through_a_closed_follow_up_is_followed`: #3 (`Follow-up of #1`) has landed and is
//!   closed when #4 (`Follow-up of #3`) is filed and #2 rewritten to `Depends on #4`: the chain
//!   #4, #3, #1 is read through the closed #3.
//!
//! The harness is that of tests/belt_ahead_lands_elsewhere.rs: the daemon runs in this process on
//! `Local` with the test agent, the door is called with the person's, the secretary's and a
//! worker's keys, and `gh` is a stand-in script (`MAKIBA_GH`, made through `common::exe`) that
//! answers from files in a folder per repository, so no test reaches the network. Each test has a
//! project of its own with a real clone whose `origin` is a local bare repository. The range read
//! interval is an hour, so a range is read only on what triggers a read (a proposal, an approval,
//! a run of the range closed or its pull request opened, a landing): each step waits for the read
//! it needs by its record (`range_read` with `through` at or after the event that triggered it),
//! never for a time.

mod common;

use common::local::Local;
use common::makibad;
use makiba::base::{Base, Terminal};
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
/// The conversation id the test agent names in every workplace of these projects.
const CONVERSATION: &str = "conv-recut";

const STAND_IN: &str = r#"#!/bin/sh
# gh issue|pr list --repo github.com/<o>/<n> --state <s> ...: the file <what>-<state>.json, else [].
# gh issue|pr view <n> --repo [github.com/]<o>/<n> ...: the file <what>-<n>.json, else a failure.
# Every call is logged whole, one line, in the repository's folder (calls).
all="$*"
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
echo "$all" >> "$dir/calls"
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

/// The folder the tests share (the stand-in and its answers, the repositories, the workplaces)
/// and the environment, set once before any test starts a thread.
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
            "answers", "goals", "repos", "origins", "workers", "docs", "share", "config", "scratch",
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
            std::env::set_var("MAKIBA_MAX_CONCURRENT_WORKERS", "3");
            std::env::set_var("MAKIBA_MERGE_APPROVAL_MODE", "human");
            std::env::set_var("MAKIBA_RANGE_READ_INTERVAL_MS", "3600000");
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

/// An open Issue as `gh issue list` gives it, created at `created`.
fn issue(number: i64, title: &str, body: &str, created: &str) -> Value {
    json!({"number": number, "title": title, "body": body, "labels": [], "milestone": null,
           "createdAt": created, "updatedAt": created, "comments": []})
}

const LONG_AGO: &str = "2026-01-01T00:00:00Z";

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
    repo: PathBuf,
    origin: PathBuf,
    home: PathBuf,
    local: Local,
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
        // A clone with a GitHub name (`projects.origin_url`) and a local bare origin for git. Its
        // main carries what the test agent needs in a workplace: its conversation id, the steps
        // file a resume runs, and an ignore rule for its record file.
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
            repo,
            origin,
            home,
            _end_all: EndAll(local.clone()),
            local,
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

    fn run_status(&self, task: &str) -> Option<String> {
        self.conn()
            .query_row("SELECT status FROM runs WHERE task_id = ?1", [task], |r| {
                r.get(0)
            })
            .ok()
    }

    /// The payloads of the events of `kind`, oldest first, with their actor.
    fn events(&self, kind: &str) -> Vec<(Option<String>, Value)> {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT actor, payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| {
            let p: Option<String> = r.get(1)?;
            Ok((
                r.get(0)?,
                serde_json::from_str(&p.unwrap_or_default()).unwrap_or(Value::Null),
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    /// The payloads of the events of `kind` whose `task_id` is `task`.
    fn events_of(&self, kind: &str, task: &str) -> Vec<Value> {
        self.events(kind)
            .into_iter()
            .map(|(_, p)| p)
            .filter(|p| p["task_id"] == json!(task))
            .collect()
    }

    /// The `belt_dispatched` events of `issue`, with their actor.
    fn dispatched(&self, issue: i64) -> Vec<(Option<String>, Value)> {
        self.events("belt_dispatched")
            .into_iter()
            .filter(|(_, p)| p["issue"] == json!(issue))
            .collect()
    }

    /// (stage, conversation_id, brief) of every launch of `task`, oldest first.
    fn launches(&self, task: &str) -> Vec<(String, Option<String>, String)> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT l.stage, l.conversation_id, l.brief FROM run_launch l
                 JOIN runs r ON r.id = l.run_id WHERE r.task_id = ?1 ORDER BY l.id",
            )
            .unwrap();
        q.query_map([task], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// The live terminals carrying `task` as `makiba.task_id`.
    fn terminals(&self, task: &str) -> Vec<Terminal> {
        self.local
            .list()
            .unwrap()
            .into_iter()
            .filter(|t| t.alive && t.tags.get("makiba.task_id").map(String::as_str) == Some(task))
            .collect()
    }

    /// `task` is at work, its newest launch verified, and its terminal has said `idle`.
    fn at_work_and_idle(&self, task: &str) {
        wait(&format!("{task} at work and idle"), || {
            self.run_status(task).as_deref() == Some("in_use")
                && self
                    .launches(task)
                    .last()
                    .is_some_and(|l| l.0 == "verified")
                && self
                    .conn()
                    .query_row(
                        "SELECT count(*) FROM events WHERE kind = 'terminal_status'
                           AND json_extract(payload_json, '$.state') = 'idle'
                           AND run_id = (SELECT id FROM runs WHERE task_id = ?1)",
                        [task],
                        |r| r.get::<_, i64>(0),
                    )
                    .unwrap_or(0)
                    >= 1
        });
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

    /// The row of `task` in `status`'s `runs[]`.
    fn run_row(&self, task: &str) -> Value {
        let s = self.status();
        s["runs"]
            .as_array()
            .unwrap_or_else(|| panic!("status has no runs[]: {s}"))
            .iter()
            .find(|r| r["task_id"] == json!(task))
            .cloned()
            .unwrap_or_else(|| panic!("run {task} not listed: {s}"))
    }

    fn read_done(&self, id: i64) -> bool {
        self.events("range_read")
            .iter()
            .any(|(_, p)| p["range_id"] == json!(id) && p["complete"] == json!(true))
    }

    /// Propose a range of `issues` as the secretary, with `more` arguments; returns its id.
    fn propose(&self, issues: &[i64], at_once: i64, budget: i64, more: Value) -> i64 {
        let mut args = json!({"action": "propose", "project": self.slug, "issues": issues,
                              "at_once": at_once, "budget_tasks": budget, "brief_head": HEAD});
        if let (Value::Object(a), Value::Object(m)) = (&mut args, more) {
            a.extend(m);
        }
        let r = self.call(&self.secretary, "range", args);
        r["id"]
            .as_i64()
            .unwrap_or_else(|| panic!("no range id: {r}"))
    }

    /// Approve range `id` with the person key, on the read the read surface shows.
    fn approve(&self, id: i64) {
        wait("the read of the draft", || self.read_done(id));
        let range = self.range(id);
        // The mode the read surface shows is the one the approval binds (Issue 326).
        let (read, mode) = (range["read_id"].clone(), range["approves_under"].clone());
        self.call(
            &self.person,
            "range",
            json!({"action": "approve", "id": id, "read": read, "approval_mode": mode}),
        );
    }

    /// A commit on main of a fresh clone of the bare origin, not pushed: the clone and its id.
    fn commit_off_origin(&self, what: &str) -> (PathBuf, String) {
        let n = std::fs::read_dir(self.home.join("scratch"))
            .unwrap()
            .count();
        let work = self
            .home
            .join("scratch")
            .join(format!("{}-land-{n}", self.slug));
        git(
            &self.home,
            &[
                "clone",
                "-q",
                &self.origin.to_string_lossy(),
                &work.to_string_lossy(),
            ],
        );
        std::fs::write(work.join("landed.txt"), what).unwrap();
        git(&work, &["add", "landed.txt"]);
        git(&work, &["commit", "-q", "-m", what]);
        let id = git(&work, &["rev-parse", "HEAD"]);
        (work, id)
    }

    /// A commit pushed to main at the bare origin, as a merge on GitHub would land it; its id.
    fn land_on_origin(&self, what: &str) -> String {
        let (work, id) = self.commit_off_origin(what);
        git(&work, &["push", "-q", "origin", "main"]);
        id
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

/// The id of the newest event of `kind` on the run of `task`.
fn event_id(org: &Org, kind: &str, task: &str) -> Option<i64> {
    org.conn()
        .query_row(
            "SELECT max(e.id) FROM events e JOIN runs r ON r.id = e.run_id
             WHERE e.kind = ?1 AND r.task_id = ?2",
            [kind, task],
            |r| r.get(0),
        )
        .unwrap()
}

/// Wait for the event of `kind` on the run of `task`; its id.
fn wait_event(org: &Org, kind: &str, task: &str) -> i64 {
    wait(&format!("{kind} of {task}"), || {
        event_id(org, kind, task).is_some()
    });
    event_id(org, kind, task).unwrap()
}

/// Wait for a complete read of range `id` started at or after the event `after`.
fn read_after(org: &Org, id: i64, after: i64) {
    wait(
        &format!("a read of range {id} through event {after}"),
        || {
            org.events("range_read").iter().any(|(_, p)| {
                p["range_id"] == json!(id)
                    && p["complete"] == json!(true)
                    && p["through"].as_i64().is_some_and(|t| t >= after)
            })
        },
    );
}

/// `task` has not been woken from its design-only wait, nor told it is over.
fn still_waiting(org: &Org, task: &str, when: &str) {
    let settled = org.events_of("ahead_settled", task);
    assert!(settled.is_empty(), "{when}: the wait settled: {settled:?}");
    let unparked = org.events_of("run_unparked", task);
    assert!(
        unparked.is_empty(),
        "{when}: {task} was woken: {unparked:?}"
    );
    assert_eq!(
        org.run_status(task).as_deref(),
        Some("parked"),
        "{when}: {task} is not parked"
    );
}

/// The range of #1 and #2 (#2 `Depends on #1`, design ahead, follow-ups inside) and `more`
/// listed Issues: #1's task has its pull request 11, #2's is dispatched for its design only,
/// reports its design and is parked. The range id.
fn waiting_range(org: &Org, listed: &[i64]) -> i64 {
    let id = org.propose(listed, 3, 9, json!({"design_ahead": true}));
    org.approve(id);
    let task1 = format!("r{id}-1");
    let task2 = format!("r{id}-2");
    wait("r-1 dispatched", || org.run_status(&task1).is_some());
    org.call(
        &org.secretary,
        "pr",
        json!({"state": "opened", "repo": format!("o/{}", org.slug), "pr": 11,
               "head": "a".repeat(40), "task": task1}),
    );
    wait("the design-only dispatch of #2", || {
        !org.dispatched(2).is_empty()
    });
    let d = org.dispatched(2);
    assert_eq!(d[0].1["design_only"], json!(true), "{d:?}");
    assert_eq!(d[0].1["waits_for"], json!([1]), "{d:?}");
    org.at_work_and_idle(&task2);
    let worker2 = org.worker(&task2);
    org.call(
        &worker2,
        "report",
        json!({"state": "blocked", "task": task2,
               "text": "The design: build on the base's new type; no code yet."}),
    );
    wait("r-2 parked", || {
        org.run_status(&task2).as_deref() == Some("parked")
    });
    id
}

/// The task of range `id` for an Issue, reported done and closed `completed` (its pull request
/// `pr` opened first unless `opened`); the id of its `run_closed`.
fn done_and_closed(org: &Org, id: i64, task: &str, pr: i64, opened: bool) -> i64 {
    if !opened {
        org.at_work_and_idle(task);
        org.call(
            &org.secretary,
            "pr",
            json!({"state": "opened", "repo": format!("o/{}", org.slug), "pr": pr,
                   "head": "b".repeat(40), "task": task}),
        );
    }
    let worker = org.worker(task);
    org.call(
        &worker,
        "report",
        json!({"state": "done", "task": task, "text": "Done; ran the tests.",
               "lessons": "Lessons: none matched"}),
    );
    org.call(&org.secretary, "close", json!({"task_id": task}));
    assert_eq!(org.run_status(task).as_deref(), Some("completed"));
    let closed = event_id(org, "run_closed", task).unwrap();
    read_after(org, id, closed);
    closed
}

/// Pull request `pr` read merged at GitHub with `merge`, and Issue `issue` closed with `body`.
fn merged_at_github(org: &Org, pr: i64, merge: &str, issue: i64, body: &str) {
    std::fs::write(
        org.answers.join(format!("pr-{pr}.json")),
        json!({"number": pr, "state": "MERGED", "mergedAt": "2026-11-25T00:00:00Z",
               "title": "A slice", "mergeCommit": {"oid": merge}})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        org.answers.join(format!("issue-{issue}.json")),
        json!({"number": issue, "title": "A slice", "state": "CLOSED", "body": body}).to_string(),
    )
    .unwrap();
}

const FIRST: &str = "The part the second builds on.";
const SECOND: &str = "Builds on the base.\n\nDepends on #1";
const AFTER: &str = "2099-01-01T00:00:00Z";

// ---- the definition of done ----------------------------------------------------------------

/// #1 is split into #1 and #3 after #1's task closed, #2 rewritten to `Depends on #3`, with no
/// read between the re-cut and #1's landing: the landing of #1 does not wake #2's run, #3 closed
/// and merged but not in the clone does not, #3 in the clone does.
#[test]
fn a_follow_up_named_after_a_re_cut_is_waited_for_until_it_is_in_the_clone() {
    let first = issue(1, "The base", FIRST, LONG_AGO);
    let second = issue(2, "On top", SECOND, LONG_AGO);
    let org = Org::new("recut", &[first.clone(), second]);
    let id = waiting_range(&org, &[1, 2]);
    let (task1, task2, task3) = (format!("r{id}-1"), format!("r{id}-2"), format!("r{id}-3"));

    // 1. #1's task reports done and is closed, its pull request not merged yet.
    done_and_closed(&org, id, &task1, 11, true);

    // 2. The re-cut, after the pull request exists: #3 carries the rest of #1, and #2 now
    //    depends on #3. Nothing triggers a read.
    let rewritten = issue(
        2,
        "On top",
        "Builds on the rest.\n\nDepends on #3",
        LONG_AGO,
    );
    let third_body = "The rest of the base.\n\nFollow-up of #1";
    let third = issue(3, "The rest of the base", third_body, AFTER);
    org.set_issues(&[first, rewritten.clone(), third.clone()]);

    // 3. #1's first slice lands: merged at GitHub, Issue 1 closed, the merge in the origin.
    let merge1 = org.land_on_origin("the first slice of #1");
    merged_at_github(&org, 11, &merge1, 1, FIRST);
    org.set_issues(&[rewritten.clone(), third.clone()]);
    let landed1 = wait_event(&org, "landed_in_clone", &task1);
    still_waiting(&org, &task2, "#1 landed");
    read_after(&org, id, landed1);
    still_waiting(&org, &task2, "#1 landed, read again");
    let row = org.run_row(&task2);
    assert_eq!(row["waiting"]["for"], json!("landing"), "{row}");
    assert_eq!(row["waiting"]["issues"], json!([1, 3]), "{row}");

    // 4. #3 goes in, its pull request merges at GitHub and Issue 3 is closed, but the merge is
    //    not in the clone yet.
    wait("#3 dispatched", || !org.dispatched(3).is_empty());
    org.at_work_and_idle(&task3);
    org.call(
        &org.secretary,
        "pr",
        json!({"state": "opened", "repo": "o/recut", "pr": 13, "head": "c".repeat(40),
               "task": task3}),
    );
    let (work, merge3) = org.commit_off_origin("the rest of #1");
    merged_at_github(&org, 13, &merge3, 3, third_body);
    wait_event(&org, "pr_merged", &task3);
    org.set_issues(&[rewritten]);
    done_and_closed(&org, id, &task3, 13, true);
    still_waiting(&org, &task2, "#3 closed and merged, not in the clone");

    // 5. #3's merge reaches the origin: #2's run is woken with both landings.
    git(&work, &["push", "-q", "origin", "main"]);
    wait("r-2 unparked", || {
        !org.events_of("run_unparked", &task2).is_empty()
    });
    let unparked = org.events_of("run_unparked", &task2);
    assert_eq!(unparked.len(), 1, "{unparked:?}");
    assert_eq!(unparked[0]["reason"], json!("landed"), "{unparked:?}");
    assert_eq!(
        unparked[0]["detail"]["issues"],
        json!([1, 3]),
        "{unparked:?}"
    );
    let prs = &unparked[0]["detail"]["prs"];
    assert_eq!(prs[1]["task_id"], json!(task3), "{unparked:?}");
    assert_eq!(prs[1]["merge_commit"], json!(merge3), "{unparked:?}");
    assert_eq!(
        git(&org.repo, &["rev-parse", "refs/remotes/origin/main"]),
        merge3
    );
    wait("r-2 back at work", || {
        org.run_status(&task2).as_deref() == Some("in_use") && org.terminals(&task2).len() == 1
    });
}

/// Two splits seen by one read (#1 to #3, #3 to #4, #2 rewritten to `Depends on #4`): the
/// landings of #1 and #3 do not wake #2's run, the landing of #4 does.
#[test]
fn two_splits_between_two_reads_are_followed_to_the_last_slice() {
    let first = issue(1, "The base", FIRST, LONG_AGO);
    let second = issue(2, "On top", SECOND, LONG_AGO);
    let org = Org::new("twosplits", &[first.clone(), second]);
    let id = waiting_range(&org, &[1, 2]);
    let task = |n: i64| format!("r{id}-{n}");

    // 1. Both splits, then #1's task closes: one read sees them.
    let rewritten = issue(
        2,
        "On top",
        "Builds on the last part.\n\nDepends on #4",
        LONG_AGO,
    );
    let third_body = "More of the base.\n\nFollow-up of #1";
    let fourth_body = "The last of the base.\n\nFollow-up of #3";
    let third = issue(3, "More of the base", third_body, AFTER);
    let fourth = issue(4, "The last of the base", fourth_body, AFTER);
    org.set_issues(&[first, rewritten.clone(), third.clone(), fourth.clone()]);
    done_and_closed(&org, id, &task(1), 11, true);

    // 2. #1 lands: the run waits on.
    let merge1 = org.land_on_origin("the first slice of #1");
    merged_at_github(&org, 11, &merge1, 1, FIRST);
    org.set_issues(&[rewritten.clone(), third, fourth.clone()]);
    let landed = wait_event(&org, "landed_in_clone", &task(1));
    still_waiting(&org, &task(2), "#1 landed");
    read_after(&org, id, landed);
    still_waiting(&org, &task(2), "#1 landed, read again");

    // 3. #3 lands (the run does not wait for it, so no clone check records it): merged, in the
    //    origin and closed before its task closes, whose close is read.
    wait("#3 dispatched", || !org.dispatched(3).is_empty());
    org.at_work_and_idle(&task(3));
    org.call(
        &org.secretary,
        "pr",
        json!({"state": "opened", "repo": "o/twosplits", "pr": 13, "head": "c".repeat(40),
               "task": task(3)}),
    );
    let merge3 = org.land_on_origin("more of #1");
    merged_at_github(&org, 13, &merge3, 3, third_body);
    org.set_issues(&[rewritten.clone(), fourth]);
    wait_event(&org, "pr_merged", &task(3));
    done_and_closed(&org, id, &task(3), 13, true);
    still_waiting(&org, &task(2), "#3 landed");

    // 4. #4 lands: the run is woken.
    wait("#4 dispatched", || !org.dispatched(4).is_empty());
    done_and_closed(&org, id, &task(4), 14, false);
    let merge4 = org.land_on_origin("the last of #1");
    merged_at_github(&org, 14, &merge4, 4, fourth_body);
    org.set_issues(&[rewritten]);
    wait("r-2 unparked", || {
        !org.events_of("run_unparked", &task(2)).is_empty()
    });
    let unparked = org.events_of("run_unparked", &task(2));
    assert_eq!(unparked.len(), 1, "{unparked:?}");
    assert_eq!(unparked[0]["reason"], json!("landed"), "{unparked:?}");
    assert_eq!(
        unparked[0]["detail"]["issues"],
        json!([1, 4]),
        "{unparked:?}"
    );
}

/// #3 (`Follow-up of #1`, listed) has landed and is closed when #4 (`Follow-up of #3`) is filed
/// and #2 rewritten to `Depends on #4`: the chain is read through the closed #3, so #1's landing
/// does not wake #2's run and #4's does.
#[test]
fn a_chain_through_a_closed_follow_up_is_followed() {
    let first = issue(1, "The base", FIRST, LONG_AGO);
    let second = issue(2, "On top", SECOND, LONG_AGO);
    let third_body = "More of the base.\n\nFollow-up of #1";
    let third = issue(3, "More of the base", third_body, LONG_AGO);
    let org = Org::new("closedlink", &[first.clone(), second.clone(), third]);
    let id = waiting_range(&org, &[1, 2, 3]);
    let task = |n: i64| format!("r{id}-{n}");

    // 1. #3 lands and is closed while #2 still depends on #1 alone.
    done_and_closed(&org, id, &task(3), 13, false);
    let merge3 = org.land_on_origin("more of #1");
    merged_at_github(&org, 13, &merge3, 3, third_body);
    org.set_issues(&[first.clone(), second]);

    // 2. #4 follows #3, #2 now depends on #4; #1's task closes and a read sees them.
    let rewritten = issue(
        2,
        "On top",
        "Builds on the last part.\n\nDepends on #4",
        LONG_AGO,
    );
    let fourth_body = "The last of the base.\n\nFollow-up of #3";
    let fourth = issue(4, "The last of the base", fourth_body, AFTER);
    org.set_issues(&[first, rewritten.clone(), fourth.clone()]);
    done_and_closed(&org, id, &task(1), 11, true);

    // 3. #1 lands: the run waits on.
    let merge1 = org.land_on_origin("the first slice of #1");
    merged_at_github(&org, 11, &merge1, 1, FIRST);
    org.set_issues(&[rewritten.clone(), fourth]);
    let landed = wait_event(&org, "landed_in_clone", &task(1));
    still_waiting(&org, &task(2), "#1 landed");
    read_after(&org, id, landed);
    still_waiting(&org, &task(2), "#1 landed, read again");

    // 4. #4 lands: the run is woken.
    wait("#4 dispatched", || !org.dispatched(4).is_empty());
    done_and_closed(&org, id, &task(4), 14, false);
    let merge4 = org.land_on_origin("the last of #1");
    merged_at_github(&org, 14, &merge4, 4, fourth_body);
    org.set_issues(&[rewritten]);
    wait("r-2 unparked", || {
        !org.events_of("run_unparked", &task(2)).is_empty()
    });
    let unparked = org.events_of("run_unparked", &task(2));
    assert_eq!(unparked.len(), 1, "{unparked:?}");
    assert_eq!(
        unparked[0]["detail"]["issues"],
        json!([1, 4]),
        "{unparked:?}"
    );
}
