//! Issue 1071: the range's admission sees a merged pull request that built an open Issue though
//! more than the last 100 merges came after it (as the triage scan does after Issue 783).
//!
//! The window the range reads (the last 100 merged pull requests, most recently updated first,
//! Issue 782) does not hold such a merge. Here both merges that name an Issue of the range sit
//! behind 120 newer ones:
//!
//! - The open Issue that an old merged pull request closes with a keyword is left out of the range
//!   as `built_by_merged_pr #<pr>`, and no task of the range is dispatched for it.
//! - So is the one that an old merged pull request names in its title.
//! - A plain Issue of the same range is admitted and dispatched.
//!
//! The harness is that of tests/belt_built_by_merged_pr.rs, kept inside this file: the daemon runs in this
//! process (`daemon::run_until`) on the stand-in base, with the test agent named and not given
//! (`MAKIBA_LAUNCH_AGENT=fake` without `MAKIBA_FAKE_AGENT`), so a launch stops at
//! `settings_ready` and holds its slot. `max_concurrent_workers` is 3, so the range's `at_once` of
//! 3 lets every admitted candidate in at once. The door is called in this process with the
//! person's and the secretary's keys. The GitHub CLI is a stand-in script (`MAKIBA_GH`) that
//! answers from files in a folder per repository (one row per line), honours `--limit`, gives for
//! a `--search` that starts with a number only the rows holding `#<number>` (a stand-in of
//! GitHub's search, as in tests/triage_built_by_search.rs), and refuses anything else, so no test
//! reaches the network.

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

const WAIT: Duration = Duration::from_secs(60);
const HEAD: &str = "Brief head of the range: design first, then code; stop and ask before anything outside the issue.";

/// The answer files hold one row per line between `[` and `]`; the first `--limit` rows are given,
/// after a search by number keeps only the rows that hold `#<number>`.
const STAND_IN: &str = r##"#!/bin/sh
# gh issue|pr list --repo [github.com/]<o>/<n> --state <s> ...: the file <what>-<state>.json, else [].
# gh issue|pr view <n> --repo [github.com/]<o>/<n> ...: the file <what>-<n>.json, else a failure.
what="$1 $2"; shift 2
num=
case "$what" in
  "issue list"|"pr list") ;;
  "issue view"|"pr view") num=$1; shift ;;
  *) echo "unexpected call: $what" >&2; exit 2 ;;
esac
repo=; state=; limit=1000000; search=
while [ $# -gt 0 ]; do
  case "$1" in
    --repo) repo=$2; shift 2 ;;
    --state) state=$2; shift 2 ;;
    --limit) limit=$2; shift 2 ;;
    --search)
      case "$2" in [0-9]*) search=${2%% *} ;; esac
      shift 2 ;;
    --json|--base) shift 2 ;;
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
  exit 0
fi
f="$dir/${what%% *}-$state.json"
if [ ! -e "$f" ]; then echo '[]'; exit 0; fi
awk -v n="$limit" -v num="$search" '
  NR == 1 { print; next }
  /^\]/ { print; exit }
  num != "" && $0 !~ ("#" num "([^0-9]|$)") { next }
  { c++; if (c <= n) { l = $0; sub(/,$/, "", l); printf "%s%s\n", (c > 1 ? "," : ""), l } }
' "$f"
"##;

/// Merged pull requests newer than the ones that name the Issues: more than the window of 100.
const NEWER_MERGES: i64 = 120;

/// `rows` as the stand-in reads an answer file: `[`, one row per line, `]`.
fn rows_file(rows: &[Value]) -> String {
    let lines: Vec<String> = rows.iter().map(Value::to_string).collect();
    format!("[\n{}\n]\n", lines.join(",\n"))
}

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

/// A merged pull request as the stand-in answers `pr list --state merged`.
fn merged_pr(number: i64, title: &str, body: &str, merged_at: &str) -> Value {
    json!({"number": number, "title": title, "body": body, "mergedAt": merged_at})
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
    /// `issues`: the open Issues the stand-in answers; `merges`: its merged pull requests.
    fn new(slug: &str, issues: &[Value], merges: &[Value]) -> Org {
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
        std::fs::write(answers.join("issue-open.json"), rows_file(issues)).unwrap();
        std::fs::write(answers.join("pr-merged.json"), rows_file(merges)).unwrap();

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

    /// The range `id` on the person's `status --json`, through the door.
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
}

impl Drop for Org {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(d) = self.daemon.take() {
            let _ = d.join();
        }
    }
}

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The candidate of Issue `issue` in the range's newest read.
fn candidate(range: &Value, issue: i64) -> Value {
    range["candidates"]
        .as_array()
        .unwrap_or_else(|| panic!("no candidates[]: {range}"))
        .iter()
        .find(|c| c["issue"] == json!(issue))
        .cloned()
        .unwrap_or_else(|| panic!("#{issue} not a candidate: {range}"))
}

/// Of three open Issues of a range, one a merged pull request closes with a keyword and one a
/// merged pull request names in its title, both merges behind 120 newer ones: both Issues are
/// left out as built, and only the third is dispatched, though the range has room for all three.
#[test]
fn a_range_does_not_dispatch_an_issue_built_behind_the_newest_100_merges() {
    // Most recently updated first, as the stand-in answers them: the newer merges name no Issue.
    let mut merges: Vec<Value> = (0..NEWER_MERGES)
        .map(|k| {
            merged_pr(
                1000 + NEWER_MERGES - k,
                &format!("Other work {k}"),
                "Plain change.",
                "2026-11-20T00:00:00Z",
            )
        })
        .collect();
    merges.push(merged_pr(
        98,
        "Do ninety-seven (#97)",
        "",
        "2026-11-11T00:00:00Z",
    ));
    merges.push(merged_pr(
        95,
        "Do ninety-four",
        "Closes #94",
        "2026-11-10T00:00:00Z",
    ));
    let org = Org::new(
        "deep",
        &[
            issue(94, "Ninety-four", "Plain work."),
            issue(96, "Ninety-six", "Plain work."),
            issue(97, "Ninety-seven", "Plain work."),
        ],
        &merges,
    );
    let id = org.propose(&[94, 96, 97], 3, 3);
    wait("the read of the draft", || org.read_done(id));
    let draft = org.range(id);
    for (n, pr) in [(94, 95), (97, 98)] {
        let c = candidate(&draft, n);
        assert_eq!(c["admitted"], json!(false), "#{n}: {draft}");
        assert_eq!(
            c["left_out_why"],
            json!(format!("built_by_merged_pr #{pr}")),
            "#{n}: {draft}"
        );
    }
    assert_eq!(candidate(&draft, 96)["admitted"], json!(true), "{draft}");

    org.approve_now(id);
    let plain = format!("r{id}-96");
    wait("the plain Issue dispatched", || org.has_run(&plain));
    wait("a read since the approval", || org.read_since_approval(id));
    let range = org.range(id);
    for n in [94, 97] {
        assert!(
            !org.has_run(&format!("r{id}-{n}")),
            "#{n} was dispatched though a merged pull request built it: {range}"
        );
    }
}
