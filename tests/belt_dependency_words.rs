//! Issue 299 (incident I-22): a dependency written in words is not read as no dependency.
//!
//! On 2026-11-22 a range admitted two Issues whose bodies said "Depends on the belt's step 2."
//! and "Depends on the belt's step 3.": a dependency line naming no Issue number was read as no
//! dependency. The range's read now leaves such a candidate out with `dependency_unreadable`,
//! shown in `candidates[].left_out_why` and in what the approval showed; an approved range holding
//! only such a candidate stays active and dispatches nothing; once the line reads `Depends on #<n>`
//! and that Issue is closed, the candidate is admitted and dispatched.
//!
//! Issue 356: one parser of dependency lines serves the guard, the range and the triage. The last
//! review of Issue 299 found the other direction: `Blocked by #30`, `Requires #30` and
//! `- Depends on #30` named a number, passed the guard, and were admitted by the range while #30
//! was open, because the range read only lines starting `Depends on`. Now each of these waits
//! for #30 in the range and in the triage; a line rewritten from words to `- Depends on #30`
//! keeps the Issue waiting while #30 is open; a dependency line whose number is only in prose or
//! on the next line is unreadable in both; and a skipped candidate does not hold the range open
//! on its open dependency.
//!
//! The scaffolding is that of `tests/belt.rs`: the daemon runs in this process on the stand-in
//! base, `gh` is a stand-in script answering from files, and no test reaches the network.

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
    answers: PathBuf,
    door: Door,
    person: String,
    secretary: String,
    slug: String,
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
            answers,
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

    /// The run of `task` is closed, as a finished run is.
    fn close_run(&self, task: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        w.conn()
            .execute(
                "UPDATE runs SET status = 'completed' WHERE task_id = ?1",
                [task],
            )
            .unwrap();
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

    /// The read of range `id` has been recorded, complete.
    fn read_done(&self, id: i64) -> bool {
        self.events("range_read")
            .iter()
            .any(|(_, p)| p["range_id"] == json!(id) && p["complete"] == json!(true))
    }

    /// Propose a range of `issues` with `at_once` 1 and `budget_tasks` `budget` as the secretary;
    /// returns its id.
    fn propose(&self, issues: &[i64], budget: i64) -> i64 {
        let r = self.call(
            &self.secretary,
            "range",
            json!({"action": "propose", "project": self.slug, "issues": issues, "at_once": 1,
                   "budget_tasks": budget, "brief_head": HEAD}),
        );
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

/// The open Issues the stand-in answers for `org`, replaced.
fn answer_open(org: &Org, issues: &[Value]) {
    std::fs::write(
        org.answers.join("issue-open.json"),
        Value::Array(issues.to_vec()).to_string(),
    )
    .unwrap();
}

fn candidate(range: &Value, n: i64) -> Value {
    range["candidates"]
        .as_array()
        .unwrap_or_else(|| panic!("no candidates[]: {range}"))
        .iter()
        .find(|c| c["issue"] == json!(n))
        .cloned()
        .unwrap_or_else(|| panic!("no candidate {n}: {range}"))
}

fn unreadable(c: &Value) -> bool {
    c["admitted"] == json!(false)
        && c["left_out_why"]
            .as_str()
            .is_some_and(|w| w.starts_with("dependency_unreadable"))
}

/// A candidate whose body says "Depends on the belt's step 2." is left out with
/// `dependency_unreadable` in the draft and in what the approval showed; approved, the range stays
/// active and dispatches nothing; once the line reads `Depends on #30` and #30 is closed, it is
/// admitted and dispatched.
#[test]
fn a_dependency_written_in_words_is_left_out_until_it_names_a_closed_issue() {
    let org = Org::new(
        "words",
        &[
            issue(
                31,
                "Step three",
                "Step three.\n\nDepends on the belt's step 2.\n",
                "-",
            ),
            // Issue 1776: a read that admits no Issue is not approved, so #99 is admitted beside #31
            // and holds the one slot while #31 is left out.
            issue(99, "Holds the slot", "Something to do.", "-"),
        ],
        true,
    );
    std::fs::write(
        org.answers.join("issue-30.json"),
        json!({"number": 30, "title": "Step two", "state": "CLOSED"}).to_string(),
    )
    .unwrap();
    let id = org.propose(&[31, 99], 2);
    wait("the read of the draft", || org.read_done(id));
    let draft = org.range(id);
    let c = candidate(&draft, 31);
    assert!(unreadable(&c), "{draft}");
    assert!(
        c["left_out_why"]
            .as_str()
            .is_some_and(|w| w.contains("Depends on the belt's step 2.")),
        "the reason names the line: {draft}"
    );
    assert!(org.tasks().is_empty(), "a draft dispatches nothing");

    // Approved while the line is still words: what the approval showed names the reason.
    org.approve(id);
    let holder = format!("r{id}-99");
    wait("the task of 99", || org.run_exists(&holder));
    let approved = org.events("range_approved");
    assert_eq!(approved.len(), 1, "{approved:?}");
    let shown = approved[0].1["shown"]
        .as_array()
        .unwrap_or_else(|| panic!("no shown[]: {approved:?}"))
        .iter()
        .find(|c| c["issue"] == json!(31))
        .cloned()
        .unwrap_or_else(|| panic!("31 not shown: {approved:?}"));
    assert!(unreadable(&shown), "{shown}");

    // Reads after the approval: still left out, the range stays active, nothing is dispatched.
    wait("reads after the approval", || {
        org.events("range_read")
            .iter()
            .filter(|(_, p)| p["range_id"] == json!(id) && p["complete"] == json!(true))
            .count()
            >= 3
    });
    let active = org.range(id);
    assert_eq!(active["status"], json!("active"), "{active}");
    assert!(unreadable(&candidate(&active, 31)), "{active}");
    assert_eq!(org.tasks(), vec![holder.clone()], "#31 is not dispatched");

    // The line now names a closed Issue: admitted and dispatched by makibad's next read, once
    // #99's run has closed.
    org.close_run(&holder);
    answer_open(
        &org,
        &[
            issue(31, "Step three", "Step three.\n\nDepends on #30.\n", "-"),
            issue(99, "Holds the slot", "Something to do.", "-"),
        ],
    );
    let task = format!("r{id}-31");
    wait("the task of 31", || org.run_exists(&task));
    let after = org.range(id);
    assert_eq!(candidate(&after, 31)["admitted"], json!(true), "{after}");
}

// ---- Issue 356 ---------------------------------------------------------------------------------

/// The triage's scan of `issues` (one repository, every candidate kept).
fn triage(issues: Vec<Value>) -> Value {
    let config = makiba::work_discovery::ScanConfig {
        top_n: -1,
        ..makiba::work_discovery::ScanConfig::default()
    };
    makiba::work_discovery::scan(issues, vec![], vec![], &config, None, None, None, vec![])
}

/// The row of Issue `n` in the scan's list `list`, if any.
fn row(scan: &Value, list: &str, n: i64) -> Option<Value> {
    scan[list]
        .as_array()
        .unwrap_or_else(|| panic!("no {list}[]: {scan}"))
        .iter()
        .find(|r| r["issue"] == json!(n))
        .cloned()
}

/// Issue `n` is no candidate of the scan and is excluded as blocked by exactly `refs`.
fn triage_blocked_by(scan: &Value, n: i64, refs: Value) {
    let b = row(scan, "excluded_blocked", n)
        .unwrap_or_else(|| panic!("{n} is not in excluded_blocked: {scan}"));
    assert_eq!(b["blocking_refs"], refs, "{n}: {scan}");
    assert!(
        row(scan, "candidates", n).is_none(),
        "{n} is a candidate: {scan}"
    );
}

/// Issue `n` is no candidate of the scan and is excluded as unreadable.
fn triage_unreadable(scan: &Value, n: i64) {
    assert!(
        row(scan, "excluded_dependency_unreadable", n).is_some(),
        "{n} is not in excluded_dependency_unreadable: {scan}"
    );
    assert!(
        row(scan, "candidates", n).is_none(),
        "{n} is a candidate: {scan}"
    );
}

fn complete_reads(org: &Org, id: i64) -> usize {
    org.events("range_read")
        .iter()
        .filter(|(_, p)| p["range_id"] == json!(id) && p["complete"] == json!(true))
        .count()
}

/// `Blocked by #30`, `Requires #30` and `- Depends on #30` each wait for the open #30 in the
/// range and in the triage.
#[test]
fn every_keyword_and_list_form_waits_in_the_range_and_the_triage() {
    let issues = [
        issue(30, "Open step", "Step.", "-"),
        issue(31, "Blocked", "Blocked by #30", "-"),
        issue(32, "Requires", "Requires #30", "-"),
        issue(33, "Listed", "Step.\n\n- Depends on #30\n", "-"),
    ];
    let org = Org::new("keywords", &issues, true);
    let id = org.propose(&[31, 32, 33], 3);
    wait("the read of the draft", || org.read_done(id));
    let draft = org.range(id);
    for n in [31, 32, 33] {
        let c = candidate(&draft, n);
        assert_eq!(c["admitted"], json!(false), "{n}: {draft}");
        assert_eq!(c["left_out_why"], json!("waits_for #30"), "{n}: {draft}");
    }
    assert!(org.tasks().is_empty(), "{:?}", org.tasks());

    let scan = triage(issues.to_vec());
    for n in [31, 32, 33] {
        triage_blocked_by(&scan, n, json!([30]));
    }
}

/// A line in words is unreadable; rewritten as `- Depends on #30` while #30 is open, the
/// candidate waits for #30 and is not dispatched; once #30 is closed it is.
#[test]
fn a_line_rewritten_from_words_to_a_number_keeps_waiting_while_it_is_open() {
    let open30 = issue(30, "Previous step", "Step.", "-");
    let words = issue(
        31,
        "Next step",
        "Next.\n\n- Depends on the previous step.\n",
        "-",
    );
    let numbered = issue(31, "Next step", "Next.\n\n- Depends on #30\n", "-");
    // Issue 1776: a read that admits no Issue is not approved, so #99 is admitted beside #31 and
    // holds the one slot while #31 is left out.
    let holder_issue = issue(99, "Holds the slot", "Something to do.", "-");
    let org = Org::new(
        "rewritten",
        &[open30.clone(), words.clone(), holder_issue.clone()],
        true,
    );
    let id = org.propose(&[31, 99], 2);
    wait("the read of the draft", || org.read_done(id));
    let draft = org.range(id);
    assert!(unreadable(&candidate(&draft, 31)), "{draft}");
    org.approve(id);
    let holder = format!("r{id}-99");
    wait("the task of 99", || org.run_exists(&holder));

    // Rewritten with a number while #30 is still open: it waits, #31 is not dispatched.
    answer_open(
        &org,
        &[open30.clone(), numbered.clone(), holder_issue.clone()],
    );
    let before = complete_reads(&org, id);
    wait("three reads after the rewrite", || {
        complete_reads(&org, id) >= before + 3
    });
    let waiting = org.range(id);
    let c = candidate(&waiting, 31);
    assert_eq!(c["admitted"], json!(false), "{waiting}");
    assert_eq!(c["left_out_why"], json!("waits_for #30"), "{waiting}");
    assert_eq!(waiting["status"], json!("active"), "{waiting}");
    let task = format!("r{id}-31");
    assert!(!org.run_exists(&task), "{:?}", org.tasks());

    // #30 closed, and #99's run closed: #31 is admitted and dispatched.
    org.close_run(&holder);
    std::fs::write(
        org.answers.join("issue-30.json"),
        json!({"number": 30, "title": "Previous step", "state": "CLOSED"}).to_string(),
    )
    .unwrap();
    answer_open(&org, &[numbered.clone(), holder_issue.clone()]);
    wait("the task of 31", || org.run_exists(&task));
    let after = org.range(id);
    assert_eq!(candidate(&after, 31)["admitted"], json!(true), "{after}");

    // The triage reads both bodies the same way.
    triage_unreadable(&triage(vec![open30.clone(), words]), 31);
    triage_blocked_by(&triage(vec![open30, numbered]), 31, json!([30]));
}

/// A dependency line whose number is only in prose, or only on the next line, is unreadable in
/// the range and in the triage.
#[test]
fn a_dependency_line_naming_its_issue_only_in_prose_is_unreadable() {
    let issues = [
        issue(30, "Open step", "Step.", "-"),
        issue(
            31,
            "Prose",
            "Step.\n\n- Depends on: the tokenizer work, see #30.\n",
            "-",
        ),
        issue(32, "Next line", "Step.\n\nDepends on\n#30\n", "-"),
    ];
    let org = Org::new("prose", &issues, true);
    let id = org.propose(&[31, 32], 2);
    wait("the read of the draft", || org.read_done(id));
    let draft = org.range(id);
    for (n, line) in [(31, "Depends on: the tokenizer work"), (32, "Depends on")] {
        let c = candidate(&draft, n);
        assert!(unreadable(&c), "{n}: {draft}");
        assert!(
            c["left_out_why"].as_str().is_some_and(|w| w.contains(line)),
            "{n}: the reason names the line: {draft}"
        );
    }
    assert!(org.tasks().is_empty(), "{:?}", org.tasks());

    let scan = triage(issues.to_vec());
    triage_unreadable(&scan, 31);
    triage_unreadable(&scan, 32);
}

/// A candidate skipped while it waits for an open Issue does not hold the range open: approved
/// with nothing else left, the range ends `used_up`.
#[test]
fn a_skipped_candidate_waiting_for_an_open_issue_does_not_hold_the_range_open() {
    let org = Org::new(
        "skipped",
        &[
            issue(30, "Open step", "Step.", "-"),
            issue(31, "Waiting", "Step.\n\nDepends on #30\n", "-"),
            // Issue 1776: a read that admits no Issue is not approved, so #99 is admitted beside
            // the skipped #31; its run closes at once.
            issue(99, "Admitted", "Something to do.", "-"),
        ],
        true,
    );
    let id = org.propose(&[31, 99], 2);
    org.call(
        &org.secretary,
        "range",
        json!({"action": "skip", "id": id, "issue": 31, "reason": "not this time"}),
    );
    org.approve(id);
    let admitted = format!("r{id}-99");
    wait("the task of 99", || org.run_exists(&admitted));
    org.close_run(&admitted);
    wait("the range to end", || {
        org.range(id)["status"] == json!("ended")
    });
    let ended: Vec<Value> = org
        .events("range_ended")
        .into_iter()
        .map(|(_, p)| p)
        .filter(|p| p["range_id"] == json!(id))
        .collect();
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!(ended[0]["reason"], json!("used_up"), "{ended:?}");
    let range = org.range(id);
    assert_eq!(
        candidate(&range, 31)["left_out_why"],
        json!("skipped"),
        "{range}"
    );
    assert_eq!(org.tasks(), vec![admitted], "#31 is not dispatched");
}

/// A comment line naming more than its run is still read for the refs it does name: the triage
/// keeps blocking on #3.
#[test]
fn a_comment_line_with_more_than_its_run_still_blocks_in_the_triage() {
    let scan = triage(vec![
        issue(3, "Three", "Three.", "-"),
        issue(9, "Nine", "Nine.", "-"),
        issue(10, "Ten", "Ten.", "Depends on #3, then see #9"),
    ]);
    let b = row(&scan, "excluded_blocked", 10)
        .unwrap_or_else(|| panic!("10 is not in excluded_blocked: {scan}"));
    assert!(
        b["blocking_refs"]
            .as_array()
            .is_some_and(|r| r.contains(&json!(3))),
        "{scan}"
    );
    assert!(row(&scan, "candidates", 10).is_none(), "{scan}");
}
