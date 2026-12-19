//! Issue 2432: makibad passes its own folders to git as native paths, not as text.
//!
//! The clone of a project and makibad's own work folders were turned into text with
//! `Path::display()` before git got them (`git -C <text>`). Under a folder whose name is not UTF-8
//! the text is another folder: git looked somewhere else and failed, so the landing scan failed at
//! every pass and the dependency check wrote nothing.
//!
//! - The landing scan (`Landing::pass`) and its changed-paths read (`watched_changes`) run with the
//!   project's clone under such a folder, and the scan records `landing_scanned`.
//! - The dependency check (`DepsFetch::pass`) runs with the repositories folder and its own work
//!   folder under such a folder, and records `deps_checked`.
//! - Where makiba cannot run under such a folder at all, `makiba up` says so once, naming the
//!   folder, and starts nothing.
//!
//! A stand-in `cargo` first on PATH is the default fetch command. No network.

mod common;

use makiba::daemon::deps_fetch::DepsFetch;
use makiba::daemon::landing::{Landing, watched_changes};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// A hang watchdog only.
const WAIT: Duration = Duration::from_secs(60);

/// The stand-in `cargo`: one line per call, exit 0.
const STAND_IN: &str = r#"#!/bin/sh
echo "$*" >> "$(dirname "$0")/log"
exit 0
"#;

/// Set in the child process of `in_child_with_cargo`.
const CHILD_ENV: &str = "MAKIBA_TEST_CARGO_CHILD_2447";

/// No test of this file writes the environment of its own process: a test that needs the stand-in
/// `cargo` first on PATH runs in a child of this test binary whose PATH is set with `Command::env`.
/// `test` is the calling test's name. In the parent it runs the test in the child, checks that the
/// child ran that one test and it passed, and returns false (the caller returns); in the child it
/// returns true (the caller runs its body).
fn in_child_with_cargo(test: &str) -> bool {
    if std::env::var_os(CHILD_ENV).is_some() {
        return true;
    }
    let bin = tempfile::tempdir().unwrap();
    let dir = std::fs::canonicalize(bin.path()).unwrap();
    common::exe::write(&dir.join("cargo"), STAND_IN);
    let mut paths = vec![dir.clone()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env(CHILD_ENV, &dir)
        .output()
        .unwrap();
    let said =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && said.contains(&format!("test {test} ... ok")),
        "the child did not run {test} and pass: {said}"
    );
    false
}

/// A folder whose name is not UTF-8, in a temporary folder.
fn odd_root() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join(OsStr::from_bytes(b"odd-\xff\xfe-folder"));
    assert!(root.to_str().is_none());
    std::fs::create_dir_all(&root).unwrap();
    (tmp, root)
}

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
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn events(db: &Path, kind: &str) -> Vec<Value> {
    let c = Connection::open(db).unwrap();
    let mut q = c
        .prepare("SELECT payload_json FROM events WHERE kind = ?1 ORDER BY id")
        .unwrap();
    q.query_map([kind], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|t| serde_json::from_str(&t.unwrap()).unwrap())
        .collect()
}

fn append(w: &StateWriter, task: &str, kind: &str, payload: Value) -> i64 {
    w.append_event(&NewEvent {
        kind,
        actor: Some("makibad"),
        payload: Some(&payload),
        run_task_id: Some(task),
        ..Default::default()
    })
    .unwrap()
}

/// A project clone `slug` in `repos` with one commit on main holding `Cargo.lock`; a second commit
/// changing `Cargo.lock` and `src/lib.rs` is the landing. Its (from, tip).
fn clone_with_landing(repos: &Path, slug: &str) -> (PathBuf, String, String) {
    let c = repos.join(slug);
    std::fs::create_dir_all(c.join("src")).unwrap();
    git(&c, &["init", "-q", "-b", "main"]);
    std::fs::write(c.join("Cargo.lock"), "lock v1").unwrap();
    std::fs::write(c.join("Cargo.toml"), "[package]\nname = \"p\"\n").unwrap();
    std::fs::write(c.join("src/lib.rs"), "// base\n").unwrap();
    git(&c, &["add", "."]);
    git(&c, &["commit", "-q", "-m", "base"]);
    let from = git(&c, &["rev-parse", "HEAD"]);
    std::fs::write(c.join("Cargo.lock"), "lock v2").unwrap();
    std::fs::write(c.join("src/lib.rs"), "// changed\n").unwrap();
    git(&c, &["add", "."]);
    git(&c, &["commit", "-q", "-m", "landed"]);
    let tip = git(&c, &["rev-parse", "HEAD"]);
    (c, from, tip)
}

/// The changed-paths read the landing scan makes names the paths of a clone under a folder whose
/// name is not UTF-8.
#[test]
fn the_changed_paths_are_read_in_a_clone_under_a_folder_that_is_not_utf8() {
    let (_tmp, root) = odd_root();
    std::fs::create_dir_all(root.join("repos")).unwrap();
    let (clone, from, tip) = clone_with_landing(&root.join("repos"), "p");
    let never = AtomicBool::new(false);
    let got = watched_changes(&clone, &from, &tip, &never);
    assert!(got.is_some(), "git did not read the clone under {clone:?}");
}

/// The landing scan records its result when the project's clone is under such a folder.
#[test]
fn the_landing_scan_records_with_the_clone_under_a_folder_that_is_not_utf8() {
    let (_tmp, root) = odd_root();
    let repos = root.join("repos");
    std::fs::create_dir_all(&repos).unwrap();
    // The clone is made from an origin under the same folder, as a project's is from GitHub; the
    // origin holds the base and the landing, the clone only the base.
    let (origin, from, tip) = clone_with_landing(&root, "origin");
    let made = Command::new("git")
        .args(["clone", "-q"])
        .arg(&origin)
        .arg(repos.join("p"))
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    git(&repos.join("p"), &["reset", "-q", "--hard", &from]);
    git(
        &repos.join("p"),
        &["update-ref", "-d", "refs/remotes/origin/main"],
    );
    let db = root.join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "q",
        project_slug: "p",
        title: Some("T"),
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    append(
        &w,
        "q",
        "pr_merged",
        json!({"repo": "o/p", "pr": 90, "title": "T", "task_id": "q", "merge_commit": tip}),
    );
    let mut landing = Landing::from_env(repos);
    let end = Instant::now() + WAIT;
    while events(&db, "landing_scanned").is_empty() {
        assert!(Instant::now() < end, "no landing_scanned was recorded");
        landing.pass(&w).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
    let scanned = events(&db, "landing_scanned").remove(0);
    assert_eq!(scanned["merge_commit"], json!(tip), "{scanned}");
}

/// The dependency check records its result when the repositories folder and its work folder are
/// under such a folder.
#[test]
fn the_dependency_check_records_with_its_folders_under_a_folder_that_is_not_utf8() {
    if !in_child_with_cargo(
        "the_dependency_check_records_with_its_folders_under_a_folder_that_is_not_utf8",
    ) {
        return;
    }
    let (_tmp, root) = odd_root();
    let (repos, work) = (root.join("repos"), root.join("work"));
    std::fs::create_dir_all(&repos).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    let db = root.join("state.db");
    let w = StateWriter::open(&db).unwrap();
    w.ensure_project("p", None, Some("https://github.com/o/p"))
        .unwrap();
    // makibad's first pass comes before any landing of the test: it fixes where checks start.
    let mut deps = DepsFetch::new(repos.clone(), work).times(
        Duration::from_millis(100),
        Duration::from_secs(30),
        Duration::from_millis(300),
    );
    deps.pass(&w).unwrap();
    let (_clone, from, tip) = clone_with_landing(&repos, "p");
    w.upsert_run(&RunUpsert {
        task_id: "p-landed",
        project_slug: "p",
        status: Some("completed"),
        ..Default::default()
    })
    .unwrap();
    let landed = append(
        &w,
        "p-landed",
        "pr_merged",
        json!({"repo": "o/p", "pr": 1, "merge_commit": tip}),
    );
    append(
        &w,
        "p-landed",
        "landing_scanned",
        json!({"landed_event": landed, "base": "main", "base_head": tip, "from": from,
               "merge_commit": tip, "matched": [], "matched_count": 0, "tasks": [],
               "not_read": []}),
    );
    let end = Instant::now() + WAIT;
    let after_baseline = || {
        events(&db, "deps_checked")
            .into_iter()
            .find(|e| e["baseline"] != json!(true))
    };
    while after_baseline().is_none() {
        assert!(Instant::now() < end, "no deps_checked was recorded");
        deps.pass(&w).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
    let checked = after_baseline().unwrap();
    assert_eq!(checked["outcome"], json!("fetched"), "{checked}");
}

/// `makiba up` under a state folder whose name is not UTF-8 says so once, names the folder and
/// what to do, and starts nothing.
#[test]
fn up_says_once_that_it_cannot_run_under_a_state_folder_that_is_not_utf8() {
    let (_tmp, root) = odd_root();
    let home = tempfile::tempdir().unwrap();
    let out = common::makibad::up(home.path())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .env(
            common::makibad::KNOWLEDGE_ENV,
            common::makibad::knowledge(home.path()),
        )
        .env("MAKIBA_STATE_DIR", &root)
        .output()
        .unwrap();
    let said =
        String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success(), "{said}");
    assert_eq!(
        said.matches("is not UTF-8 text").count(),
        1,
        "said once: {said}"
    );
    assert!(said.contains("Use a folder whose path is UTF-8"), "{said}");
    assert!(
        said.contains("odd-\\xFF\\xFE-folder"),
        "the folder is named: {said}"
    );
    assert!(
        !root.join("state.db").exists(),
        "nothing was made under the folder: {said}"
    );
}

/// `makiba base upgrade` refuses the same folder before it stops or replaces anything: its
/// preflight, not the start at its end, says so, and nothing is made under the folder.
#[test]
fn base_upgrade_refuses_a_state_folder_that_is_not_utf8_before_it_changes_anything() {
    let (_tmp, root) = odd_root();
    let home = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_makiba"))
        .args(["base", "upgrade"])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home.path())
        .env("XDG_RUNTIME_DIR", home.path())
        .env(
            common::makibad::KNOWLEDGE_ENV,
            common::makibad::knowledge(home.path()),
        )
        .env("MAKIBA_STATE_DIR", &root)
        .output()
        .unwrap();
    let said =
        String::from_utf8_lossy(&out.stderr).into_owned() + &String::from_utf8_lossy(&out.stdout);
    assert!(!out.status.success(), "{said}");
    assert_eq!(said.matches("is not UTF-8 text").count(), 1, "{said}");
    assert!(
        std::fs::read_dir(&root).unwrap().next().is_none(),
        "nothing was made under the folder: {said}"
    );
    assert!(
        std::fs::read_dir(home.path()).unwrap().all(|e| {
            let name = e.unwrap().file_name();
            name != "makiba-session.lock" && !name.to_string_lossy().contains("lock")
        }),
        "no session lock was taken: {said}"
    );
}
