//! Issue 1088: the range's read keeps the answer of its search by an Issue's number among the
//! merged pull requests (Issue 1071) from one read to the next, and searches again only once the
//! window of the newest merged pull requests (most recently updated first, Issue 782) changes.
//!
//! - After the first read of a range, each of its Issues the window does not name as built was
//!   searched for once.
//! - Later reads of the approved range, with nothing changed on GitHub, search for none of them
//!   again; the Issue an old merge built is still left out as built.
//! - Once merged pull requests are updated (here: an old one edited to name an Issue of the range,
//!   then every pull request of the window updated after it, so that the window's rows keep their
//!   numbers, titles, bodies and merge times and only their update times move), the next read
//!   searches for the Issue again.
//!
//! The harness is that of tests/belt_built_by_search.rs, kept inside this file: the daemon runs in
//! this process (`daemon::run_until`) on the stand-in base, with the test agent named and not given
//! (`MAKIBA_LAUNCH_AGENT=fake` without `MAKIBA_FAKE_AGENT`), so a launch stops at `settings_ready`
//! and holds its slot. The door is called in this process with the person's and the secretary's
//! keys. The GitHub CLI is a stand-in script (`MAKIBA_GH`) that answers from files in a folder per
//! repository (one row per line), honours `--limit`, gives for a `--search` that starts with a
//! number only the rows holding `#<number>` (a stand-in of GitHub's search) and writes that number
//! as a line of `searches.log` in the repository's folder, leaves out a row's `updatedAt` unless
//! `--json` asks for it (as gh does), and refuses anything else, so no test reaches the network.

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
repo=; state=; limit=1000000; search=; fields=
while [ $# -gt 0 ]; do
  case "$1" in
    --repo) repo=$2; shift 2 ;;
    --state) state=$2; shift 2 ;;
    --limit) limit=$2; shift 2 ;;
    --search)
      case "$2" in [0-9]*) search=${2%% *} ;; esac
      shift 2 ;;
    --json) fields=$2; shift 2 ;;
    --base) shift 2 ;;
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
if [ -n "$search" ]; then echo "$search" >> "$dir/searches.log"; fi
f="$dir/${what%% *}-$state.json"
if [ ! -e "$f" ]; then echo '[]'; exit 0; fi
keep=0
case ",$fields," in *,updatedAt,*) keep=1 ;; esac
awk -v n="$limit" -v num="$search" -v keep="$keep" '
  NR == 1 { print; next }
  /^\]/ { print; exit }
  num != "" && $0 !~ ("#" num "([^0-9]|$)") { next }
  {
    c++
    if (c <= n) {
      l = $0; sub(/,$/, "", l)
      if (keep == 0) gsub(/,"updatedAt":"[^"]*"/, "", l)
      printf "%s%s\n", (c > 1 ? "," : ""), l
    }
  }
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
fn merged_pr(number: i64, title: &str, body: &str, merged_at: &str, updated_at: &str) -> Value {
    json!({"number": number, "title": title, "body": body, "mergedAt": merged_at,
           "updatedAt": updated_at})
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
            answers,
            stop,
            daemon,
        }
    }

    /// Replace the stand-in's merged pull requests (written aside, then renamed, so that a read
    /// never sees half a file).
    fn set_merges(&self, merges: &[Value]) {
        let aside = self.answers.join("pr-merged.json.new");
        std::fs::write(&aside, rows_file(merges)).unwrap();
        std::fs::rename(&aside, self.answers.join("pr-merged.json")).unwrap();
    }

    /// How many times the stand-in was asked to search the merged pull requests for `issue`.
    fn searches(&self, issue: i64) -> usize {
        let log = std::fs::read_to_string(self.answers.join("searches.log")).unwrap_or_default();
        let n = issue.to_string();
        log.lines().filter(|l| l.trim() == n).count()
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

    /// The number of complete reads of range `id` made after its approval.
    fn reads_since_approval(&self, id: i64) -> usize {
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
            return 0;
        };
        self.events("range_read")
            .iter()
            .filter(|p| {
                p["range_id"] == json!(id)
                    && p["complete"] == json!(true)
                    && p["activation"] == json!(approved)
            })
            .count()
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

/// The merged pull requests of the test, most recently updated first: 120 that name no Issue,
/// updated at `newer_updated`; then #60, with `title_60`; then #95, which closes #94.
fn merges(newer_updated: &str, title_60: &str, updated_60: &str) -> Vec<Value> {
    let mut rows: Vec<Value> = (0..NEWER_MERGES)
        .map(|k| {
            merged_pr(
                1000 + NEWER_MERGES - k,
                &format!("Other work {k}"),
                "Plain change.",
                "2026-11-20T00:00:00Z",
                newer_updated,
            )
        })
        .collect();
    rows.push(merged_pr(
        60,
        title_60,
        "",
        "2026-11-12T00:00:00Z",
        updated_60,
    ));
    rows.push(merged_pr(
        95,
        "Do ninety-four",
        "Closes #94",
        "2026-11-10T00:00:00Z",
        "2026-11-10T00:00:00Z",
    ));
    rows
}

/// A range of two open Issues, #94 built by a merge behind 120 newer ones and #96 plain: the
/// first read searches for each once; later reads with nothing changed search for neither again;
/// once merged pull requests are updated, #96 is searched for again.
#[test]
fn a_later_read_searches_no_unchanged_issue_again_until_merges_are_updated() {
    let org = Org::new(
        "cached",
        &[
            issue(94, "Ninety-four", "Plain work."),
            issue(96, "Ninety-six", "Plain work."),
        ],
        &merges("2026-11-20T00:00:00Z", "Old work", "2026-11-12T00:00:00Z"),
    );
    let id = org.propose(&[94, 96], 2, 2);
    wait("the read of the draft", || org.read_done(id));
    let draft = org.range(id);
    let c = candidate(&draft, 94);
    assert_eq!(c["admitted"], json!(false), "{draft}");
    assert_eq!(
        c["left_out_why"],
        json!("built_by_merged_pr #95"),
        "{draft}"
    );
    assert_eq!(candidate(&draft, 96)["admitted"], json!(true), "{draft}");
    assert_eq!(
        (org.searches(94), org.searches(96)),
        (1, 1),
        "after the first read"
    );

    // The approved range is read again each interval; nothing changed on GitHub.
    org.approve_now(id);
    wait("a read since the approval", || {
        org.reads_since_approval(id) >= 1
    });
    let first = org.reads_since_approval(id);
    wait("two more reads since the approval", || {
        org.reads_since_approval(id) >= first + 2
    });
    assert_eq!(
        (org.searches(94), org.searches(96)),
        (1, 1),
        "a read with nothing changed searched again"
    );
    let range = org.range(id);
    assert_eq!(
        candidate(&range, 94)["left_out_why"],
        json!("built_by_merged_pr #95"),
        "{range}"
    );

    // #60 is edited to name #96, and then every pull request of the window is updated after it:
    // the window's numbers, titles, bodies and merge times stay as they were.
    org.set_merges(&merges(
        "2026-12-02T00:00:00Z",
        "Do ninety-six (#96)",
        "2026-12-01T00:00:00Z",
    ));
    wait("#96 searched for again", || org.searches(96) >= 2);
}
