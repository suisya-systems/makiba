//! Issue 1911: what a repository without CI is told and what the flow does agree.
//!
//! `setup.no_ci` (said by `makiba setup` and by the first registration's notice) promised that "a
//! second reader reads each change". Nothing holds a review there for a change to documents only:
//! the gate takes a docs-only head's review as not required, and a worker's done report is never
//! refused for want of one. The words now name the reader for changes to code only and say that a
//! change to documents only need not be read (Issue 1920) (t1). t2 is the Issue's case: a repository without CI, a
//! one-line README change whose done report had no diff review, and the merge request that
//! follows, which comes to the person with the no-CI warning alone, under both modes.
//!
//! t2's world is that of `tests/gate_without_ci.rs` (helpers copied, as that file copied them
//! from `tests/gate_without_test.rs`): the door on real git repositories, `gh` a stand-in script,
//! each case in a child process of this test binary with the mode set. The Japanese is written as
//! escapes: tools/check_language.py allows none here.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::screen::Words;
use makiba::spec::{DoorError, Role};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Once, OnceLock};

const EN: &str = "makiba found no CI in this repository, so each change waits for your yes. A second reader reads each change to code; a change to documents only need not be read. A code change no reader passed comes to you with a warning, or under the merge mode acceptance you merge it on GitHub yourself. You can ask makiba to add CI.";
const JA: &str = "\u{3053}\u{306e}\u{30ea}\u{30dd}\u{30b8}\u{30c8}\u{30ea}\u{306b}\u{306f} CI \u{304c}\u{898b}\u{3064}\u{304b}\u{308a}\u{307e}\u{305b}\u{3093}\u{3067}\u{3057}\u{305f}\u{3002}\u{5909}\u{66f4}\u{306f}\u{6bce}\u{56de}\u{3001}\u{3042}\u{306a}\u{305f}\u{304c}\u{300c}\u{306f}\u{3044}\u{300d}\u{3068}\u{7b54}\u{3048}\u{3066}\u{304b}\u{3089}\u{53d6}\u{308a}\u{8fbc}\u{307f}\u{307e}\u{3059}\u{3002}\u{30b3}\u{30fc}\u{30c9}\u{306e}\u{5909}\u{66f4}\u{306f}\u{5225}\u{306e} AI \u{304c}\u{78ba}\u{8a8d}\u{3057}\u{307e}\u{3059}\u{304c}\u{3001}\u{6587}\u{66f8}\u{3060}\u{3051}\u{306e}\u{5909}\u{66f4}\u{306b}\u{306f}\u{3001}\u{3053}\u{306e}\u{78ba}\u{8a8d}\u{306f}\u{5fc5}\u{9808}\u{3067}\u{306f}\u{3042}\u{308a}\u{307e}\u{305b}\u{3093}\u{3002}\u{78ba}\u{8a8d}\u{3092}\u{901a}\u{3063}\u{3066}\u{3044}\u{306a}\u{3044}\u{30b3}\u{30fc}\u{30c9}\u{306e}\u{5909}\u{66f4}\u{306f}\u{3001}\u{8b66}\u{544a}\u{3092}\u{4ed8}\u{3051}\u{3066}\u{3042}\u{306a}\u{305f}\u{306b}\u{5c4a}\u{304d}\u{307e}\u{3059}\u{3002}\u{30de}\u{30fc}\u{30b8}\u{627f}\u{8a8d}\u{30e2}\u{30fc}\u{30c9}\u{304c} acceptance \u{306a}\u{3089}\u{3001}GitHub \u{3067}\u{3042}\u{306a}\u{305f}\u{304c}\u{53d6}\u{308a}\u{8fbc}\u{307f}\u{307e}\u{3059}\u{3002}CI \u{306e}\u{8ffd}\u{52a0}\u{306f} makiba \u{306b}\u{983c}\u{3081}\u{307e}\u{3059}\u{3002}";

const WARNING: &str = "this repository has no CI: nothing but the worker has run this change";
const NO_CHECKS: &str = "no_checks: the head has no check runs and no statuses";
const CODE: &str = "def add(a, b):\n    return a + b\n";

// ---- t1. the words ------------------------------------------------------------------------------

#[test]
fn the_no_ci_words_name_the_reader_for_code_only() {
    assert_eq!(Words::new("en").get("setup.no_ci"), EN);
    assert_eq!(Words::new("ja").get("setup.no_ci"), JA);
}

// ---- t2. the gate's world -----------------------------------------------------------------------

/// The stand-in for `gh`: `pr view <n> --repo o/<name> ...` prints `view.<n>`; `api --paginate
/// <endpoint> --jq ...` prints `<sha>.check-runs`, `<sha>.status` or `<sha>.runs`, or nothing.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = "pr" ] && [ "$2" = "view" ]; then
  name=${5#*/}; cat "$FAKE_GH_DIR/$name/view.$3"; exit 0
fi
ep="$3"; path=${ep#repos/}; rest=${path#*/}; name=${rest%%/*}; dir="$FAKE_GH_DIR/$name"
case "$ep" in
  */check-runs*) kind=check-runs; oid=${ep#*/commits/}; oid=${oid%%/*} ;;
  */status\?*) kind=status; oid=${ep#*/commits/}; oid=${oid%%/*} ;;
  */actions/runs*) kind=runs; oid=${ep#*head_sha=}; oid=${oid%%&*} ;;
  *) echo "unexpected call: $*" >&2; exit 2 ;;
esac
if [ -e "$dir/$oid.$kind" ]; then cat "$dir/$oid.$kind"; fi
exit 0
"#;

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static INIT: Once = Once::new();

/// The stand-in's folder and the repositories folder. The environment is set once.
fn init() -> PathBuf {
    INIT.call_once(|| {
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let script = home.path().join("gh");
        common::exe::write(&script, STAND_IN);
        std::fs::create_dir_all(home.path().join("repos")).unwrap();
        // SAFETY: set once, in the child, before the gate's door reads the environment.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("FAKE_GH_DIR", home.path());
            std::env::set_var("MAKIBA_REPOS_DIR", home.path().join("repos"));
            std::env::set_var("MAKIBA_GATE_READ_WAIT_MS", "0");
        }
    });
    HOME.get().unwrap().path().to_path_buf()
}

/// Run the calling test's body in a child of this binary with `MAKIBA_MERGE_APPROVAL_MODE` set:
/// `true` in the child (run the body), `false` in the parent once the child passed.
fn in_mode(mode: &str, test: &str) -> bool {
    if std::env::var("GATE_TEST_CHILD").is_ok() {
        assert_eq!(
            std::env::var(gate::MODE_ENV).as_deref(),
            Ok(mode),
            "the child runs in its mode"
        );
        return true;
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--test-threads=1", "--nocapture"])
        .env("GATE_TEST_CHILD", "1")
        .env(gate::MODE_ENV, mode)
        .output()
        .unwrap();
    let text =
        String::from_utf8_lossy(&out.stdout).to_string() + &String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "{test} in mode {mode} failed:\n{text}"
    );
    assert!(
        text.contains("1 passed"),
        "{test} did not run in the child:\n{text}"
    );
    false
}

fn git_in(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "init.defaultBranch=main",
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

/// One pull request's world: an origin, the project's clone, `state.db` and a door.
struct Case {
    _tmp: tempfile::TempDir,
    repo: String,
    origin: PathBuf,
    gh: PathBuf,
    db: PathBuf,
    door: Door,
    secretary: String,
}

impl Case {
    /// A repository without CI on its recorded default branch `main`, task `t1` a launched code
    /// task, and the origin on the branch `feature`.
    fn new(name: &str) -> Case {
        let home = init();
        let tmp = tempfile::tempdir().unwrap();
        let origin = tmp.path().join("origin");
        std::fs::create_dir_all(&origin).unwrap();
        git_in(&origin, &["init", "-q", "-b", "main"]);
        let gh = home.join(name);
        std::fs::create_dir_all(&gh).unwrap();
        let state = tmp.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        let db = state.join("state.db");
        let w = StateWriter::open(&db).unwrap();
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
                "INSERT OR IGNORE INTO projects (slug, display_name) VALUES (?1, ?1)",
                [name],
            )
            .unwrap();
        w.conn()
            .execute(
                "UPDATE projects SET origin_url = ?2, default_branch = 'main' WHERE slug = ?1",
                [name, &format!("https://github.com/o/{name}")],
            )
            .unwrap();
        w.conn()
            .execute(
                "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
                 VALUES (?1, 't1-s1', 'code', 'fake', 'b', '/nonexistent', 'verified')",
                [run],
            )
            .unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        let c = Case {
            _tmp: tmp,
            repo: format!("o/{name}"),
            origin,
            gh,
            db,
            door,
            secretary,
        };
        c.commit("base", &[("calc.py", CODE), ("README.md", "x\n")]);
        let clone = home.join("repos").join(name);
        assert!(!clone.exists(), "the case name {name} is used twice");
        git_in(
            &home.join("repos"),
            &["clone", "-q", c.origin.to_str().unwrap(), name],
        );
        let url = format!("https://github.com/o/{name}");
        git_in(&clone, &["remote", "set-url", "origin", &url]);
        git_in(
            &clone,
            &[
                "config",
                &format!("url.{}.insteadOf", c.origin.display()),
                &url,
            ],
        );
        c.git(&["checkout", "-q", "-b", "feature"]);
        c
    }

    fn git(&self, args: &[&str]) -> String {
        git_in(&self.origin, args)
    }

    fn commit(&self, msg: &str, files: &[(&str, &str)]) -> String {
        for (path, text) in files {
            std::fs::write(self.origin.join(path), text).unwrap();
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "-q", "-m", msg]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Publish HEAD as PR 7's head into `main`, tied to `t1` by a watch.
    fn publish(&self) -> String {
        let head = self.git(&["rev-parse", "HEAD"]);
        self.git(&["update-ref", "refs/pull/7/head", &head]);
        let view = json!({"number": 7, "url": format!("file://{}/pull/7", self.origin.display()),
                          "baseRefName": "main", "headRefOid": head, "headRefName": "feature"});
        std::fs::write(self.gh.join("view.7"), view.to_string()).unwrap();
        self.conn()
            .execute(
                "INSERT INTO pr_watches (repo, pr, head_oid, run_id) VALUES
                 (?1, 7, ?2, (SELECT id FROM runs WHERE task_id = 't1'))",
                rusqlite::params![self.repo, head],
            )
            .unwrap();
        head
    }

    /// The watch of `head` ended with no result, for `reason`.
    fn watch_failed(&self, head: &str, reason: &str) {
        let w = StateWriter::open(&self.db).unwrap();
        let payload = json!({"repo": self.repo, "pr": 7, "head_oid": head, "reason": reason});
        w.append_event(&NewEvent {
            kind: "ci_watch_failed",
            actor: Some("makibad"),
            payload: Some(&payload),
            ..Default::default()
        })
        .unwrap();
    }

    /// The secretary's `merge` request for PR 7 at `head`.
    fn request(&self, head: &str) -> Result<Value, DoorError> {
        self.door.handle(
            Some(&self.secretary),
            "merge",
            json!({"action": "request", "repo": self.repo, "pr": 7, "head": head}),
            None,
            true,
        )
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.db).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap()
    }
}

/// The Issue's case in one mode: a one-line README change, no diff review by the task's worker,
/// its watch ended `no_checks:`; the merge request answers `pending` with the no-CI warning alone,
/// and nothing is merged before the person's yes.
fn a_readme_change_comes_to_the_person(name: &str, mode: &str) {
    let c = Case::new(name);
    c.commit("one line in README", &[("README.md", "x\ny\n")]);
    let head = c.publish();
    c.watch_failed(&head, NO_CHECKS);
    assert_eq!(
        c.count("SELECT count(*) FROM commands WHERE verb = 'review'"),
        0,
        "no diff review was run"
    );
    let a = c.request(&head).unwrap_or_else(|e| panic!("merge: {e:?}"));
    assert_eq!(a["status"], json!("pending"), "{a}");
    assert_eq!(a["mode"], json!(mode), "{a}");
    assert_eq!(a["warnings"], json!([WARNING]), "{a}");
    assert_eq!(
        c.count("SELECT count(*) FROM pending WHERE kind = 'merge' AND status = 'open'"),
        1,
        "{a}"
    );
    assert_eq!(
        c.count("SELECT count(*) FROM events WHERE kind = 'merge_attempted'"),
        0,
        "{a}"
    );
}

#[test]
fn under_human_a_readme_change_without_ci_and_without_review_comes_to_the_person() {
    if !in_mode(
        "human",
        "under_human_a_readme_change_without_ci_and_without_review_comes_to_the_person",
    ) {
        return;
    }
    a_readme_change_comes_to_the_person("hreadme", "human");
}

#[test]
fn under_acceptance_a_readme_change_without_ci_and_without_review_comes_to_the_person() {
    if !in_mode(
        "acceptance",
        "under_acceptance_a_readme_change_without_ci_and_without_review_comes_to_the_person",
    ) {
        return;
    }
    a_readme_change_comes_to_the_person("areadme", "acceptance");
}
