//! Issue 2274 (follow-up of Issue 2259): what counts as a test is `gate::is_test` for the first
//! push's test check (line L-K9, Issue 1487) and for queue readiness's "a landing added or changed
//! a test" (Issue 567), not a `tests/` prefix of their own.
//!
//! - A Go branch whose only change is `pkg/a_test.go`, and a TypeScript branch whose only change is
//!   `src/a.test.ts`, go at their first push under `acceptance` while CI runs on pull requests. A
//!   branch that changes `pkg/a.go` is still held.
//! - A head that changes a check is not ready after a landing that added `pkg/b_test.go`; a head
//!   that changes no check is.
//!
//! The push: `makibad` runs as a process of its own (tests/common/makibad.rs) on the stand-in base
//! under merge_approval_mode `acceptance`; the project's clone has a local bare origin whose `main`
//! holds a workflow run on pull requests, and the secretary's tool is a door on the same
//! `state.db` in this process. The readiness read runs `ready::read` on a clone with a local bare
//! origin. No network and no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::gate::MODE_ENV;
use makiba::daemon::ready::{self, Reading};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// A hang watchdog.
const WAIT: Duration = Duration::from_secs(60);
const TASK: &str = "t";
const BRANCH: &str = "makiba/t";

/// Every call fails: the push verb reads no pull request from GitHub.
const STAND_IN: &str = "#!/bin/sh\necho \"unexpected call: $*\" >&2\nexit 1\n";

const CI: &str = "name: ci\non: pull_request\njobs: {}\n";
const GO_MOD: &str = "module example.com/p\n\ngo 1.22\n";
const GO_CODE: &str = "package a\n\nfunc F() int { return 1 }\n";
const GO_TEST: &str = "package a\n\nimport \"testing\"\n\nfunc TestF(t *testing.T) {\n\tif F() != 1 {\n\t\tt.Fatal(\"F\")\n\t}\n}\n";
const TS_TEST: &str = "import { f } from \"./a\";\n\ntest(\"f\", () => expect(f()).toBe(1));\n";

/// The words of the refusal of a branch that declares no acceptance test.
const GENERIC: &str = "declares no acceptance test";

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

/// The commit `branch` names in the bare repository `repo`, if it is there.
fn branch_in(repo: &Path, branch: &str) -> Option<String> {
    let full = format!("refs/heads/{branch}");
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
    origin: PathBuf,
    worktree: PathBuf,
    base: String,
    door: Door,
    secretary: String,
}

/// An organization under `acceptance`, whose Go project's `main` runs CI on pull requests.
fn org() -> Org {
    let dir = common::exe::private_folder("test-files-one-rule");
    let root = std::fs::canonicalize(dir.path()).unwrap();
    for d in ["repos/p", "workers/p", "docs", "state", "key"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let gh = root.join("gh");
    common::exe::write(&gh, STAND_IN);
    let (clone, origin) = (root.join("repos/p"), root.join("origin.git"));
    git(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
    git(&clone, &["init", "-q", "-b", "main"]);
    let base = commit_in(
        &clone,
        "first",
        &[
            ("go.mod", GO_MOD),
            ("pkg/a.go", GO_CODE),
            ("README.md", "p\n"),
            (".github/workflows/ci.yml", CI),
        ],
    );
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
            .env(MODE_ENV, "acceptance")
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
        if branch_in(&self.origin, BRANCH).is_some() {
            let full = format!("refs/heads/{BRANCH}");
            git(&self.origin, &["update-ref", "-d", &full]);
        }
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

    /// The first push of the worktree's head goes: it is at origin.
    fn goes(&self, case: &str) {
        assert_eq!(
            branch_in(&self.origin, BRANCH),
            None,
            "{case}: a first push"
        );
        let head = git(&self.worktree, &["rev-parse", "HEAD"]);
        let status = self.run("push", json!({"task": TASK}));
        assert_eq!(status, "done", "{case}: {}", self.notice());
        assert_eq!(branch_in(&self.origin, BRANCH), Some(head), "{case}");
    }

    /// The first push of the worktree's head is held for lacking a test placed first, naming
    /// `file`: nothing is at origin.
    fn held(&self, case: &str, file: &str) {
        assert_eq!(
            branch_in(&self.origin, BRANCH),
            None,
            "{case}: a first push"
        );
        let status = self.run("push", json!({"task": TASK}));
        let why = self.notice();
        assert_eq!(status, "failed", "{case}: {why}");
        assert_eq!(branch_in(&self.origin, BRANCH), None, "{case}");
        for w in [GENERIC, file, "Issue 1487"] {
            assert!(why.contains(w), "{case}: the notice names {w:?}: {why}");
        }
    }
}

#[test]
fn a_test_only_branch_of_another_language_goes_at_its_first_push() {
    let o = org();

    // The control: a change of Go code with no test placed first is still held.
    o.commit(
        "change a",
        &[("pkg/a.go", "package a\n\nfunc F() int { return 2 }\n")],
    );
    o.held("Go code", "pkg/a.go");

    // A Go test alone, by its language's own name, outside `tests/`.
    o.fresh();
    o.commit("test a", &[("pkg/a_test.go", GO_TEST)]);
    o.goes("a Go test alone");

    // A TypeScript test alone, beside the code it tests.
    o.fresh();
    o.commit("test a in ts", &[("src/a.test.ts", TS_TEST)]);
    o.goes("a TypeScript test alone");
}

/// A clone with a local bare origin, its `main` at a first commit of Go code and a workflow.
fn ready_world() -> (tempfile::TempDir, PathBuf) {
    let dir = common::exe::private_folder("test-files-one-rule-ready");
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let clone = root.join("clone");
    std::fs::create_dir_all(&clone).unwrap();
    git(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
    git(&clone, &["init", "-q", "-b", "main"]);
    commit_in(
        &clone,
        "first",
        &[
            ("go.mod", GO_MOD),
            ("pkg/a.go", GO_CODE),
            (".github/workflows/ci.yml", CI),
        ],
    );
    let origin = root.join("origin.git");
    git(
        &clone,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    git(&clone, &["push", "-q", "origin", "main"]);
    (dir, clone)
}

/// The landings `ready::read` finds for `branch` at `head` against `main`, read whole.
fn landings(clone: &Path, task: &str, branch: &str, head: &str) -> Vec<ready::Landing> {
    let cancel = AtomicBool::new(false);
    match ready::read(clone, task, "main", branch, head, None, &cancel).unwrap() {
        Reading::Read { landings, .. } => landings,
        other => panic!("{branch}: not read: {other:?}"),
    }
}

#[test]
fn a_landed_go_test_makes_a_check_changing_head_not_ready() {
    let (_dir, clone) = ready_world();

    // A head that changes a check (a workflow), and one that changes only code.
    git(&clone, &["switch", "-q", "-c", "makiba/r"]);
    let checks = commit_in(
        &clone,
        "ci",
        &[(
            ".github/workflows/ci.yml",
            "name: ci\non: [pull_request]\njobs: {}\n",
        )],
    );
    git(&clone, &["push", "-q", "origin", "makiba/r"]);
    git(&clone, &["switch", "-q", "main"]);
    git(&clone, &["switch", "-q", "-c", "makiba/c"]);
    let code = commit_in(
        &clone,
        "code",
        &[("pkg/a.go", "package a\n\nfunc F() int { return 3 }\n")],
    );
    git(&clone, &["push", "-q", "origin", "makiba/c"]);

    // A landing on the base that adds a Go test, by its language's own name.
    git(&clone, &["switch", "-q", "main"]);
    let landed = commit_in(&clone, "test b", &[("pkg/b_test.go", GO_TEST)]);
    git(&clone, &["push", "-q", "origin", "main"]);

    let found = landings(&clone, "r", "makiba/r", &checks);
    assert_eq!(
        found,
        vec![ready::Landing {
            sha: landed.clone(),
            paths: vec!["pkg/b_test.go".to_string()],
        }],
        "a head that changes a check is not ready after a landed Go test"
    );

    // A head that changes no check: a landed test does not count for it.
    assert_eq!(landings(&clone, "c", "makiba/c", &code), vec![]);
}
