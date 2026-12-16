//! Issue 2214, diff review round 1: with both readers there, a codex at capacity falls back to the
//! fresh session. When the fresh session cannot review either (it fails before it read anything),
//! the pass is still one whose reader was unavailable, so the round waits and tries again, and the
//! codex that is back reads it. A fresh session that read the change and failed on its own answer
//! is judged as before: not established, in one attempt, counted.
//!
//! Built like tests/review_capacity_retry_2214.rs: the door in this process, stand-in readers, a
//! pass-through boundary, and waits of a few milliseconds through `Door::with_review_waits`.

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
const PERSON_KEY: &str = "7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b7b";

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

/// Codex: at capacity on its first call, then it reads the diff and answers.
const OTHER: &str = r#"if [ ! -e "$0.once" ]; then
  : > "$0.once"
  printf '%s\n' '{"type":"error","message":"Reconnecting... 1/5 (Selected model is at capacity. Please try a different model.)"}'
  exit 1
fi
printf '%s\n' '{"type":"turn.started"}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: blocker=0 major=0 minor=0"}}'"#;

/// The fresh session that fails before it reads anything, for a cause that is not its capacity.
const SAME_UNUSABLE: &str =
    "cat > /dev/null\necho 'Invalid API key - please run /login' >&2\nexit 1";

/// The fresh session that reads the diff and ends with no FINDINGS line.
const SAME_READS_NO_FINDINGS: &str = r#"cat > /dev/null
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"u1","name":"Read","input":{"file_path":"MAKIBA_REVIEW.diff"}}]}}'
printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","content":"the diff"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"I could not finish the review"}'"#;

fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

fn stand_in(path: &Path, body: &str) {
    let script = format!("#!/bin/sh\nif [ \"$1\" = login ]; then exit 0; fi\n{body}\n");
    common::exe::write(path, script);
}

/// A door on an `in_use` code run of `task` with one commit, codex as `OTHER` and the fresh
/// session as `same`.
fn door(task: &str, same_body: &str) -> (Door, String) {
    door_with(task, OTHER, same_body)
}

/// `door` with codex as `other_body`.
fn door_with(task: &str, other_body: &str, same_body: &str) -> (Door, String) {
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
    std::fs::create_dir_all(bin.join("same")).unwrap();
    let other = bin.join("other/codex");
    let same = bin.join("same/claude");
    stand_in(&other, other_body);
    stand_in(&same, same_body);
    std::fs::write(worktree.join("a.txt"), "a\n").unwrap();
    git(&worktree, &["add", "a.txt"]);
    git(&worktree, &["commit", "-q", "-m", "a"]);
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other, same)
    .with_review_boundary(pass_through(&state))
    .with_review_waits(vec![Duration::from_millis(5); 3]);
    (door, worker)
}

fn diff(door: &Door, worker: &str) -> Response {
    door.handle(Some(worker), "review", json!({"kind": "diff"}), None, true)
}

/// Codex at capacity, then a fresh session that cannot review: the round tries again, and codex
/// reads it on the second pass.
#[test]
fn a_reader_at_capacity_is_retried_when_the_fallback_cannot_review() {
    let (door, worker) = door("cf1", SAME_UNUSABLE);
    let v = diff(&door, &worker).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "codex", "{v}");
    assert_eq!(v["round"], 1, "{v}");
    assert_eq!(v["attempts"], 2, "{v}");
}

/// Codex at capacity, then a fresh session that read the change and gave no findings: judged on
/// that answer, as before, and counted.
#[test]
fn a_fallback_that_read_the_change_is_judged_on_its_answer() {
    let (door, worker) = door("cf2", SAME_READS_NO_FINDINGS);
    let v = diff(&door, &worker).unwrap();
    assert_eq!(v["verdict"], "not-established", "{v}");
    assert_eq!(v["reader"], "fresh-session", "{v}");
    assert_eq!(v["attempts"], 1, "{v}");
    assert!(v.get("counted").is_none(), "{v}");
    let v = diff(&door, &worker).unwrap();
    assert_eq!(v["round"], 2, "{v}");
}

/// Codex that reconnected, went on and read the change, then failed for another cause: its last
/// error is what is judged, so the round is not established in one attempt and counted, not
/// retried and left uncounted on the earlier notice.
#[test]
fn a_reconnect_the_reader_got_past_does_not_make_a_later_failure_unavailable() {
    let (door, worker) = door_with("cf3", RECOVERED_THEN_FAILED, SAME_UNUSABLE);
    let v = diff(&door, &worker).unwrap();
    assert_eq!(v["verdict"], "not-established", "{v}");
    assert_eq!(v["reader"], "codex", "{v}");
    assert_eq!(v["attempts"], 1, "{v}");
    assert_eq!(v["reason"], "the turn failed: tool call limit", "{v}");
    assert!(v.get("counted").is_none(), "{v}");
    let v = diff(&door, &worker).unwrap();
    assert_eq!(v["round"], 2, "{v}");
}

/// Codex that reconnected, went on, read the change, found a Blocker and exited 0: that run is no
/// unavailable reader, so no fresh session's clean pass stands in for it and no retry runs. It is
/// judged as before Issue 2214 (an error event in its stream: not established, counted).
#[test]
fn a_reader_that_got_past_a_reconnect_and_finished_is_not_replaced() {
    let (door, worker) = door_with("cf4", RECOVERED_AND_FINISHED, SAME_CLEAN);
    let v = diff(&door, &worker).unwrap();
    assert_eq!(v["reader"], "codex", "{v}");
    assert_ne!(v["verdict"], "unavailable", "{v}");
    assert_ne!(
        v["findings"],
        json!({"blocker": 0, "major": 0, "minor": 0}),
        "{v}"
    );
    assert_eq!(v["attempts"], 1, "{v}");
    assert!(v.get("fallback_reason").is_none(), "{v}");
    assert!(v.get("counted").is_none(), "{v}");
}

/// Codex: a reconnect notice, then it reads the diff, finds a Blocker and exits 0.
const RECOVERED_AND_FINISHED: &str = r#"printf '%s\n' '{"type":"turn.started"}'
printf '%s\n' '{"type":"error","message":"Reconnecting... 1/5 (Selected model is at capacity. Please try a different model.)"}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"[Blocker] a.txt:1 - wrong - fix\nFINDINGS: blocker=1 major=0 minor=0"}}'"#;

/// The fresh session that reads the diff and finds nothing.
const SAME_CLEAN: &str = r#"cat > /dev/null
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"u1","name":"Read","input":{"file_path":"MAKIBA_REVIEW.diff"}}]}}'
printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","content":"the diff"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0"}'"#;

/// Codex: a reconnect notice, then it reads the diff, then its turn fails for another cause.
const RECOVERED_THEN_FAILED: &str = r#"printf '%s\n' '{"type":"turn.started"}'
printf '%s\n' '{"type":"error","message":"Reconnecting... 1/5 (Selected model is at capacity. Please try a different model.)"}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"turn.failed","error":{"message":"the turn failed: tool call limit"}}'
exit 1"#;
