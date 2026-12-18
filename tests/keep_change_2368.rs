//! Issue 2368: a worker keeps its change aside for test-first without a Bash call that writes a
//! patch. The worker's door verb `keep` has makibad write `git diff --binary` of the named paths
//! of the worker's worktree to `.makiba-keep/change.patch`, so no step the rules require depends on
//! how auto mode reads a shell redirect.
//!
//! - The installed worker rules name `keep` in Test first step 1, and no redirect into the kept
//!   folder there.
//! - The take-out in the rules' order (unstage, `git add -N`, `keep`, `git apply -R`, unstage the
//!   new file) leaves the tree at the commit; a test commit then holds the test alone, and the
//!   patch gives the change back byte for byte. `change_kept` records what makibad wrote.
//! - Refused with nothing written: another task, a path that is not plain, a path in the kept
//!   folder, a new file not marked with `git add -N`, a path with no change, a checked-out
//!   submodule, a kept folder that is a link; and the secretary's call. A link at the patch's name
//!   is replaced as an entry, never followed.
//!
//! The run is made as prepare makes a code run's (`run_repo::create_for_project`), with a door on
//! its state and no makibad running: the verb is answered by the door alone.

use makiba::agents::{Role as AgentRole, rules_path, write_rules};
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::run_repo;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

const KEEP: &str = ".makiba-keep";
const PATCH: &str = ".makiba-keep/change.patch";
const ALPHA: &[u8] = b"alpha\n";
/// Bytes that are not UTF-8 (and hold no NUL, so git diffs them as text).
const CHANGED: &[u8] = b"alpha \xff\xfe changed\n";
const NEW: &[u8] = b"pub fn new() {}\n";

fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for d in ["repos", "workers", "docs", "share", "outside"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        }
        root
    })
}

fn git_out(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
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
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = git_out(dir, args);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Org {
    task: String,
    state: PathBuf,
    worktree: PathBuf,
    gitdir: PathBuf,
    door: Door,
    worker: String,
    secretary: String,
}

impl Org {
    /// A code run `<name>-t` of project `name`, at work, its workplace made as prepare makes it.
    fn new(name: &str) -> Org {
        let root = root();
        let clone = root.join("repos").join(name);
        std::fs::create_dir_all(clone.join("src")).unwrap();
        git(&clone, &["init", "-q", "-b", "main"]);
        std::fs::write(clone.join("a.txt"), ALPHA).unwrap();
        std::fs::write(clone.join("b.txt"), "beta\n").unwrap();
        std::fs::write(clone.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
        git(&clone, &["add", "-A"]);
        git(&clone, &["commit", "-q", "-m", "first"]);
        let state = root.join(format!("state-{name}"));
        std::fs::create_dir_all(&state).unwrap();
        let task = format!("{name}-t");
        let branch = format!("makiba/{task}");
        let worktree = root.join("workers").join(name).join(&task);
        let gitdir = run_repo::dir(&state.join("settings"), &task);
        run_repo::create_for_project(
            &clone,
            &gitdir,
            &worktree,
            &branch,
            "main",
            &state.join("git-hooks"),
            name,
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
        let worker = issue_key(&w, Role::Worker, &format!("w-{task}"), Some(run), None).unwrap();
        let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
        let door = Door::new(w, Arc::new(Stub::new()), "claude_code".into());
        Org {
            task,
            state,
            worktree,
            gitdir,
            door,
            worker,
            secretary,
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.worktree.join(rel)
    }

    /// git in the worktree, as the worker runs it.
    fn wt(&self, args: &[&str]) -> String {
        git(&self.worktree, args)
    }

    fn keep(&self, paths: &[&str]) -> Result<Value, (ErrorKind, String)> {
        self.keep_as(&self.worker, &self.task, paths)
    }

    fn keep_as(&self, key: &str, task: &str, paths: &[&str]) -> Result<Value, (ErrorKind, String)> {
        self.door
            .handle(
                Some(key),
                "keep",
                json!({"task": task, "paths": paths}),
                None,
                true,
            )
            .map_err(|e| (e.kind, e.message))
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        let c = Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let mut q = c
            .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
            .unwrap();
        q.query_map([kind], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
            .collect()
    }

    /// A tracked change of `a.txt` and a new `src/new.rs`, as the worker's file tools write them.
    fn change(&self) {
        std::fs::write(self.path("a.txt"), CHANGED).unwrap();
        std::fs::write(self.path("src/new.rs"), NEW).unwrap();
    }

    /// `keep` refused with `kind`, and the kept patch as it was.
    fn refused(&self, paths: &[&str], kind: ErrorKind) -> String {
        let before = std::fs::read(self.path(PATCH)).ok();
        let r = self.keep(paths);
        let (k, message) = r.expect_err("keep is refused");
        assert_eq!(k, kind, "{paths:?}: {message}");
        assert_eq!(
            std::fs::read(self.path(PATCH)).ok(),
            before,
            "{paths:?}: the kept patch changed"
        );
        message
    }
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Test first step 1 of the installed worker rules, whitespace joined.
fn step_one() -> String {
    root();
    write_rules(AgentRole::Worker).unwrap();
    let text = std::fs::read_to_string(rules_path(AgentRole::Worker)).unwrap();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let start = text
        .find("1. Write the test and the change")
        .expect("Test first step 1");
    let end = text[start..]
        .find("2. The first commit")
        .expect("Test first step 2");
    text[start..start + end].to_string()
}

#[test]
fn the_rules_take_the_change_out_with_keep_and_no_redirect() {
    let step = step_one();
    assert!(
        step.contains(
            "call `keep` with the change's paths, and makibad writes `.makiba-keep/change.patch`"
        ),
        "step 1 does not name keep: {step}"
    );
    assert!(
        !step.contains("> .makiba-keep/"),
        "step 1 still writes a patch through a redirect: {step}"
    );
    assert!(
        step.contains(
            "then `git apply -R .makiba-keep/change.patch` with nothing else in the call"
        ),
        "{step}"
    );
}

#[test]
fn keep_writes_the_patch_and_the_test_commit_holds_the_test_alone() {
    let o = Org::new("k1");
    o.change();
    std::fs::create_dir_all(o.path("tests")).unwrap();
    std::fs::write(o.path("tests/t.rs"), "#[test]\nfn t() {}\n").unwrap();
    // The rules' order: nothing of the change staged, its new file marked.
    o.wt(&["reset", "-q", "--", "a.txt", "src/new.rs"]);
    o.wt(&["add", "-N", "src/new.rs"]);

    let answer = o
        .keep(&["a.txt", "src/new.rs"])
        .unwrap_or_else(|e| panic!("keep refused: {e:?}"));
    let patch = std::fs::read(o.path(PATCH)).expect("the kept patch");
    assert!(
        std::fs::symlink_metadata(o.path(PATCH))
            .unwrap()
            .file_type()
            .is_file()
    );
    assert_eq!(answer["path"], json!(PATCH), "{answer}");
    assert_eq!(answer["bytes"], json!(patch.len()), "{answer}");
    assert_eq!(answer["sha256"], json!(sha256(&patch)), "{answer}");
    assert_eq!(answer["files"], json!(["a.txt", "src/new.rs"]), "{answer}");
    let kept = o.events("change_kept");
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0]["task_id"], json!(o.task));
    assert_eq!(kept[0]["sha256"], json!(sha256(&patch)));
    assert_eq!(kept[0]["paths"], json!(["a.txt", "src/new.rs"]));
    assert_eq!(kept[0]["files"], json!(["a.txt", "src/new.rs"]));

    o.wt(&["apply", "-R", PATCH]);
    o.wt(&["reset", "-q", "--", "src/new.rs"]);
    assert_eq!(
        run_repo::status(&o.gitdir, &o.worktree, false).unwrap(),
        "",
        "the tree is at the commit"
    );
    assert_eq!(std::fs::read(o.path("a.txt")).unwrap(), ALPHA);
    assert!(!o.path("src/new.rs").exists());

    o.wt(&["add", "tests/t.rs"]);
    o.wt(&["commit", "-q", "-m", "test"]);
    assert_eq!(
        o.wt(&["show", "--name-only", "--format=", "HEAD"]),
        "tests/t.rs",
        "the test commit holds the test alone"
    );

    o.wt(&["apply", PATCH]);
    assert_eq!(std::fs::read(o.path("a.txt")).unwrap(), CHANGED);
    assert_eq!(std::fs::read(o.path("src/new.rs")).unwrap(), NEW);
}

#[test]
fn a_second_keep_replaces_the_patch_and_a_link_at_its_name_is_not_followed() {
    let o = Org::new("k2");
    o.change();
    o.wt(&["add", "-N", "src/new.rs"]);
    let outside = root().join("outside/k2-target");
    std::fs::write(&outside, "not makibad's\n").unwrap();
    std::os::unix::fs::symlink(&outside, o.path(PATCH)).unwrap();

    let first = o.keep(&["a.txt", "src/new.rs"]).unwrap();
    assert_eq!(std::fs::read(&outside).unwrap(), b"not makibad's\n");
    assert!(
        std::fs::symlink_metadata(o.path(PATCH))
            .unwrap()
            .file_type()
            .is_file(),
        "the link was replaced as an entry"
    );
    assert_eq!(first["files"], json!(["a.txt", "src/new.rs"]));

    let second = o.keep(&["a.txt"]).unwrap();
    assert_eq!(second["files"], json!(["a.txt"]), "{second}");
    let patch = std::fs::read(o.path(PATCH)).unwrap();
    assert_eq!(second["sha256"], json!(sha256(&patch)));
    assert_eq!(o.events("change_kept").len(), 2);
    let names: Vec<String> = std::fs::read_dir(o.path(KEEP))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec!["change.patch".to_string()],
        "nothing else is left"
    );
}

#[test]
fn keep_refuses_and_writes_nothing() {
    let o = Org::new("k3");
    o.change();

    // Not the worker's own task.
    let other = Org::new("k3o");
    let (kind, _) = o
        .keep_as(&o.worker, &other.task, &["a.txt"])
        .expect_err("another task");
    assert_eq!(kind, ErrorKind::Denied);
    // The secretary has no such verb.
    let (kind, _) = o
        .keep_as(&o.secretary, &o.task, &["a.txt"])
        .expect_err("the secretary");
    assert_eq!(kind, ErrorKind::Denied);

    // Paths that are not plain, or lie in the kept folder.
    let abs = o.path("a.txt");
    for bad in [
        abs.to_str().unwrap(),
        "../a.txt",
        "src/../a.txt",
        "./a.txt",
        ":(glob)*.txt",
        ".makiba-keep/change.patch",
        "",
    ] {
        o.refused(&[bad], ErrorKind::Usage);
    }
    o.refused(&[], ErrorKind::Usage);

    // A new file not marked with `git add -N`, beside a tracked change.
    let words = o.refused(&["a.txt", "src/new.rs"], ErrorKind::Conflict);
    assert!(words.contains("src/new.rs"), "{words}");
    assert!(words.contains("git add -N"), "{words}");
    // A path with no change.
    let words = o.refused(&["a.txt", "b.txt"], ErrorKind::Conflict);
    assert!(words.contains("b.txt"), "{words}");
    assert!(!o.path(PATCH).exists());
    assert!(o.events("change_kept").is_empty());
}

#[test]
fn keep_refuses_a_checked_out_submodule() {
    let o = Org::new("k4");
    o.change();
    let head = o.wt(&["rev-parse", "HEAD"]);
    o.wt(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{head},sub"),
    ]);
    std::fs::create_dir_all(o.path("sub")).unwrap();
    std::fs::write(o.path("sub/x"), "x\n").unwrap();
    let words = o.refused(&["a.txt"], ErrorKind::Conflict);
    assert!(words.contains("submodule"), "{words}");
    assert!(!o.path(PATCH).exists());
}

#[test]
fn keep_refuses_a_kept_folder_that_is_a_link() {
    let o = Org::new("k5");
    o.change();
    std::fs::remove_dir_all(o.path(KEEP)).unwrap();
    let elsewhere = root().join("outside/k5");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, o.path(KEEP)).unwrap();
    let (kind, words) = o.keep(&["a.txt"]).expect_err("a linked kept folder");
    assert_eq!(kind, ErrorKind::Conflict, "{words}");
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    assert!(o.events("change_kept").is_empty());
}
