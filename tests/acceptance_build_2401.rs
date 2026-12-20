//! Issue 2401: a test commit may carry the build manifest and lock file changes its test needs
//! (a new test library), declared with one `Acceptance-Build: <path>` line per file. On
//! 2026-12-19 a task needed a dev-dependency for its declared test; the commit-msg hook refused
//! Cargo.toml and Cargo.lock in the test commit, and the push refused them in a commit before it.
//!
//! - The rule of what a test commit may change (`gate::test_commit_refusals`, the acceptance
//!   checker's `--test-commit` mode, which the hook, the push and the merge gate all run) lets a
//!   test commit change the build manifests it declares; without the declaration they are still
//!   refused. A declared value that is no build manifest, one the commit leaves unchanged, one it
//!   deletes, and a declaration with no `Acceptance-Test` beside it are refused, named.
//! - The commit-msg hook makibad writes for a code run makes the declared commit and refuses the
//!   others, as in tests/test_commit_hook_acceptance_2318.rs.
//! - makibad's push sends the declared test commit and refuses the undeclared one, an invalid
//!   declaration, a declaration with no test, and a branch whose later commit declares
//!   `Acceptance-Build`, as in tests/push_refused_test_commit.rs.
//! - The worker's rules say how to declare it.

mod common;

use common::makibad;
use makiba::agents::{Role as AgentRole, rules_path, write_rules};
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::daemon::gate;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");

const CO: &str = "Co-Authored-By: t <t@example.com>";

const TEST_RS: &str = "#[test]\nfn adds() {\n    assert_eq!(2 + 2, 4);\n}\n";
const CARGO_TOML: &str = "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
const CARGO_TOML_DEV: &str = "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dev-dependencies]\nproptest = \"1\"\n";
const CARGO_LOCK: &str = "version = 4\n\n[[package]]\nname = \"a\"\nversion = \"0.1.0\"\n";
const CARGO_LOCK_DEV: &str = "version = 4\n\n[[package]]\nname = \"a\"\nversion = \"0.1.0\"\ndependencies = [\n \"proptest\",\n]\n\n[[package]]\nname = \"proptest\"\nversion = \"1.5.0\"\n";

/// The trailers of a test commit that declares its test and both manifests.
const BOTH: &str =
    "Acceptance-Test: tests/adds.rs\nAcceptance-Build: Cargo.toml\nAcceptance-Build: Cargo.lock";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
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
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Write `files` under `dir` (`None` deletes), then commit them all with `msg`; the new id.
fn commit_in(dir: &Path, msg: &str, files: &[(&str, Option<&str>)]) -> String {
    for (path, text) in files {
        let dest = dir.join(path);
        match text {
            Some(text) => {
                std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
                std::fs::write(&dest, text).unwrap();
                git(dir, &["add", path]);
            }
            None => {
                git(dir, &["rm", "-q", "--", path]);
            }
        }
    }
    git(dir, &["commit", "-q", "-m", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

fn message(trailers: &str) -> String {
    format!("test: the property\n\n{trailers}\n{CO}")
}

/// The test file and both manifests with the dev-dependency added.
fn with_dependency() -> Vec<(&'static str, Option<&'static str>)> {
    vec![
        ("tests/adds.rs", Some(TEST_RS)),
        ("Cargo.toml", Some(CARGO_TOML_DEV)),
        ("Cargo.lock", Some(CARGO_LOCK_DEV)),
    ]
}

// ---- the rule every reader runs ---------------------------------------------------------------

/// A repository on `main` with a crate's manifests, and a test commit on top of it made of
/// `files` with `trailers`: (folder guard, test commit).
fn rule_case(trailers: &str, files: &[(&str, Option<&str>)]) -> (tempfile::TempDir, String) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init", "-q", "-b", "main"]);
    commit_in(
        dir,
        "base",
        &[
            ("Cargo.toml", Some(CARGO_TOML)),
            ("Cargo.lock", Some(CARGO_LOCK)),
            ("src/lib.rs", Some("pub fn f() {}\n")),
        ],
    );
    let test = commit_in(dir, &message(trailers), files);
    (tmp, test)
}

fn refusals(trailers: &str, files: &[(&str, Option<&str>)]) -> Vec<String> {
    let (tmp, test) = rule_case(trailers, files);
    gate::test_commit_refusals(tmp.path(), &test).unwrap()
}

#[test]
fn a_test_commit_may_change_the_manifests_it_declares() {
    assert_eq!(gate::BUILD_TRAILER, "Acceptance-Build");
    assert_eq!(refusals(BOTH, &with_dependency()), Vec::<String>::new());
}

#[test]
fn undeclared_manifests_are_still_refused() {
    assert_eq!(
        refusals("Acceptance-Test: tests/adds.rs", &with_dependency()),
        vec!["Cargo.lock".to_string(), "Cargo.toml".to_string()]
    );
    // One declared, the other not: only the other is refused.
    assert_eq!(
        refusals(
            "Acceptance-Test: tests/adds.rs\nAcceptance-Build: Cargo.toml",
            &with_dependency()
        ),
        vec!["Cargo.lock".to_string()]
    );
}

#[test]
fn a_declared_file_that_is_no_build_manifest_is_refused() {
    let mut files = with_dependency();
    files.push(("src/lib.rs", Some("pub fn f() -> u8 {\n    1\n}\n")));
    assert_eq!(
        refusals(&format!("{BOTH}\nAcceptance-Build: src/lib.rs"), &files),
        vec!["src/lib.rs".to_string()]
    );
}

#[test]
fn a_declared_manifest_the_commit_leaves_unchanged_is_refused() {
    assert_eq!(
        refusals(
            BOTH,
            &[
                ("tests/adds.rs", Some(TEST_RS)),
                ("Cargo.toml", Some(CARGO_TOML_DEV))
            ]
        ),
        vec!["Cargo.lock".to_string()]
    );
}

#[test]
fn a_declared_manifest_the_commit_deletes_is_refused() {
    assert_eq!(
        refusals(
            "Acceptance-Test: tests/adds.rs\nAcceptance-Build: Cargo.lock",
            &[("tests/adds.rs", Some(TEST_RS)), ("Cargo.lock", None)]
        ),
        vec!["Cargo.lock".to_string()]
    );
}

#[test]
fn a_build_declaration_with_no_test_is_refused() {
    assert_eq!(
        refusals(
            "Acceptance-Build: Cargo.toml\nAcceptance-Build: Cargo.lock",
            &[
                ("Cargo.toml", Some(CARGO_TOML_DEV)),
                ("Cargo.lock", Some(CARGO_LOCK_DEV))
            ]
        ),
        vec!["Cargo.lock".to_string(), "Cargo.toml".to_string()]
    );
}

#[test]
fn a_declaration_on_a_later_commit_is_named() {
    let (tmp, test) = rule_case(
        "Acceptance-Test: tests/adds.rs",
        &[("tests/adds.rs", Some(TEST_RS))],
    );
    let dir = tmp.path();
    let base = git(dir, &["rev-parse", &format!("{test}^")]);
    assert_eq!(gate::build_outside(dir, &base, &test).unwrap(), None);
    let later = commit_in(
        dir,
        "fix: the dependency\n\nAcceptance-Build: Cargo.toml",
        &[("Cargo.toml", Some(CARGO_TOML_DEV))],
    );
    assert_eq!(
        gate::build_outside(dir, &base, &later).unwrap(),
        Some(later)
    );
    let (tmp, test) = rule_case(BOTH, &with_dependency());
    let dir = tmp.path();
    let base = git(dir, &["rev-parse", &format!("{test}^")]);
    assert_eq!(gate::build_outside(dir, &base, &test).unwrap(), None);
    assert_eq!(
        gate::build_declared(dir, &test).unwrap(),
        vec!["Cargo.toml".to_string(), "Cargo.lock".to_string()]
    );
}

// ---- the commit-msg hook ----------------------------------------------------------------------

/// The start of every refusal of the test commit's check.
const REFUSED: &str = "makiba: refused by hook commit-msg (line L-K9: A merge needs CI on the exact head and the acceptance gate.)";

/// A repository whose hooks folder holds the scripts makibad writes for a code run, and whose
/// first commit holds a crate's manifests.
struct HookRepo {
    _dir: tempfile::TempDir,
    root: PathBuf,
    wt: PathBuf,
}

impl HookRepo {
    fn new() -> HookRepo {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let wt = root.join("wt");
        std::fs::create_dir_all(wt.join("tests")).unwrap();
        let repo = HookRepo {
            _dir: dir,
            root,
            wt,
        };
        repo.git(&["init", "-q"]);
        std::fs::write(repo.wt.join("Cargo.toml"), CARGO_TOML).unwrap();
        std::fs::write(repo.wt.join("Cargo.lock"), CARGO_LOCK).unwrap();
        repo.git(&["add", "Cargo.toml", "Cargo.lock"]);
        repo.git(&["commit", "-q", "-m", "init"]);
        let staging = repo.root.join("staging");
        makiba::hooks::git_hook::install(&staging, Path::new(MAKIBA)).unwrap();
        let hooks = repo.root.join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        for e in std::fs::read_dir(&staging).unwrap().flatten() {
            common::exe::copy(&e.path(), &hooks.join(e.file_name()));
        }
        repo.git(&["config", "core.hooksPath", hooks.to_str().unwrap()]);
        repo
    }

    fn git_out(&self, args: &[&str]) -> Output {
        Command::new("git")
            .arg("-C")
            .arg(&self.wt)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn git(&self, args: &[&str]) -> String {
        let out = self.git_out(args);
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    fn write(&self, rel: &str, text: &str) {
        std::fs::write(self.wt.join(rel), text).unwrap();
        self.git(&["add", "--", rel]);
    }

    fn commit(&self, message: &str) -> Output {
        let msg = self.root.join("message");
        std::fs::write(&msg, message).unwrap();
        self.git_out(&["commit", "-q", "-F", msg.to_str().unwrap()])
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn hook_refused(repo: &HookRepo, before: &str, out: &Output, named: &[&str]) {
    let err = stderr(out);
    assert!(!out.status.success(), "the commit was made: {err}");
    assert!(err.contains(REFUSED), "not refused by the check: {err}");
    for p in named {
        assert!(err.contains(p), "the refusal does not name {p:?}: {err}");
    }
    assert_eq!(repo.head(), before, "a commit was made");
}

#[test]
fn the_hook_makes_a_test_commit_that_declares_its_manifests() {
    let repo = HookRepo::new();
    let before = repo.head();
    repo.write("tests/adds.rs", TEST_RS);
    repo.write("Cargo.toml", CARGO_TOML_DEV);
    repo.write("Cargo.lock", CARGO_LOCK_DEV);
    let out = repo.commit(&format!("{}\n", message(BOTH)));
    let err = stderr(&out);
    assert!(out.status.success(), "the commit was refused: {err}");
    assert_ne!(repo.head(), before, "no commit was made");
}

#[test]
fn the_hook_refuses_undeclared_manifests_naming_them() {
    let repo = HookRepo::new();
    let before = repo.head();
    repo.write("tests/adds.rs", TEST_RS);
    repo.write("Cargo.toml", CARGO_TOML_DEV);
    repo.write("Cargo.lock", CARGO_LOCK_DEV);
    let out = repo.commit(&format!("{}\n", message("Acceptance-Test: tests/adds.rs")));
    hook_refused(
        &repo,
        &before,
        &out,
        &["Cargo.lock", "Cargo.toml", "Acceptance-Build"],
    );
}

#[test]
fn the_hook_refuses_a_declared_manifest_the_commit_leaves_unchanged() {
    let repo = HookRepo::new();
    let before = repo.head();
    repo.write("tests/adds.rs", TEST_RS);
    repo.write("Cargo.toml", CARGO_TOML_DEV);
    let out = repo.commit(&format!("{}\n", message(BOTH)));
    hook_refused(&repo, &before, &out, &["Cargo.lock"]);
}

#[test]
fn the_hook_refuses_a_build_declaration_with_no_test() {
    let repo = HookRepo::new();
    let before = repo.head();
    repo.write("Cargo.toml", CARGO_TOML_DEV);
    repo.write("Cargo.lock", CARGO_LOCK_DEV);
    let out = repo.commit(&format!(
        "{}\n",
        message("Acceptance-Build: Cargo.toml\nAcceptance-Build: Cargo.lock")
    ));
    hook_refused(&repo, &before, &out, &["Cargo.lock", "Cargo.toml"]);
}

#[test]
fn the_hook_refuses_a_build_line_git_does_not_read() {
    let repo = HookRepo::new();
    let before = repo.head();
    repo.write("tests/adds.rs", TEST_RS);
    repo.write("Cargo.toml", CARGO_TOML_DEV);
    repo.write("Cargo.lock", CARGO_LOCK_DEV);
    // A blank line leaves the first paragraph's line out of git's trailer block.
    let out = repo.commit(&format!(
        "test: the property\n\nAcceptance-Build: Cargo.toml\n\nAcceptance-Test: tests/adds.rs\nAcceptance-Build: Cargo.lock\n{CO}\n"
    ));
    hook_refused(&repo, &before, &out, &["Acceptance-Build"]);
}

// ---- makibad's push ---------------------------------------------------------------------------

const WAIT: Duration = Duration::from_secs(30);

/// Every call fails: the push reads no pull request from GitHub.
const STAND_IN: &str = "#!/bin/sh\necho \"unexpected call: $*\" >&2\nexit 1\n";

/// The organization's folders and the stand-in, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let gh = root.join("gh");
        common::exe::write(&gh, STAND_IN);
        // SAFETY: every push test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_GH", &gh);
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        }
        root
    })
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// A run of the project `<name>`, in use, whose code worktree is on the branch
/// `makiba/<name>-task`, made from `main` of the project's repository (a crate's manifests), whose
/// origin is a local bare repository of its own.
struct Org {
    task: String,
    branch: String,
    origin: PathBuf,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    secretary: String,
    daemon: Option<Daemon>,
}

impl Drop for Org {
    fn drop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

fn org(name: &str) -> Org {
    let root = root();
    let clone = root.join("repos").join(name);
    std::fs::create_dir_all(&clone).unwrap();
    git(&clone, &["init", "-q", "-b", "main"]);
    commit_in(
        &clone,
        "first",
        &[
            ("Cargo.toml", Some(CARGO_TOML)),
            ("Cargo.lock", Some(CARGO_LOCK)),
            ("src/lib.rs", Some("pub fn f() {}\n")),
        ],
    );
    let origin = root.join(format!("origin-{name}.git"));
    git(root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    git(
        &clone,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    git(&clone, &["push", "-q", "origin", "main"]);
    git(&clone, &["fetch", "-q", "origin"]);
    let state = root.join(format!("state-{name}"));
    std::fs::create_dir_all(&state).unwrap();
    let task = format!("{name}-task");
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers").join(&task);
    makiba::daemon::run_repo::create(
        &clone,
        &makiba::daemon::run_repo::dir(&state.join("settings"), &task),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: &task,
            project_slug: name,
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, format!("{task}-s1"), worktree.to_string_lossy()],
        )
        .unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    Org {
        task,
        branch,
        origin,
        state,
        worktree,
        door: Door::new(w, Arc::new(Stub::new()), "fake".into()),
        secretary,
        daemon: None,
    }
}

impl Org {
    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        self.daemon = Some((stop, d));
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            let up = self.conn().and_then(|c| {
                c.query_row(
                    "SELECT count(*) FROM events WHERE kind = 'base_resynced'",
                    [],
                    |r| r.get::<_, i64>(0),
                )
            });
            if up.is_ok_and(|n| n > 0) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("makibad did not handle its first Resync within {WAIT:?}");
    }

    fn conn(&self) -> rusqlite::Result<Connection> {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
    }

    fn commit(&self, msg: &str, files: &[(&str, Option<&str>)]) -> String {
        commit_in(&self.worktree, msg, files)
    }

    /// The secretary's `push`, accepted by the door; its status once makibad has finished it.
    fn push(&self) -> String {
        let r: Response = self.door.handle(
            Some(&self.secretary),
            "push",
            json!({"task": self.task}),
            None,
            true,
        );
        assert!(r.is_ok(), "push: {r:?}");
        let sql = "SELECT status FROM commands WHERE verb = 'push'
                   AND json_extract(args_json, '$.task') = ?1 ORDER BY id DESC LIMIT 1";
        let until = Instant::now() + WAIT;
        while Instant::now() < until {
            let s: Option<String> = self
                .conn()
                .and_then(|c| c.query_row(sql, [&self.task], |r| r.get(0)).optional())
                .unwrap_or(None);
            if let Some(s) = s.filter(|s| s != "accepted") {
                return s;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("the push of {} is not finished after {WAIT:?}", self.task);
    }

    /// The commit the branch names at the origin, if it is there.
    fn at_origin(&self) -> Option<String> {
        let out = Command::new("git")
            .arg("--git-dir")
            .arg(&self.origin)
            .args([
                "rev-parse",
                "--verify",
                "-q",
                &format!("refs/heads/{}", self.branch),
            ])
            .output()
            .unwrap();
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// The bodies of makibad's notices to the secretary about the run.
    fn notices(&self) -> Vec<String> {
        let c = self.conn().unwrap();
        let mut q = c
            .prepare(
                "SELECT m.body FROM messages m JOIN runs r ON r.id = m.run_id
                 WHERE m.kind = 'notice' AND m.sender = 'makibad'
                   AND m.recipient = 'secretary' AND r.task_id = ?1 ORDER BY m.id",
            )
            .unwrap();
        q.query_map([&self.task], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    /// The push finishes `failed`, its notice names each of `named`, and nothing reaches origin.
    fn assert_refused(&self, named: &[&str]) {
        let status = self.push();
        assert_eq!(status, "failed", "{:?}", self.notices());
        let why = self.notices().pop().unwrap_or_default();
        for words in named.iter().chain(&["nothing was pushed"]) {
            assert!(
                why.contains(words),
                "the refusal does not name {words:?}: {why}"
            );
        }
        assert_eq!(self.at_origin(), None, "nothing reaches origin");
    }
}

#[test]
fn the_push_sends_a_test_commit_that_declares_its_manifests() {
    let mut o = org("build-declared");
    let m = o.commit(&message(BOTH), &with_dependency());
    o.start();
    let status = o.push();
    assert_eq!(status, "done", "{:?}", o.notices());
    assert_eq!(o.at_origin(), Some(m), "the test commit is sent");
}

#[test]
fn the_push_refuses_undeclared_manifests() {
    let mut o = org("build-undeclared");
    let m = o.commit(
        &message("Acceptance-Test: tests/adds.rs"),
        &with_dependency(),
    );
    o.start();
    o.assert_refused(&[&m[..12], "Cargo.lock", "Cargo.toml"]);
}

#[test]
fn the_push_refuses_a_declared_manifest_left_unchanged() {
    let mut o = org("build-unchanged");
    let m = o.commit(
        &message(BOTH),
        &[
            ("tests/adds.rs", Some(TEST_RS)),
            ("Cargo.toml", Some(CARGO_TOML_DEV)),
        ],
    );
    o.start();
    o.assert_refused(&[&m[..12], "Cargo.lock"]);
}

#[test]
fn the_push_refuses_a_build_declaration_with_no_test() {
    let mut o = org("build-only");
    let m = o.commit(
        &message("Acceptance-Build: Cargo.toml\nAcceptance-Build: Cargo.lock"),
        &[
            ("Cargo.toml", Some(CARGO_TOML_DEV)),
            ("Cargo.lock", Some(CARGO_LOCK_DEV)),
        ],
    );
    o.start();
    o.assert_refused(&[&m[..12], "Acceptance-Build", "is not the test commit"]);
}

#[test]
fn the_push_refuses_a_build_declaration_after_the_test_commit() {
    let mut o = org("build-later");
    o.commit(
        &message("Acceptance-Test: tests/adds.rs"),
        &[("tests/adds.rs", Some(TEST_RS))],
    );
    let later = o.commit(
        "fix: the dependency\n\nAcceptance-Build: Cargo.toml",
        &[("Cargo.toml", Some(CARGO_TOML_DEV))],
    );
    o.start();
    o.assert_refused(&[&later[..12], "Acceptance-Build", "is not the test commit"]);
}

// ---- the worker's rules -----------------------------------------------------------------------

#[test]
fn the_worker_rules_say_how_to_declare_a_build_manifest() {
    let share = tempfile::tempdir().unwrap();
    // SAFETY: the only test of this file that reads or sets the variable.
    unsafe { std::env::set_var("MAKIBA_SHARE_DIR", share.path()) };
    write_rules(AgentRole::Worker).unwrap();
    let installed = std::fs::read_to_string(rules_path(AgentRole::Worker)).unwrap();
    let text = installed.split_whitespace().collect::<Vec<_>>().join(" ");
    for phrase in [
        "`Acceptance-Build: <path>`",
        "no commit after the test commit may change it",
    ] {
        assert!(
            text.contains(phrase),
            "the worker's rules do not say {phrase:?}"
        );
    }
}
