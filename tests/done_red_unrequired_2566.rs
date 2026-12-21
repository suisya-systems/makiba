//! Issue 2566: a done report is taken when its pull request has merged, whatever its checks say,
//! and when the only red checks at its head are ones the base branch does not require; the report
//! then names each with its link. A red required check refuses it as before (Issue 1908), and so
//! does a result where makibad cannot tell which checks are required.
//!
//! In process: the PR watch and the required-checks read write what they read from a `gh`
//! stand-in, and the door judges the report.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::prwatch::{self, PrWatch};
use makiba::daemon::required_checks::RequiredChecks;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Once, OnceLock};
use std::time::{Duration, Instant};

const HEAD: &str = "1111111111111111111111111111111111111111";
const PR: i64 = 7;

/// `gh`: each answer is a file of the repository's folder; no file, a failed call. A
/// `protection.hidden` answers the protection read with the 404 of a login that may not see it.
const STAND_IN: &str = r#"#!/bin/sh
name=""
for a in "$@"; do
  case "$a" in
    repos/*) r=${a#repos/*/}; name=${r%%/*} ;;
    github.com/*) name=${a##*/} ;;
    name=*) name=${a#name=} ;;
  esac
done
dir="$FAKE_GH_DIR/$name"
case "$*" in
  *isRequired*) cat "$dir/required" 2>/dev/null || exit 1 ;;
  *protection/required_status_checks*)
    if [ -e "$dir/protection.hidden" ]; then echo "gh: Not Found (HTTP 404)" >&2; exit 1; fi
    cat "$dir/protection" 2>/dev/null || exit 1 ;;
  *rules/branches/*) cat "$dir/rules" ;;
  *check-runs*) cat "$dir/checks" ;;
  *actions/runs*|*/status*) ;;
  "pr view"*) cat "$dir/state" ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        for d in ["repos", "workers", "knowledge"] {
            std::fs::create_dir_all(home.path().join(d)).unwrap();
        }
        // SAFETY: set once, before any test of this file reads the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", home.path().join("workers"));
            std::env::set_var("MAKIBA_KNOWLEDGE_DIR", home.path().join("knowledge"));
            std::env::set_var("MAKIBA_PRWATCH_INTERVAL_MS", "20");
            std::env::set_var("MAKIBA_PRWATCH_BUDGET_MS", "600");
            std::env::set_var("MAKIBA_REQUIRED_CHECKS_INTERVAL_MS", "0");
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

/// The link of a failed check, longer than a name is shown.
fn link() -> String {
    format!("https://ci.example.com/{}/job/2", "x".repeat(250))
}

/// The node id of the check run `name` that the head's checks hold.
fn node(name: &str) -> String {
    format!("CR_{name}")
}

/// One organization with the task `t1`, whose pull request 7 is recorded at `HEAD`.
struct Org {
    _tmp: tempfile::TempDir,
    name: &'static str,
    gh: PathBuf,
    w: StateWriter,
    door: Door,
    key: String,
}

impl Org {
    /// `name` is unique in this file. `red` are the failed checks of the head, beside a passed
    /// `lint`.
    fn new(name: &'static str, red: &[&str]) -> Org {
        let gh = init().join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("state.db");
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(name, None, Some(&format!("https://github.com/o/{name}")))
            .unwrap();
        let run = w
            .upsert_run(&RunUpsert {
                task_id: "t1",
                project_slug: name,
                title: Some("T"),
                status: Some("in_use"),
                ..Default::default()
            })
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, 's1', 'code', 'fake', '', '/nonexistent/t1', 'verified')",
                [run],
            )
            .unwrap();
        let key = issue_key(&w, Role::Worker, "w-t1", Some(run), None).unwrap();
        let door = Door::new(
            StateWriter::open(&db).unwrap(),
            Arc::new(Stub::new()),
            "fake".into(),
        );
        let org = Org {
            _tmp: tmp,
            name,
            gh,
            w,
            door,
            key,
        };
        let check = |name: &str, conclusion: &str| {
            json!({"name": name, "status": "completed", "conclusion": conclusion, "id": 2,
                   "node": node(name), "app": "other-ci", "url": link(), "suite": 1})
            .to_string()
        };
        let mut lines = vec![check("lint", "success")];
        lines.extend(red.iter().map(|n| check(n, "failure")));
        org.answer("checks", &lines.join("\n"));
        org.answer("state", &org.state("OPEN", "main").to_string());
        org.rules(&["deletion", "merge_queue"]);
        prwatch::register(&org.w, "pr_opened", "t1", &org.repo(), PR, HEAD).unwrap();
        org
    }

    fn repo(&self) -> String {
        format!("o/{}", self.name)
    }

    fn answer(&self, file: &str, text: &str) {
        // Put in place whole: a poller may be reading it.
        let new = self.gh.join(format!("{file}.new"));
        std::fs::write(&new, format!("{text}\n")).unwrap();
        std::fs::rename(&new, self.gh.join(file)).unwrap();
    }

    fn state(&self, state: &str, base: &str) -> Value {
        json!({"state": state, "mergedAt": "2026-12-21T00:00:00Z", "mergedBy": {"login": "p"},
               "headRefOid": HEAD, "mergeCommit": {"oid": "2".repeat(40)}, "title": "T",
               "mergeable": "MERGEABLE", "mergeStateStatus": "CLEAN", "isDraft": false,
               "baseRefName": base})
    }

    /// The types of the rules that apply to the default branch.
    fn rules(&self, types: &[&str]) {
        let rules: Vec<Value> = types.iter().map(|t| json!({"type": t})).collect();
        self.answer("rules", &json!(rules).to_string());
    }

    /// GitHub's answer to which checks of the head it requires of the pull request, onto `main`.
    fn says(&self, checks: &[(&str, bool)]) {
        let nodes: Vec<(String, &str, bool)> =
            checks.iter().map(|(n, r)| (node(n), *n, *r)).collect();
        self.says_all("main", &nodes, false);
    }

    /// `says`, with the base branch, the node id of each check run, and whether there are more.
    fn says_all(&self, base: &str, checks: &[(String, &str, bool)], more: bool) {
        let nodes: Vec<Value> = checks
            .iter()
            .map(|(id, n, r)| {
                json!({"__typename": "CheckRun", "id": id, "name": n, "isRequired": r})
            })
            .collect();
        let v = json!({"data": {"repository": {
            "pullRequest": {"baseRefName": base},
            "object": {"statusCheckRollup": {"contexts": {
                "pageInfo": {"hasNextPage": more}, "nodes": nodes}}}}}});
        self.answer("required", &v.to_string());
    }

    /// The default branch requires `checks`, read by makibad.
    fn requires(&self, checks: &[&str]) {
        let v = json!({"contexts": checks, "checks": []});
        self.answer("protection", &v.to_string());
        self.read_required(true);
    }

    /// Passes of the required-checks read until a new one that is `ok` or not is recorded.
    fn read_required(&self, ok: bool) {
        let count = || {
            self.count(&format!(
                "SELECT count(*) FROM events WHERE kind = 'required_checks_read'
                   AND json_extract(payload_json, '$.ok') = {}",
                ok as i64
            ))
        };
        let (before, mut rc) = (count(), RequiredChecks::from_env());
        self.until("the read of the required checks", || {
            rc.pass(&self.w).unwrap();
            count() > before
        });
    }

    /// Passes of the PR watch until an event of `kind` is recorded whose payload holds `text`.
    fn watch_until(&self, kind: &str, text: &str) {
        let mut watch = PrWatch::from_env();
        self.until(kind, || {
            watch.pass(&self.w).unwrap();
            self.count(&format!(
                "SELECT count(*) FROM events WHERE kind = '{kind}'
                   AND instr(payload_json, '{text}') > 0"
            )) > 0
        });
    }

    /// The failed result of the head, written by the PR watch.
    fn fail(&self) {
        self.watch_until("ci_completed", "failed");
    }

    fn until(&self, what: &str, mut done: impl FnMut() -> bool) {
        let cap = Instant::now() + Duration::from_secs(60);
        while !done() {
            assert!(Instant::now() < cap, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn count(&self, sql: &str) -> i64 {
        self.w.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn report(&self) -> Response {
        let args = json!({"task": "t1", "state": "done",
                          "text": format!("Done: the change is committed at {HEAD}"),
                          "lessons": "Lessons: none matched"});
        self.door
            .handle(Some(&self.key), "report", args, None, true)
    }

    /// The report is taken; the text the secretary gets.
    fn taken(&self) -> String {
        let r = self.report();
        assert!(r.is_ok(), "{r:?}");
        self.w
            .conn()
            .query_row(
                "SELECT body FROM messages WHERE kind = 'report_done' AND recipient = 'secretary'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    /// The report is refused with `why` among its words, and nothing is stored.
    fn refused(&self, why: &str) {
        let e = self.report().unwrap_err();
        assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
        assert!(e.message.contains(&HEAD[..12]), "{e:?}");
        assert!(e.message.contains(why), "{e:?}");
        assert_eq!(
            self.count("SELECT count(*) FROM events WHERE kind = 'worker_reported'"),
            0
        );
    }
}

const UNSURE: &str = "cannot tell whether the base branch requires `macos`";

#[test]
fn a_red_check_the_base_does_not_require_is_named_in_the_report_it_does_not_refuse() {
    let org = Org::new("unrequired", &["macos"]);
    org.says(&[("lint", true), ("macos", false)]);
    org.requires(&["lint"]);
    org.fail();
    let body = org.taken();
    assert!(body.contains("`macos`"), "{body}");
    assert!(body.contains(&link()), "{body}");
}

#[test]
fn a_red_required_check_refuses_the_report_beside_one_that_is_not_required() {
    let org = Org::new("required", &["macos", "tests"]);
    org.says(&[("lint", true), ("macos", false), ("tests", true)]);
    org.requires(&["lint", "tests"]);
    org.fail();
    org.refused("Required and red: `tests`.");
}

#[test]
fn a_check_only_the_read_of_the_branch_requires_refuses_the_report() {
    let org = Org::new("branch-read", &["tests"]);
    org.says(&[("lint", true), ("tests", false)]);
    org.requires(&["lint", "tests"]);
    org.fail();
    org.refused("Required and red: `tests`.");
}

#[test]
fn a_report_is_refused_when_github_does_not_say_what_it_requires() {
    let org = Org::new("no-answer", &["macos"]);
    org.requires(&["lint"]);
    org.fail();
    org.refused("cannot tell");

    let org = Org::new("more-pages", &["macos"]);
    org.says_all("main", &[(node("macos"), "macos", false)], true);
    org.requires(&["lint"]);
    org.fail();
    org.refused(UNSURE);
}

/// Two producers may give their checks one name: an answer for the other one says nothing of the
/// check that failed.
#[test]
fn an_answer_for_another_check_of_the_same_name_does_not_let_the_report_in() {
    let org = Org::new("same-name", &["macos"]);
    let other = |required| ("CR_other".to_string(), "macos", required);
    org.says_all("main", &[other(false)], false);
    org.requires(&["lint"]);
    org.fail();
    org.refused(UNSURE);

    let org = Org::new("same-name-required", &["macos"]);
    let own = (node("macos"), "macos", false);
    org.says_all("main", &[own, other(true)], false);
    org.requires(&["lint"]);
    org.fail();
    org.refused("Required and red: `macos`.");
}

/// makibad reads what the default branch requires, and no other branch.
#[test]
fn a_report_of_a_pull_request_onto_another_branch_is_refused() {
    let org = Org::new("other-base", &["macos"]);
    org.says_all("release", &[(node("macos"), "macos", false)], false);
    org.requires(&["lint"]);
    org.fail();
    org.refused(UNSURE);
}

/// The result was read for `main`; the pull request is moved onto `release` with no new result.
#[test]
fn a_report_of_a_pull_request_moved_onto_another_branch_after_its_result_is_refused() {
    let org = Org::new("moved-base", &["macos"]);
    org.says(&[("lint", true), ("macos", false)]);
    org.requires(&["lint"]);
    org.fail();
    let base = "SELECT count(*) FROM events WHERE kind = 'ci_completed'
                  AND json_extract(payload_json, '$.failed_checks.base') = 'main'";
    assert_eq!(org.count(base), 1);
    org.answer("state", &org.state("OPEN", "release").to_string());
    org.watch_until("pr_base_read", "release");
    org.refused(UNSURE);
    org.answer("state", &org.state("OPEN", "main").to_string());
    let reads = "SELECT count(*) FROM events WHERE kind = 'pr_base_read'";
    let before = org.count(reads);
    let mut watch = PrWatch::from_env();
    org.until("the base moved back", || {
        watch.pass(&org.w).unwrap();
        org.count(reads) > before
    });
    org.taken();
}

#[test]
fn a_report_is_refused_until_the_branchs_required_checks_are_known() {
    let org = Org::new("not-read", &["macos"]);
    org.says(&[("lint", true), ("macos", false)]);
    org.fail();
    org.refused(UNSURE);
    // A branch that requires nothing tells no check that matters from one that does not.
    org.requires(&[]);
    org.refused(UNSURE);
    // A rule that requires checks the read does not name.
    org.rules(&["deletion", "workflows"]);
    org.requires(&["lint"]);
    org.refused(UNSURE);
    // A protection GitHub hides, beside a check a ruleset requires.
    let rule = json!([{"type": "required_status_checks",
                       "parameters": {"required_status_checks": [{"context": "lint"}]}}]);
    org.answer("rules", &rule.to_string());
    org.answer("protection.hidden", "");
    org.read_required(true);
    org.refused(UNSURE);
    std::fs::remove_file(org.gh.join("protection.hidden")).unwrap();
    // A read that failed after a good one: what is required now is not known.
    org.requires(&["lint"]);
    std::fs::remove_file(org.gh.join("protection")).unwrap();
    org.read_required(false);
    org.refused(UNSURE);
    org.requires(&["lint"]);
    org.taken();
}

#[test]
fn a_report_whose_pull_request_merged_is_taken_with_a_required_check_red() {
    let org = Org::new("merged", &["tests"]);
    org.says(&[("lint", true), ("tests", true)]);
    org.requires(&["lint", "tests"]);
    org.fail();
    org.refused("CI failed");
    org.answer("state", &org.state("MERGED", "main").to_string());
    org.watch_until("pr_merged", HEAD);
    org.taken();
}
