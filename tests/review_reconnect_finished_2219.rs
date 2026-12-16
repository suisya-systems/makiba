//! Issue 2219: a codex review that reconnected ("Reconnecting... 1/5", an `error` event) and then
//! completed its turn and exited 0 is judged on its reads and its FINDINGS line like any other
//! answer, Blockers included, in one attempt. One that does the same and then ends with
//! `turn.failed` is still not established.
//!
//! The door runs in this process on the stand-in base and is called as a tool, as an agent's MCP
//! call is. No model is called: the reader is a stand-in script this test writes (the shape of
//! tests/review_capacity_retry_2214.rs). Nothing waits on a clock.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// The person key's content.
const PERSON_KEY: &str = "7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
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

/// The root of the organization's folders, made once per process.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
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
        let key = root.join("config/makiba/person.key");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, format!("{PERSON_KEY}\n")).unwrap();
        // SAFETY: every test calls this before it starts a thread; the first sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_PERSON_KEY", &key);
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
        }
        root
    })
}

/// The "other" stand-in (codex): one reconnect notice as an `error` event, then it reads the diff,
/// answers with a Blocker and a Minor, and ends its turn with the line `<self>.end` holds;
/// it exits 0.
const OTHER: &str = r#"printf '%s\n' '{"type":"thread.started","thread_id":"t1"}'
printf '%s\n' '{"type":"turn.started"}'
printf '%s\n' '{"type":"error","message":"Reconnecting... 1/5 (Selected model is at capacity. Please try a different model.)"}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"A Blocker in a.txt.\nFINDINGS: blocker=1 major=0 minor=1"}}'
cat "$0.end"
exit 0"#;

/// The end of a turn codex completed.
const COMPLETED: &str = r#"{"type":"turn.completed","usage":{"input_tokens":1,"cached_input_tokens":0,"output_tokens":1}}"#;

/// The end of a turn codex failed.
const FAILED: &str =
    r#"{"type":"turn.failed","error":{"message":"stream disconnected before completion"}}"#;

fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

/// An `in_use` code run of `task` with one commit to review, read by the codex stand-in alone,
/// whose turn ends with `end`.
fn diff_round(task: &str, end: &str) -> Response {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let branch = format!("makiba/{task}");
    let worktree = root.join("workers/p").join(task);
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &makiba::daemon::run_repo::dir(&state.join("settings"), task),
        &worktree,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("in_use"),
            branch: Some(&branch),
            ..Default::default()
        })
        .unwrap();
    let spawn = format!("{task}-s1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    let worker = issue_key(
        &w,
        Role::Worker,
        &format!("w-{task}"),
        Some(run),
        Some(&spawn),
    )
    .unwrap();
    let bin = state.join("bin");
    std::fs::create_dir_all(bin.join("other")).unwrap();
    let other = bin.join("other/codex");
    common::exe::write(
        &other,
        format!("#!/bin/sh\nif [ \"$1\" = login ]; then exit 0; fi\n{OTHER}\n"),
    );
    std::fs::write(other.with_extension("end"), format!("{end}\n")).unwrap();
    // No fresh session: codex's answer is the round's.
    let same = bin.join("same/claude");
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other, same)
    .with_review_boundary(pass_through(&state))
    .with_review_waits(vec![Duration::from_millis(5); 3]);
    std::fs::write(worktree.join("a.txt"), "a\n").unwrap();
    git(&worktree, &["add", "a.txt"]);
    git(&worktree, &["commit", "-q", "-m", "a"]);
    door.handle(Some(&worker), "review", json!({"kind": "diff"}), None, true)
}

/// 1. A reconnect notice followed by a completed turn and exit 0: the round passes on codex's own
///    answer, its Blocker included, in one attempt.
#[test]
fn a_reconnect_the_reader_got_past_is_judged_on_its_answer() {
    let v = diff_round("rf1", COMPLETED).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "codex", "{v}");
    assert_eq!(v["attempts"], 1, "{v}");
    assert_eq!(
        v["findings"],
        json!({"blocker": 1, "major": 0, "minor": 1}),
        "{v}"
    );
}

/// 2. The same run ending with `turn.failed`: not established, in one attempt.
#[test]
fn a_reconnect_then_a_failed_turn_is_still_not_established() {
    let v = diff_round("rf2", FAILED).unwrap();
    assert_eq!(v["verdict"], "not-established", "{v}");
    assert_eq!(v["reader"], "codex", "{v}");
    assert_eq!(v["attempts"], 1, "{v}");
}
