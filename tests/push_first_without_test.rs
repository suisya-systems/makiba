//! Issue 1487 (follow-up of Issue 1476): the first push of a code task's branch is refused while
//! the branch lacks a test placed first, so that the worker can still put its commits in order.
//! Nothing reaches origin, and the secretary's notice says why and what to do.
//!
//! - Under merge_approval_mode `acceptance`, a branch that declares no test and changes a file a
//!   test could cover is refused; documents, tests, `.github/`, listed manifests and lock files,
//!   and a refactor-only change its diff review checked are not. Under `human` none is.
//! - Under either mode, a branch whose declaring commit is not its first is refused.
//! - A project whose base has no workflow triggered by pull_request, and a branch already at
//!   origin, are let through. What counts as origin is where the push goes.
//!
//! `makibad` runs as a process of its own (tests/common/makibad.rs) on the stand-in base, with the
//! mode set on it; the project's clone has a local bare origin, and the secretary's tool is a door
//! on the same `state.db` in this process. Several branches of one case use one organization: the
//! worktree is set back to the base and the branch removed from origin between them. No network
//! and no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate::MODE_ENV;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A hang watchdog.
const WAIT: Duration = Duration::from_secs(60);
const TASK: &str = "t";
const BRANCH: &str = "makiba/t";

/// Every call fails: neither verb reads a pull request from GitHub.
const STAND_IN: &str = "#!/bin/sh\necho \"unexpected call: $*\" >&2\nexit 1\n";

const CI: &str = "name: ci\non: pull_request\njobs: {}\n";
const CODE: (&str, &str) = ("src/lib.rs", "pub fn f() -> u8 {\n    1\n}\n");
const TEST: (&str, &str) = ("tests/f.rs", "#[test]\nfn f() {}\n");
const DECLARES: &str = "the test\n\nAcceptance-Test: tests/f.rs";
const REFACTOR: &str = "tidy f\n\nRefactor-Only: f is written otherwise";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The commit the task's branch names in the bare repository `repo`, if it is there.
fn branch_in(repo: &Path) -> Option<String> {
    let full = format!("refs/heads/{BRANCH}");
    let out = git(repo, &["for-each-ref", "--format=%(objectname)", &full]);
    (!out.is_empty()).then_some(out)
}

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A running `makibad` with the project `p` and the code run `t`, whose worktree is on `BRANCH`,
/// made from `main`.
struct Org {
    _makibad: Process,
    _dir: tempfile::TempDir,
    state_db: PathBuf,
    clone: PathBuf,
    origin: PathBuf,
    worktree: PathBuf,
    /// The base the next branch starts from: `main` at origin.
    base: String,
    door: Door,
    secretary: String,
}

/// An organization under `mode`, whose `main` holds the workflow file `ci`, when there is one.
fn org(mode: &str, ci: Option<&str>) -> Org {
    let dir = common::exe::private_folder("push-first");
    let root = std::fs::canonicalize(dir.path()).unwrap();
    for d in ["repos/p", "workers/p", "docs", "state", "key"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let gh = root.join("gh");
    common::exe::write(&gh, STAND_IN);
    let (clone, origin) = (root.join("repos/p"), root.join("origin.git"));
    git(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
    git(&clone, &["init", "-q", "-b", "main"]);
    let mut files = vec![("src/lib.rs", "pub fn f() {}\n"), ("README.md", "p\n")];
    files.extend(ci.map(|t| (".github/workflows/ci.yml", t)));
    let base = commit_in(&clone, "first", &files);
    git(
        &clone,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    git(&clone, &["push", "-q", "origin", "main"]);
    let state = root.join("state");
    let worktree = root.join("workers/p").join(TASK);
    makiba::daemon::run_repo::create(
        &clone,
        &makiba::daemon::run_repo::dir(&state.join("settings"), TASK),
        &worktree,
        BRANCH,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let state_db = state.join("state.db");
    let w = StateWriter::open(&state_db).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: TASK,
            project_slug: "p",
            status: Some("in_use"),
            branch: Some(BRANCH),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 't-s1', 'code', 'fake', 'the brief', ?2, 'verified')",
            params![run, worktree.to_string_lossy()],
        )
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let process = Process(
        makibad::daemon(&root)
            .env("MAKIBA_STATE_DIR", &state)
            .env("MAKIBA_DOOR", "none")
            .env("MAKIBA_PORT", "0")
            .env("MAKIBA_PERSON_KEY", root.join("key/person.key"))
            .env("MAKIBA_BASE", "stub")
            .env("MAKIBA_GH", &gh)
            .env("MAKIBA_WORKERS_DIR", root.join("workers"))
            .env("MAKIBA_REPOS_DIR", root.join("repos"))
            .env("MAKIBA_DOCS_DIR", root.join("docs"))
            .env(MODE_ENV, mode)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let o = Org {
        _makibad: process,
        _dir: dir,
        state_db,
        clone,
        origin,
        worktree,
        base,
        door: Door::new(w, Arc::new(Stub::new()), "fake".into()),
        secretary,
    };
    // `base_resynced` is written last, so the door's writes cannot race makibad's start.
    o.until("makibad's first Resync", || {
        (o.count("base_resynced") > 0).then_some(())
    });
    o
}

/// Write `files` under `dir`, then commit them with `message`; the new commit's id.
fn commit_in(dir: &Path, message: &str, files: &[(&str, &str)]) -> String {
    for (path, text) in files {
        let dest = dir.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, text).unwrap();
        git(dir, &["add", path]);
    }
    git(dir, &["commit", "-q", "-m", message]);
    git(dir, &["rev-parse", "HEAD"])
}

impl Org {
    fn conn(&self) -> Connection {
        Connection::open_with_flags(&self.state_db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    /// The events of `kind`; none while the database cannot be read.
    fn count(&self, kind: &str) -> i64 {
        self.conn()
            .query_row("SELECT count(*) FROM events WHERE kind = ?1", [kind], |r| {
                r.get(0)
            })
            .unwrap_or(0)
    }

    fn until<T>(&self, what: &str, read: impl Fn() -> Option<T>) -> T {
        let end = Instant::now() + WAIT;
        loop {
            if let Some(v) = read() {
                return v;
            }
            assert!(Instant::now() < end, "{what}: not within {WAIT:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn commit(&self, message: &str, files: &[(&str, &str)]) -> String {
        commit_in(&self.worktree, message, files)
    }

    /// The worktree back at the base, and the branch not at origin.
    fn fresh(&self) {
        git(&self.worktree, &["reset", "-q", "--hard", &self.base]);
        if branch_in(&self.origin).is_some() {
            let full = format!("refs/heads/{BRANCH}");
            git(&self.origin, &["update-ref", "-d", &full]);
        }
    }

    /// `main` at origin gains a commit with `files`; the worktree is left at the base it was at.
    fn move_base(&mut self, files: &[(&str, &str)]) {
        let was = git(&self.worktree, &["rev-parse", "HEAD"]);
        git(&self.worktree, &["reset", "-q", "--hard", &self.base]);
        self.base = self.commit("the base moves", files);
        let origin = self.origin.to_string_lossy().into_owned();
        git(
            &self.worktree,
            &["push", "-q", &origin, "HEAD:refs/heads/main"],
        );
        git(&self.worktree, &["reset", "-q", "--hard", &was]);
    }

    /// The last diff review of the task's worker: passed, of `head`, asked to check a refactor-only
    /// claim, with `blockers` found.
    fn reviewed(&self, head: &str, blockers: i64) {
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
            "head": head, "refactor_claimed": true,
            "findings": {"blocker": blockers, "major": 0, "minor": 0}});
        StateWriter::open(&self.state_db)
            .unwrap()
            .conn()
            .execute(
                "INSERT INTO commands (actor, verb, status, result_json)
                 VALUES (?1, 'review', 'done', ?2)",
                params![
                    makiba::spec::worker_agent_id(TASK),
                    json!({"result": answer}).to_string()
                ],
            )
            .unwrap();
    }

    /// `verb` as the secretary's tool; how makibad finished it.
    fn run(&self, verb: &str, args: serde_json::Value) -> String {
        let r = self
            .door
            .handle(Some(&self.secretary), verb, args, None, true);
        assert!(r.is_ok(), "{verb}: {r:?}");
        self.until(verb, || {
            self.conn()
                .query_row(
                    "SELECT status FROM commands WHERE verb = ?1 ORDER BY id DESC LIMIT 1",
                    [verb],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .unwrap_or(None)
                .filter(|s| s != "accepted")
        })
    }

    /// The last notice to the secretary about the run.
    fn notice(&self) -> String {
        self.conn()
            .query_row(
                "SELECT m.body FROM messages m JOIN runs r ON r.id = m.run_id
                 WHERE m.kind = 'notice' AND m.sender = 'makibad'
                   AND m.recipient = 'secretary' AND r.task_id = ?1 ORDER BY m.id DESC LIMIT 1",
                [TASK],
                |r| r.get(0),
            )
            .unwrap_or_default()
    }

    /// The push of the worktree's head goes.
    fn goes(&self, case: &str) {
        let head = git(&self.worktree, &["rev-parse", "HEAD"]);
        let status = self.run("push", json!({"task": TASK}));
        assert_eq!(status, "done", "{case}: {}", self.notice());
        assert_eq!(branch_in(&self.origin), Some(head), "{case}");
    }

    /// The push of the worktree's head is held: nothing is at origin or recorded as pushed. The
    /// notice names `words`, what to do and the Issue.
    fn held(&self, case: &str, words: &[&str]) {
        let pushed = self.count("branch_pushed");
        assert_eq!(branch_in(&self.origin), None, "{case}: a first push");
        let status = self.run("push", json!({"task": TASK}));
        let why = self.notice();
        assert_eq!(status, "failed", "{case}: {why}");
        assert_eq!(branch_in(&self.origin), None, "{case}");
        assert_eq!(self.count("branch_pushed"), pushed, "{case}");
        for w in words.iter().chain(&["Test first", "Issue 1487"]) {
            assert!(why.contains(w), "{case}: the notice names {w:?}: {why}");
        }
        assert!(!why.contains("own git"), "{case}: {why}");
    }
}

/// 1. The case seen: the code and the test in one commit that declares nothing. Held; put in order
///    in the same worktree, the test commit goes.
#[test]
fn a_first_push_that_declares_no_test_is_held_and_can_be_mended() {
    let o = org("acceptance", Some(CI));
    o.commit("f, with its test", &[CODE, TEST]);
    o.held("undeclared", &["declares no acceptance test", "src/lib.rs"]);
    git(&o.worktree, &["reset", "-q", "--soft", "HEAD~1"]);
    git(&o.worktree, &["reset", "-q", "--", "src/lib.rs"]);
    git(&o.worktree, &["checkout", "-q", "--", "src/lib.rs"]);
    o.commit(DECLARES, &[]);
    o.goes("mended");
}

/// 2. The test declared after the code: the gate refuses it under either mode.
#[test]
fn a_first_push_whose_test_commit_is_not_first_is_held_under_either_mode() {
    for mode in ["acceptance", "human"] {
        let o = org(mode, Some(CI));
        o.commit("f", &[CODE]);
        let m = o.commit(DECLARES, &[TEST]);
        o.held(mode, &["must be the first commit", &m[..12]]);
    }
}

/// 3 and 9. Changes that no test can be expected to cover.
#[test]
fn changes_that_need_no_test_go() {
    let o = org("acceptance", Some(CI));
    let cases: [(&str, &[(&str, &str)]); 6] = [
        ("documents", &[("README.md", "x\n"), ("docs/a.txt", "x\n")]),
        ("tests", &[TEST]),
        (".github", &[(".github/workflows/ci.yml", "on: push\n")]),
        ("manifests", &[("Cargo.toml", "x\n"), ("Cargo.lock", "x\n")]),
        (
            "a version bump",
            &[
                ("Cargo.toml", "x\n"),
                ("Cargo.lock", "x\n"),
                ("docs/installing.md", "x\n"),
                TEST,
            ],
        ),
        (
            "every listed name",
            &[
                ("Cargo.toml", "x\n"),
                ("Cargo.lock", "x\n"),
                ("rust-toolchain", "x\n"),
                ("rust-toolchain.toml", "x\n"),
                ("package.json", "x\n"),
                ("package-lock.json", "x\n"),
                ("yarn.lock", "x\n"),
                ("web/pnpm-lock.yaml", "x\n"),
                ("pyproject.toml", "x\n"),
                ("requirements.txt", "x\n"),
                ("poetry.lock", "x\n"),
                ("uv.lock", "x\n"),
                ("go.mod", "x\n"),
                ("go.sum", "x\n"),
            ],
        ),
    ];
    for (case, files) in cases {
        o.fresh();
        o.commit(case, files);
        o.goes(case);
    }
}

/// 10. What is not on the list is held, and named.
#[test]
fn other_files_are_held_and_named() {
    let o = org("acceptance", Some(CI));
    for (case, file) in [
        ("an unlisted manifest", "Gemfile"),
        ("build code", "build.rs"),
        ("a name that holds a listed one", "src/Cargo.toml.rs"),
        ("a folder that holds a listed one", "go.mod.d/x"),
        ("a folder named as another's start", "docsite/x"),
    ] {
        o.fresh();
        o.commit(case, &[("Cargo.toml", "x\n"), (file, "x\n")]);
        o.held(case, &["declares no acceptance test", file]);
    }
}

/// 4. A refactor-only change goes once the diff review that was asked to check it passed at this
///    head, or before clean merges of the base.
#[test]
fn a_refactor_only_change_goes_once_its_review_checked_it() {
    let mut o = org("acceptance", Some(CI));
    let words = ["declares no acceptance test", "src/lib.rs"];
    let first = o.commit(REFACTOR, &[CODE]);
    o.held("no review", &words);
    o.reviewed(&first, 1);
    o.held("a blocker", &words);
    o.reviewed(&first, 0);
    o.commit("more", &[("src/lib.rs", "pub fn f() -> u8 {\n    2\n}\n")]);
    o.held("a review of an earlier head", &words);

    o.fresh();
    let head = o.commit(REFACTOR, &[CODE]);
    o.reviewed(&head, 0);
    o.goes("reviewed");

    o.fresh();
    let head = o.commit("no claim", &[CODE]);
    o.reviewed(&head, 0);
    o.held("no trailer", &words);

    o.fresh();
    let head = o.commit(REFACTOR, &[CODE, (".github/x", "x\n")]);
    o.reviewed(&head, 0);
    o.held(".github too", &words);

    o.fresh();
    let head = o.commit(REFACTOR, &[CODE]);
    o.reviewed(&head, 0);
    o.move_base(&[("src/other.rs", "\n")]);
    git(&o.worktree, &["merge", "-q", "--no-ff", "-m", "m", &o.base]);
    o.goes("a clean merge of the base after the review");
}

/// 5. Under `human` the person's key lands a change with no declared test: not held.
#[test]
fn under_human_a_change_with_no_test_goes() {
    let o = org("human", Some(CI));
    o.commit("f, with its test", &[CODE, TEST]);
    o.goes("human");
}

/// 6. Only a base with a workflow triggered by pull_request holds a branch.
#[test]
fn only_a_base_whose_ci_runs_on_pull_requests_holds() {
    let mut o = org("acceptance", None);
    o.commit("f", &[CODE]);
    o.goes("no workflow");
    let cases = [
        (
            "the word elsewhere",
            "# on: pull_request\nname: pull_request\non:\n  push: # pull_request:\n  \
             pull_request_target:\n  workflow_dispatch:\n    inputs:\n      pull_request:\n        \
             type: string\njobs:\n  a:\n    steps:\n      - name: pull_request\n",
            false,
        ),
        ("another scalar", "on: push\njobs: {}\n", false),
        ("another list", "on: [push, pull_request_target]\n", false),
        ("scalar", "on: pull_request\njobs: {}\n", true),
        ("list", "\"on\": [push, pull_request] # both\n", true),
        (
            "block",
            "'on':\n  push:\n    branches: [main]\n\n  # and\n  pull_request:\njobs: {}\n",
            true,
        ),
        ("block list", "on:\n  - push\n  - pull_request\n", true),
    ];
    for (case, ci, holds) in cases {
        o.fresh();
        o.move_base(&[(".github/workflows/ci.yml", ci)]);
        o.fresh();
        o.commit("f", &[CODE]);
        if holds {
            o.held(case, &["declares no acceptance test"]);
        } else {
            o.goes(case);
        }
    }
    o.fresh();
    o.move_base(&[
        (".github/workflows/ci.yml", "on: push\n"),
        (".github/workflows/b.yaml", CI),
    ]);
    o.fresh();
    o.commit("f", &[CODE]);
    o.held("a second file, .yaml", &["declares no acceptance test"]);
}

/// 7. A branch already at origin keeps the commits it has: not a first push.
#[test]
fn a_branch_already_at_origin_goes() {
    let o = org("acceptance", Some(CI));
    o.commit("f", &[CODE]);
    let origin = o.origin.to_string_lossy().into_owned();
    let to = format!("HEAD:refs/heads/{BRANCH}");
    git(&o.worktree, &["push", "-q", &origin, &to]);
    o.commit("g", &[("src/g.rs", "\n")]);
    o.goes("a second push");
}

/// 8. With a push URL of its own, the branch at the URL it is fetched from is no push yet.
#[test]
fn the_first_push_is_judged_where_the_push_goes() {
    let mut o = org("acceptance", Some(CI));
    let other = o.origin.with_file_name("other.git");
    git(
        o.origin.parent().unwrap(),
        &["clone", "-q", "--bare", "origin.git", "other.git"],
    );
    let url = other.to_string_lossy().into_owned();
    git(&o.clone, &["remote", "set-url", "--push", "origin", &url]);
    o.commit("f", &[CODE]);
    let origin = o.origin.to_string_lossy().into_owned();
    let to = format!("HEAD:refs/heads/{BRANCH}");
    git(&o.worktree, &["push", "-q", &origin, &to]);
    o.move_base(&[("src/other.rs", "\n")]);
    for (verb, args) in [
        ("push", json!({"task": TASK})),
        ("update", json!({"task": TASK, "base": "main"})),
    ] {
        let status = o.run(verb, args);
        let why = o.notice();
        assert_eq!(status, "failed", "{verb}: {why}");
        assert!(why.contains("Issue 1487"), "{verb}: {why}");
        assert_eq!(branch_in(&other), None, "{verb}");
    }
}
