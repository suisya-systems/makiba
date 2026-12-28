//! Issue 2875: the form of a design note is checked before makibad looks for a reader. The one
//! reader named in the environment is not logged in and writes down every call it gets, the login
//! check included: a note that lacks a part of its form is refused with the form and the reader is
//! not called at all; a whole note is answered `not-established`, for the login.
//!
//! A file of its own beside `tests/design_note_form_2875.rs`: the environment that names the
//! readers holds for the whole test process. The door is made as makibad makes its own.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::json;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

const BODY: &str = "# Design\n\nThe reasons, the tests that check it and what is left out are all in this note, so that the reader needs nothing but the committed head and the note itself to judge the design; no other file holds any part of it.\n\nFiles:\n- file.txt\n";
const CUT: &str = "\n## Cut\n\nOne slice: one owner and its callers.\n";

/// The stand-in reader: it writes down its call and has no login.
const READER: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$0.calls"
echo 'Not logged in' >&2
exit 1
"#;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_note_without_its_form_is_refused_before_a_reader_is_looked_for() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let repo = root.join("repos/p");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("file.txt"), "first\n").unwrap();
    git(&repo, &["add", "file.txt"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let origin = root.join("origin.git");
    git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    git(
        &repo,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    git(&repo, &["push", "-q", "origin", "main"]);
    git(&repo, &["fetch", "-q", "origin"]);
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let reader = bin.join("codex");
    common::exe::write(&reader, READER);
    // A stand-in boundary that runs what follows `--`.
    common::exe::write(
        &bin.join("bwrap"),
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    // SAFETY: the one test of this file sets them before it starts a thread.
    unsafe {
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        std::env::set_var("MAKIBA_REVIEW_OTHER", &reader);
        std::env::set_var("MAKIBA_REVIEW_SAME", bin.join("claude"));
        std::env::set_var("MAKIBA_REVIEW_BOUNDARY", bin.join("bwrap"));
    }
    let state = root.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let worktree = root.join("workers/p/nr1");
    makiba::daemon::run_repo::create(
        &repo,
        &makiba::daemon::run_repo::dir(&state.join("settings"), "nr1"),
        &worktree,
        "makiba/nr1",
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: "nr1",
            project_slug: "p",
            status: Some("in_use"),
            branch: Some("makiba/nr1"),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 'nr1-s1', 'code', 'fake', 'the brief', ?2, 'verified')",
            rusqlite::params![run, worktree.to_string_lossy()],
        )
        .unwrap();
    let worker = issue_key(&w, Role::Worker, "w-nr1", Some(run), Some("nr1-s1")).unwrap();
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    let design = |note: &str| {
        door.handle(
            Some(&worker),
            "review",
            json!({"kind": "design", "note": note}),
            None,
            true,
        )
    };
    let calls = || std::fs::read_to_string(bin.join("codex.calls")).unwrap_or_default();

    let e = match design(BODY) {
        Err(e) => e,
        Ok(v) => panic!("the note was not refused: {v}"),
    };
    assert_eq!(e.kind, ErrorKind::Usage, "{e:?}");
    assert!(e.message.contains("no round was spent"), "{}", e.message);
    assert!(e.message.contains("`## Cut`"), "{}", e.message);
    assert_eq!(calls(), "", "the reader was called for a refused note");

    let v = design(&format!("{CUT}\n{BODY}")).unwrap();
    assert_eq!(v["verdict"], "not-established", "{v}");
    let reason = v["reason"].as_str().unwrap();
    assert!(
        reason.contains("codex login status: Not logged in"),
        "{reason}"
    );
    assert_eq!(calls(), "login status\n");
}
