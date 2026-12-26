//! Issue 1072: the range's read searches merged pull requests by an Issue's number (Issue 1071)
//! and that search returns 100 rows or more.
//!
//! - An Issue whose building merge is the 101st row of its search (100 merged pull requests hold
//!   its number without building it) is left out of the range as `built_by_merged_pr #<pr>`.
//! - An Issue whose search returns as many rows as it asked for, none building it, cannot be told
//!   built: the read is not complete, so nothing is dispatched from it, and its error names the
//!   Issue.
//!
//! All of these merges sit behind 120 newer ones that name no Issue, so the window of the last
//! 100 merges (Issue 782) holds none of them.
//!
//! The harness is that of tests/belt_built_by_search.rs, kept inside this file: the daemon runs
//! in this process (`daemon::run_until`) on the stand-in base, with the test agent named and not
//! given (`MAKIBA_LAUNCH_AGENT=fake` without `MAKIBA_FAKE_AGENT`). The door is called in this
//! process with the person's and the secretary's keys. The GitHub CLI is a stand-in script
//! (`MAKIBA_GH`) that answers from files in a folder per repository (one row per line), honours
//! `--limit`, gives for a `--search` that starts with a number only the rows holding `#<number>`
//! (a stand-in of GitHub's search), and refuses anything else, so no test reaches the network.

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

/// Merged pull requests that hold an Issue's number without building it, ahead of the one that
/// does, so that its search by number gives that one as its 101st row.
const AHEAD_PAST_100: i64 = 100;

/// Merged pull requests that hold an Issue's number without building it, ahead of the one that
/// does: more than one search by number returns.
const AHEAD_PAST_SEARCH: i64 = 1000;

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

/// The reads of range `id`, oldest first.
fn reads(org: &Org, id: i64) -> Vec<Value> {
    org.events("range_read")
        .into_iter()
        .filter(|p| p["range_id"] == json!(id))
        .collect()
}

/// Merged pull requests, most recently updated first, as the stand-in answers them: 120 that name
/// no Issue, then `ahead` that hold `#<n>` in their body without building it, then `building`,
/// which closes Issue `n`.
fn merges_ahead_of(n: i64, ahead: i64, building: i64) -> Vec<Value> {
    let at = |k: i64| {
        let m = 20 * 24 * 60 - k;
        format!(
            "2026-11-{:02}T{:02}:{:02}:00Z",
            m / (24 * 60) + 2,
            m / 60 % 24,
            m % 60
        )
    };
    let mut merges = Vec::new();
    for k in 0..NEWER_MERGES {
        merges.push(merged_pr(3000 + k, "Other work", "Plain change.", &at(k)));
    }
    for k in NEWER_MERGES..NEWER_MERGES + ahead {
        let body = format!("See #{n} for the context.");
        merges.push(merged_pr(3000 + k, "Related work", &body, &at(k)));
    }
    let k = NEWER_MERGES + ahead;
    merges.push(merged_pr(
        building,
        "Do it",
        &format!("Closes #{n}"),
        &at(k),
    ));
    merges
}

/// An Issue whose building merge is the 101st row of its search by number is left out of the
/// range as built by that merge; a plain Issue of the same range is admitted.
#[test]
fn an_issue_built_by_the_101st_row_of_its_search_is_left_out_of_the_range() {
    let org = Org::new(
        "past",
        &[
            issue(94, "Ninety-four", "Plain work."),
            issue(96, "Ninety-six", "Plain work."),
        ],
        &merges_ahead_of(94, AHEAD_PAST_100, 95),
    );
    let id = org.propose(&[94, 96], 2, 2);
    wait("the read of the draft", || org.read_done(id));
    let draft = org.range(id);
    let c = candidate(&draft, 94);
    assert_eq!(c["admitted"], json!(false), "#94: {draft}");
    assert_eq!(
        c["left_out_why"],
        json!("built_by_merged_pr #95"),
        "#94: {draft}"
    );
    assert_eq!(candidate(&draft, 96)["admitted"], json!(true), "{draft}");
}

/// An Issue whose search by number returns as many rows as it asked for, none building it, makes
/// the range's read not complete, with an error that names the Issue.
#[test]
fn a_search_by_number_cut_short_leaves_the_read_not_complete() {
    let org = Org::new(
        "full",
        &[issue(97, "Ninety-seven", "Plain work.")],
        &merges_ahead_of(97, AHEAD_PAST_SEARCH, 98),
    );
    let id = org.propose(&[97], 1, 1);
    wait("a read of the draft", || !reads(&org, id).is_empty());
    let first = reads(&org, id).remove(0);
    assert_eq!(first["complete"], json!(false), "{first}");
    let error = first["error"].as_str().unwrap_or("");
    assert!(
        error.contains("#97"),
        "the error does not name #97: {first}"
    );
}
