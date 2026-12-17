//! Issue 2348: when the other model's program fails on its login (a token refresh, a 401) and a
//! fresh session reads instead, makibad tells the secretary once per window, naming the program
//! and its error. Built like tests/review_capacity_fallback_2214.rs: the door in this process,
//! stand-in readers, a pass-through boundary.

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

/// Codex: its token refresh fails before it reads anything.
const OTHER_AUTH: &str = r#"printf '%s\n' '{"type":"error","message":"token refresh failed: refresh token was revoked (401)"}'
exit 1"#;

/// Codex: at capacity, no login trouble.
const OTHER_CAPACITY: &str = r#"printf '%s\n' '{"type":"error","message":"Selected model is at capacity. Please try a different model."}'
exit 1"#;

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

/// A door on an `in_use` code run of `task` with one commit, codex as `other_body` and the fresh
/// session as `same_body`.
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

/// The bodies of the notices makibad sent the secretary.
fn notices(task: &str) -> Vec<String> {
    let c = rusqlite::Connection::open(root().join(format!("state-{task}")).join("state.db"))
        .unwrap();
    let mut q = c
        .prepare(
            "SELECT body FROM messages WHERE sender = 'makibad' AND recipient = 'secretary'
             ORDER BY id",
        )
        .unwrap();
    q.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
}

/// A token-refresh failure of codex in two rounds within the window: the fresh session reads both,
/// and exactly one notice reaches the secretary, naming the program and its error.
#[test]
fn a_failed_login_of_the_other_program_is_told_once_per_window() {
    let (door, worker) = door_with("an1", OTHER_AUTH, SAME_READS_NO_FINDINGS);
    for round in 1..=2 {
        let v = diff(&door, &worker).unwrap();
        assert_eq!(v["reader"], "fresh-session", "{v}");
        assert_eq!(v["round"], round, "{v}");
        assert!(
            v["fallback_reason"]
                .as_str()
                .unwrap()
                .contains("codex failed"),
            "{v}"
        );
    }
    let n = notices("an1");
    assert_eq!(n.len(), 1, "{n:?}");
    assert!(n[0].contains("codex"), "{n:?}");
    assert!(n[0].contains("token refresh failed"), "{n:?}");
}

/// A fallback for another cause (capacity) tells the secretary nothing.
#[test]
fn a_fallback_for_another_cause_is_not_told() {
    let (door, worker) = door_with("an2", OTHER_CAPACITY, SAME_READS_NO_FINDINGS);
    let v = diff(&door, &worker).unwrap();
    assert_eq!(v["reader"], "fresh-session", "{v}");
    assert!(notices("an2").is_empty());
}
