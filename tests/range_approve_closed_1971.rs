//! Issue 1971: a range is often approved hours after it was proposed. An Issue of it closed
//! meanwhile is marked before the approval, and the approval leaves it out of the range and says
//! so; only a range with no Issue left open is refused.
//!
//! The scaffolding is that of `tests/belt_approve_admits_none.rs`, kept inside this file: the
//! daemon runs in this process on the stand-in base, `gh` is a stand-in script answering from
//! files, and no test reaches the network.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::StateWriter;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);
const HEAD: &str = "Brief head of the range: design first, then code; stop and ask before anything outside the issue.";

const STAND_IN: &str = r#"#!/bin/sh
# gh issue|pr list --repo github.com/<o>/<n> --state <s> ...: the file <what>-<state>.json, else [].
# gh issue|pr view <n> --repo github.com/<o>/<n> ...: the file <what>-<n>.json, else a failure.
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
echo "$what $num $state" >> "$dir/calls"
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

/// The folder the tests share: the `gh` stand-in and its answers, the repositories, the
/// workplaces. Each test uses a project of its own in it.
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
            std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "1000");
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "200");
            // An active range is read again every 300 ms, so the test sees reads after approval.
            std::env::set_var("MAKIBA_RANGE_READ_INTERVAL_MS", "300");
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

fn issue(number: i64, title: &str, body: &str, comment: &str) -> Value {
    json!({"number": number, "title": title, "body": body, "labels": [], "milestone": null,
           "createdAt": "2026-11-01T00:00:00Z", "updatedAt": "2026-11-01T00:00:00Z",
           "comments": [{"id": "C1", "author": {"login": "someone"}, "body": comment,
                         "createdAt": "2026-11-02T00:00:00Z"}]})
}

/// One organization with one project `slug` (GitHub `o/<slug>`), its door and its daemon.
struct Org {
    _tmp: tempfile::TempDir,
    db: PathBuf,
    door: Door,
    person: String,
    secretary: String,
    slug: String,
    state: PathBuf,
    answers: PathBuf,
    stop: Arc<AtomicBool>,
    daemon: Option<JoinHandle<Result<(), String>>>,
}

impl Org {
    /// `issues`: the open Issues the stand-in answers. The daemon is started when `run` is true.
    fn new(slug: &str, issues: &[Value], run: bool) -> Org {
        let home = init();
        // A clone with a GitHub name (`projects.origin_url`) and a local origin for git.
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
        let daemon = run.then(|| {
            let (dir, flag) = (dir.clone(), Arc::clone(&stop));
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag))
        });
        Org {
            _tmp: tmp,
            db,
            door,
            person,
            secretary,
            slug: slug.into(),
            state: dir,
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

    /// The payloads of the events of `kind`, oldest first, with their actor.
    fn events(&self, kind: &str) -> Vec<(Option<String>, Value)> {
        let c = self.conn();
        let mut q = c
            .prepare("SELECT actor, payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| {
            let p: String = r.get(1)?;
            Ok((r.get(0)?, serde_json::from_str(&p).unwrap()))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    /// The read of range `id` has been recorded, complete.
    fn read_done(&self, id: i64) -> bool {
        self.events("range_read")
            .iter()
            .any(|(_, p)| p["range_id"] == json!(id) && p["complete"] == json!(true))
    }

    /// Propose a range of `issues` and the condition `takes`, with `at_once` 1 and `budget_tasks`
    /// `budget`, as the secretary; returns its id.
    fn propose(&self, issues: &[i64], takes: &str, budget: i64) -> i64 {
        let r = self.call(
            &self.secretary,
            "range",
            json!({"action": "propose", "project": self.slug, "issues": issues, "takes": takes,
                   "at_once": 1, "budget_tasks": budget, "brief_head": HEAD}),
        );
        r["id"]
            .as_i64()
            .unwrap_or_else(|| panic!("no range id: {r}"))
    }

    /// The person's approval of range `id` on its newest complete read, under the mode the
    /// range's read surface shows.
    fn approve(&self, id: i64) -> Response {
        wait("the read of the draft", || self.read_done(id));
        let read: i64 = self
            .conn()
            .query_row(
                "SELECT max(id) FROM events WHERE kind = 'range_read'
                   AND json_extract(payload_json, '$.range_id') = ?1
                   AND json_extract(payload_json, '$.complete') = 1",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        self.handle(
            &self.person,
            "range",
            json!({"action": "approve", "id": id, "read": read,
                   "approval_mode": makiba::daemon::gate::merge_approval_mode()}),
        )
    }
}

impl Drop for Org {
    fn drop(&mut self) {
        self.halt();
    }
}

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

impl Org {
    /// Stop the daemon: from here the only reader of GitHub is the door's approval.
    fn halt(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(d) = self.daemon.take() {
            let _ = d.join();
        }
    }

    /// Close Issues on the stand-in: each answers `view` as closed and leaves the open list, which
    /// then holds `still_open`.
    fn close(&self, closed: &[i64], still_open: &[Value]) {
        for n in closed {
            std::fs::write(
                self.answers.join(format!("issue-{n}.json")),
                json!({"number": n, "title": "Done", "state": "CLOSED", "body": ""}).to_string(),
            )
            .unwrap();
        }
        std::fs::write(
            self.answers.join("issue-open.json"),
            Value::Array(still_open.to_vec()).to_string(),
        )
        .unwrap();
    }

    /// The candidate `issue` of range `id` in the read surface the screen draws from.
    fn candidate(&self, id: i64, issue: i64) -> Option<Value> {
        let status = makiba::status_local::read(&self.state.join("state.db")).unwrap();
        status["ranges"]
            .as_array()?
            .iter()
            .find(|r| r["id"] == json!(id))?["candidates"]
            .as_array()?
            .iter()
            .find(|c| c["issue"] == json!(issue))
            .cloned()
    }

    /// What `makiba range approve <id>` prints before it asks, answered with nothing.
    fn preview(&self, id: i64) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
            .args(["range", "approve", &id.to_string()])
            .env("MAKIBA_STATE_DIR", &self.state)
            .env_remove("MAKIBA_DOOR")
            .env_remove("MAKIBA_PERSON_KEY")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn range_row(&self, id: i64) -> (String, String) {
        self.conn()
            .query_row(
                "SELECT status, issues_json FROM ranges WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
    }

    /// The Issues of range `id`'s read as stored.
    fn candidates(&self, id: i64) -> Vec<i64> {
        self.conn()
            .prepare("SELECT issue FROM range_candidates WHERE range_id = ?1 ORDER BY issue")
            .unwrap()
            .query_map([id], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn told(&self) -> Vec<String> {
        self.conn()
            .prepare("SELECT body FROM messages ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }
}

fn plain(n: i64) -> Value {
    issue(n, "Something", "Something to do.", "-")
}

/// An Issue closed after the read is marked in the read surface and the preview, and the approval
/// leaves it out of the range and names it; the open one is admitted.
#[test]
fn a_closed_issue_is_marked_before_and_left_out_by_the_approval() {
    let org = Org::new("closedone", &[plain(41), plain(42)], true);
    let id = org.propose(&[41, 42], "", 2);
    wait("the read of the draft", || org.read_done(id));
    assert_eq!(org.candidate(id, 42).unwrap()["admitted"], json!(true));

    org.close(&[42], &[plain(41)]);
    wait("the closed Issue marked", || {
        org.candidate(id, 42).unwrap()["left_out_why"] == json!("closed")
    });
    assert_eq!(org.candidate(id, 42).unwrap()["admitted"], json!(false));
    assert_eq!(org.candidate(id, 41).unwrap()["admitted"], json!(true));
    let preview = org.preview(id);
    let line = |n: &str| {
        preview
            .lines()
            .find(|l| l.trim_start().starts_with(n))
            .unwrap_or_else(|| panic!("no line of {n}:\n{preview}"))
    };
    assert!(line("#42").ends_with("left out: closed"), "{preview}");
    assert!(line("#41").ends_with("admitted"), "{preview}");

    let done = org
        .approve(id)
        .expect("approved though one Issue is closed");
    assert_eq!(done["closed_left_out"], json!([42]), "{done}");
    assert_eq!(org.range_row(id), ("active".into(), "[41]".into()));
    assert!(!org.candidates(id).contains(&42));
    assert!(
        org.told()
            .iter()
            .any(|b| b.contains("approved range") && b.contains("left out #42")),
        "{:?}",
        org.told()
    );
}

/// An Issue closed just before the approval, which no pass of makibad saw, is left out too: the
/// approval asks GitHub itself.
#[test]
fn the_approval_asks_github_at_that_moment() {
    let mut org = Org::new("closedlate", &[plain(41), plain(42)], true);
    let id = org.propose(&[41, 42], "", 2);
    wait("the read of the draft", || org.read_done(id));
    org.halt();
    org.close(&[42], &[plain(41)]);
    let done = org
        .approve(id)
        .expect("approved though one Issue is closed");
    assert_eq!(done["closed_left_out"], json!([42]), "{done}");
    assert_eq!(org.range_row(id), ("active".into(), "[41]".into()));
    assert_eq!(org.candidates(id), [41]);
}

/// A candidate that waited only for an Issue closed since the read is not refused for that: the
/// next read admits it.
#[test]
fn a_wait_for_a_closed_issue_does_not_refuse_the_approval() {
    let mut org = Org::new(
        "closeddep",
        &[issue(41, "After", "Depends on #42", "-"), plain(42)],
        true,
    );
    let id = org.propose(&[41, 42], "", 2);
    wait("the read of the draft", || org.read_done(id));
    org.halt();
    org.close(&[42], &[issue(41, "After", "Depends on #42", "-")]);
    let done = org.approve(id).expect("#41 is open and waits for nothing");
    assert_eq!(done["closed_left_out"], json!([42]), "{done}");
    assert_eq!(org.range_row(id), ("active".into(), "[41]".into()));
}

/// With no Issue left open the approval is refused and the range stays as it was.
#[test]
fn a_range_with_no_issue_left_open_is_refused() {
    let mut org = Org::new("closedall", &[plain(41), plain(42)], true);
    let id = org.propose(&[41, 42], "", 2);
    wait("the read of the draft", || org.read_done(id));
    org.halt();
    org.close(&[41, 42], &[]);
    let refused = format!("{:?}", org.approve(id).expect_err("nothing is left open"));
    assert!(
        refused.contains("no Issue left open")
            && refused.contains("#41: closed")
            && refused.contains("#42: closed"),
        "{refused}"
    );
    assert_eq!(org.range_row(id), ("proposed".into(), "[41,42]".into()));
    assert_eq!(org.candidates(id), [41, 42]);
}

/// GitHub not answering does not hold the person's approval: the answer says it was not asked.
#[test]
fn an_unreadable_github_does_not_refuse_the_approval() {
    let mut org = Org::new("closedgone", &[plain(41)], true);
    let id = org.propose(&[41], "", 1);
    wait("the read of the draft", || org.read_done(id));
    org.halt();
    std::fs::write(org.answers.join("issue-open.json"), "not json").unwrap();
    let done = org.approve(id).expect("approved");
    assert_eq!(done["closed_left_out"], json!([]), "{done}");
    assert!(done["closed_check_error"].is_string(), "{done}");
    assert_eq!(org.range_row(id), ("active".into(), "[41]".into()));
}
