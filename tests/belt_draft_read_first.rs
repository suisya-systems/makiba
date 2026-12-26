//! Issue 1139: a range with no complete read since its proposal, approval or resume is read
//! before an active range is read again, however often that active range is due.
//!
//! The harness is that of tests/belt_read_failed_why.rs, trimmed and kept inside this file: the
//! daemon runs in this process (`daemon::run_until`) on the stand-in base, with the test agent
//! named and not given (`MAKIBA_LAUNCH_AGENT=fake` without `MAKIBA_FAKE_AGENT`). The door is
//! called in this process with the person's and the secretary's keys. The GitHub CLI is a
//! stand-in script (`MAKIBA_GH`) that answers from files in a folder per repository and refuses
//! anything else, so no test reaches the network.
//!
//! The read interval is 0 (`MAKIBA_RANGE_READ_INTERVAL_MS`): an active range is due at every
//! turn, as one whose tasks keep closing and opening pull requests is (`belt::due`: a trigger
//! newer than its newest read, or its newest read older than the interval).

mod common;

use common::makibad;
use makiba::base::stub::Stub;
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

/// A hang watchdog only: every wait is for a recorded event.
const WAIT: Duration = Duration::from_secs(150);
/// How long a range's read is held while another range must not be read.
const HELD: Duration = Duration::from_secs(3);
const HEAD: &str = "Brief head of the range: design first, then code; stop and ask before anything outside the issue.";

const STAND_IN: &str = r#"#!/bin/sh
# gh issue|pr list --repo [github.com/]<o>/<n> --state <s> ...: the file <what>-<state>.json, else [].
# gh issue|pr view <n> --repo [github.com/]<o>/<n> ...: the file <what>-<n>.json, else a failure.
# A repository's folder with a file `hang`: its `issue list` writes `called` there and waits while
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
if [ "$what" = "issue list" ] && [ -e "$dir/hang" ]; then
  : > "$dir/called"
  while [ -e "$dir/hang" ]; do sleep 0.05; done
fi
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
/// Each test uses projects of its own in it.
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
            std::env::set_var("MAKIBA_RANGE_READ_INTERVAL_MS", "0");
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

fn issue(number: i64, title: &str) -> Value {
    json!({"number": number, "title": title, "body": "Plain work.", "labels": [],
           "milestone": null, "createdAt": "2026-11-01T00:00:00Z",
           "updatedAt": "2026-11-01T00:00:00Z", "comments": []})
}

/// The repository and clone of project `slug` (GitHub `o/<slug>`), and the stand-in's folder of
/// answers for it, with `issues` open.
fn repository(slug: &str, issues: &[Value]) -> PathBuf {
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
    answers
}

/// One organization with the projects `slugs`, its door and its daemon.
struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    person: String,
    secretary: String,
    stop: Arc<AtomicBool>,
    daemon: Option<JoinHandle<Result<(), String>>>,
}

impl Org {
    /// Each project's Issues are made by `repository` before this is called.
    fn new(slugs: &[&str]) -> Org {
        let tmp = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(tmp.path()).unwrap().join("state");
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("state.db");
        let w = StateWriter::open(&db).unwrap();
        for slug in slugs {
            w.ensure_project(slug, None, Some(&format!("https://github.com/o/{slug}")))
                .unwrap();
        }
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

    /// The range `id` on the person's `status --json`.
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

    /// The `range_read` events after event `after`, oldest first: (event id, range id, complete,
    /// through).
    fn reads_after(&self, after: i64) -> Vec<(i64, i64, bool, i64)> {
        self.reads_since(after, 0.0)
    }

    /// The `range_read` events after event `after` recorded at least `ms` after it, oldest first:
    /// (event id, range id, complete, through). `through` is the newest trigger event the read's
    /// job started from.
    fn reads_since(&self, after: i64, ms: f64) -> Vec<(i64, i64, bool, i64)> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT id, json_extract(payload_json, '$.range_id'),
                        coalesce(json_extract(payload_json, '$.complete'), 0),
                        coalesce(json_extract(payload_json, '$.through'), 0)
                 FROM events WHERE kind = 'range_read' AND id > ?1
                   AND (?2 <= 0 OR (julianday(occurred_at) - julianday((SELECT occurred_at
                          FROM events WHERE id = ?1))) * 86400000.0 >= ?2)
                 ORDER BY id",
            )
            .unwrap();
        q.query_map(rusqlite::params![after, ms], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? == 1, r.get(3)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    /// The newest event of `kind` for range `id`.
    fn newest(&self, kind: &str, id: i64) -> i64 {
        self.conn()
            .query_row(
                "SELECT max(id) FROM events WHERE kind = ?1
                   AND json_extract(payload_json, '$.range_id') = ?2",
                rusqlite::params![kind, id],
                |r| r.get::<_, Option<i64>>(0),
            )
            .unwrap()
            .unwrap_or_else(|| panic!("no {kind} of range {id}"))
    }

    /// A complete read of range `id` after event `after`.
    fn read_after(&self, id: i64, after: i64) -> bool {
        self.reads_after(after)
            .iter()
            .any(|&(_, r, complete, _)| r == id && complete)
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

    /// An active range `a` of project `slug`, read and approved: due at every turn from here on.
    fn busy_active(&self, slug: &str, issue: i64) -> i64 {
        let a = self.propose(slug, &[issue]);
        wait("the read of the first draft", || self.read_after(a, 0));
        self.approve_now(a);
        a
    }

    /// From event `from` on (the moment `fresh` became due), the busy range `busy` has 3 reads.
    /// `fresh` has a complete read started from `from` (its `through` at least `from`: not a job
    /// already running at `from`) before `busy`'s second read after `from` (its first may be such
    /// a job), and a read of `busy` follows it.
    fn read_first(&self, fresh: i64, busy: i64, from: i64) {
        self.read_first_since(fresh, busy, from, 0.0, from)
    }

    /// As `read_first`, with the moment `fresh` became due `ms` after event `from`: only the reads
    /// recorded from then on count, and `fresh`'s read must have a `through` of at least `through`.
    fn read_first_since(&self, fresh: i64, busy: i64, from: i64, ms: f64, through: i64) {
        let until = Instant::now() + WAIT;
        while self
            .reads_since(from, ms)
            .iter()
            .filter(|&&(_, r, _, _)| r == busy)
            .count()
            < 3
        {
            if Instant::now() >= until {
                let states: Vec<(i64, String)> = {
                    let c = self.conn();
                    let mut q = c.prepare("SELECT id, status FROM ranges").unwrap();
                    q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                        .unwrap()
                        .collect::<Result<_, _>>()
                        .unwrap()
                };
                let reads = self.reads_since(from, ms);
                panic!(
                    "timed out waiting for three reads of range {busy} after event {from}: \
                     {} reads, the first {:?}, ranges {states:?}",
                    reads.len(),
                    &reads[..reads.len().min(10)]
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let reads = self.reads_since(from, ms);
        let at = reads
            .iter()
            .position(|&(_, r, complete, t)| r == fresh && complete && t >= through)
            .unwrap_or_else(|| {
                panic!(
                    "range {fresh} has no complete read through {through} after event {from}: \
                     {reads:?}"
                )
            });
        let busy_before = reads[..at]
            .iter()
            .filter(|&&(_, r, _, _)| r == busy)
            .count();
        assert!(
            busy_before <= 1,
            "range {busy} was read {busy_before} times before range {fresh}: {reads:?}"
        );
        assert!(
            reads[at + 1..].iter().any(|&(_, r, _, _)| r == busy),
            "no read of range {busy} after range {fresh}'s: {reads:?}"
        );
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

/// The Issue's case: a newer draft is read next, then the active range again.
#[test]
fn a_draft_is_read_before_a_busy_active_range() {
    repository("draft", &[issue(1, "One"), issue(2, "Two")]);
    let mut org = Org::new(&["draft"]);
    let a = org.busy_active("draft", 1);
    let b = org.propose("draft", &[2]);
    org.read_first(b, a, org.newest("range_proposed", b));
    org.stop_daemon();
}

/// A range just approved, read before as a draft, is read before the busy one again; then the
/// same after a pause and a resume. The two are in projects of their own: a project has one
/// active range.
#[test]
fn an_approved_or_resumed_range_is_read_before_a_busy_active_range() {
    repository("steady", &[issue(1, "One")]);
    repository("again", &[issue(2, "Two")]);
    let mut org = Org::new(&["steady", "again"]);
    let a = org.busy_active("steady", 1);
    let b = org.propose("again", &[2]);
    wait("the read of the second draft", || org.read_after(b, 0));
    org.approve_now(b);
    org.read_first(b, a, org.newest("range_approved", b));
    org.call(&org.person, "range", json!({"action": "pause", "id": b}));
    org.call(&org.person, "range", json!({"action": "resume", "id": b}));
    org.read_first(b, a, org.newest("range_resumed", b));
    org.stop_daemon();
}

/// A range resumed while a read of it from before the pause is still under way holds the busy
/// range back all the same, until its own fresh read is recorded (Issue 1932).
#[test]
fn a_range_resumed_while_being_read_is_read_before_a_busy_active_range() {
    repository("keen", &[issue(1, "One")]);
    let answers = repository("slow", &[issue(2, "Two")]);
    let mut org = Org::new(&["keen", "slow"]);
    let a = org.busy_active("keen", 1);
    let b = org.propose("slow", &[2]);
    wait("the read of the second draft", || org.read_after(b, 0));
    org.approve_now(b);
    org.read_first(b, a, org.newest("range_approved", b));
    // Active, and so read again at every turn: its next read hangs.
    std::fs::write(answers.join("hang"), "").unwrap();
    wait("a read of the range under way", || {
        answers.join("called").exists()
    });
    org.call(&org.person, "range", json!({"action": "pause", "id": b}));
    org.call(&org.person, "range", json!({"action": "resume", "id": b}));
    let resumed = org.newest("range_resumed", b);
    // Time for the busy range to be read again were it not held back: a second read of it ends
    // the wait at once. Held back, nothing is recorded and the wait runs out.
    let until = Instant::now() + HELD;
    while Instant::now() < until && org.reads_after(resumed).iter().filter(|r| r.1 == a).count() < 2
    {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::fs::remove_file(answers.join("hang")).unwrap();
    wait("the fresh read of the resumed range", || {
        org.reads_after(resumed)
            .iter()
            .any(|&(_, r, complete, through)| r == b && complete && through >= resumed)
    });
    org.read_first(b, a, resumed);
    org.stop_daemon();
}

/// A draft whose first read failed is read again, once its retry is due, before the busy range.
/// The draft is in a project of its own, whose stand-in answers no JSON until the failure.
#[test]
fn a_draft_whose_read_failed_is_read_before_a_busy_active_range() {
    repository("busy", &[issue(1, "One")]);
    let answers = repository("failing", &[issue(2, "Two")]);
    std::fs::write(answers.join("issue-open.json"), "not json").unwrap();
    let mut org = Org::new(&["busy", "failing"]);
    let a = org.busy_active("busy", 1);
    let b = org.propose("failing", &[2]);
    let proposed = org.newest("range_proposed", b);
    wait("the failed read of the draft", || {
        org.reads_after(proposed)
            .iter()
            .any(|&(_, r, complete, _)| r == b && !complete)
    });
    let failed = org.newest("range_read", b);
    std::fs::write(
        answers.join("issue-open.json"),
        Value::Array(vec![issue(2, "Two")]).to_string(),
    )
    .unwrap();
    // The retry is due `RETRY_MS` (60 s) after the failed read: the reads recorded from then on.
    org.read_first_since(b, a, failed, 60_000.0, proposed);
    org.stop_daemon();
}
