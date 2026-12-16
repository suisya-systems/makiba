//! Issue 2230 (follow-up of Issue 2222): a `Refactor-Only:` line that stands outside the commit
//! message's last paragraph is not read by git as a trailer, so the branch declares no
//! refactor-only change. The first push's refusal (line L-K9, Issue 1487) then names that line,
//! where it stands and how to put it right, in place of the generic "declares no acceptance test"
//! words. A line in the last paragraph that git still does not read, a valid claim in another
//! commit, and a branch with no such line keep the generic words; a line put right goes.
//!
//! `makibad` runs as a process of its own (tests/common/makibad.rs) on the stand-in base under
//! merge_approval_mode `acceptance`; the project's clone has a local bare origin whose `main`
//! holds a workflow run on pull requests, and the secretary's tool is a door on the same
//! `state.db` in this process. The cases share one organization: the worktree is set back to the
//! base and the branch removed from origin between them. No network and no socket.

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

/// Every call fails: the push verb reads no pull request from GitHub.
const STAND_IN: &str = "#!/bin/sh\necho \"unexpected call: $*\" >&2\nexit 1\n";

const CI: &str = "name: ci\non: pull_request\njobs: {}\n";
const CODE: (&str, &str) = ("src/lib.rs", "pub fn f() -> u8 {\n    1\n}\n");

/// The case seen in Issue 2222: a blank line between the claim and the attribution.
const APART: &str = "tidy f\n\nRefactor-Only: f is written otherwise\n\n\
                     Co-Authored-By: a <a@example.com>";
/// The same claim in the last paragraph, beside the attribution.
const TOGETHER: &str = "tidy f\n\nRefactor-Only: f is written otherwise\n\
                        Co-Authored-By: a <a@example.com>";

/// The words of the refusal that names a line outside the last paragraph.
const OUTSIDE: &str = "outside the message's last paragraph";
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
    origin: PathBuf,
    worktree: PathBuf,
    base: String,
    door: Door,
    secretary: String,
}

/// An organization under `acceptance`, whose `main` runs CI on pull requests.
fn org() -> Org {
    let dir = common::exe::private_folder("push-trailer-place");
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
            ("src/lib.rs", "pub fn f() {}\n"),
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

    /// The last diff review of the task's worker: passed, of `head`, asked to check a refactor-only
    /// claim, with nothing found.
    fn reviewed(&self, head: &str) {
        let answer = json!({"verdict": "passed", "kind": "diff", "reader": "codex", "round": 1,
            "head": head, "refactor_claimed": true,
            "findings": {"blocker": 0, "major": 0, "minor": 0}});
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
    /// notice names `words` and the Issue, and none of `not`.
    fn held(&self, case: &str, words: &[&str], not: &[&str]) {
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
        for w in not {
            assert!(!why.contains(w), "{case}: the notice names {w:?}: {why}");
        }
    }
}

#[test]
fn a_refactor_line_outside_the_trailer_block_is_named_in_the_push_refusal() {
    let o = org();

    // The case seen: the claim, a blank line, the attribution; its review passed.
    let head = o.commit(APART, &[CODE]);
    o.reviewed(&head);
    let named = [
        OUTSIDE,
        "Refactor-Only:",
        "git log -1 --format='%(trailers)'",
        "Co-Authored-By:",
        "src/lib.rs",
        &head[..12],
    ];
    o.held("apart, reviewed", &named, &[GENERIC]);

    // The same with no review: the cause named is still where the line stands.
    o.fresh();
    let head = o.commit(APART, &[CODE]);
    let named = [OUTSIDE, "Refactor-Only:", "src/lib.rs", &head[..12]];
    o.held("apart, no review", &named, &[GENERIC]);

    // A line in the last paragraph that git does not read (no value): not outside, so the
    // generic words.
    o.fresh();
    o.commit(
        "tidy f\n\nRefactor-Only:\nCo-Authored-By: a <a@example.com>",
        &[CODE],
    );
    o.held("an empty value", &[GENERIC, "src/lib.rs"], &[OUTSIDE]);

    // A claim git reads in one commit, a line outside in another, no review: the branch does
    // declare a claim, so the generic words.
    o.fresh();
    o.commit("tidy f\n\nRefactor-Only: f is written otherwise", &[CODE]);
    o.commit(
        "more\n\nRefactor-Only: g too\n\nCo-Authored-By: a <a@example.com>",
        &[("src/g.rs", "\n")],
    );
    o.held("a valid claim elsewhere", &[GENERIC], &[OUTSIDE]);

    // No such line at all: the generic words, as before.
    o.fresh();
    o.commit("tidy f\n\nCo-Authored-By: a <a@example.com>", &[CODE]);
    o.held("no claim", &[GENERIC, "src/lib.rs"], &[OUTSIDE]);

    // The advice followed: the claim beside the attribution, its review passed: it goes.
    o.fresh();
    let head = o.commit(TOGETHER, &[CODE]);
    o.reviewed(&head);
    o.goes("together, reviewed");
}
