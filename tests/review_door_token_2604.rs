//! Issue 2604: a review's answer that carries a live door token is withheld, as one with a makiba
//! key is. makibad stores only the tokens' hashes, so the answer is compared with those.
//!
//! Built like `tests/review_answer_turn.rs`: the door runs in this process on the stand-in base and
//! is called as a tool, the readers are stand-in scripts, and a stand-in boundary runs what follows
//! `--`. One test, since it sets the process's environment.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key, sha256_hex};
use makiba::daemon::run_repo;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

const FINDINGS: &str = "FINDINGS: blocker=0 major=0 minor=0";

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(args)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?}: {err}");
}

/// A stand-in program: it is logged in, and else runs `body`.
fn stand_in(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    common::exe::write(
        path,
        format!("#!/bin/sh\nif [ \"$1\" = login ]; then exit 0; fi\n{body}\n"),
    );
}

/// A codex that read the diff and says `text`, then its findings.
fn says(text: &str) -> String {
    [
        json!({"type": "turn.started"}),
        json!({"type": "item.completed", "item": {"type": "command_execution",
               "command": "cat MAKIBA_REVIEW.diff", "exit_code": 0, "status": "completed"}}),
        json!({"type": "item.completed", "item": {"type": "agent_message", "text": text}}),
        json!({"type": "item.completed", "item": {"type": "agent_message", "text": FINDINGS}}),
    ]
    .iter()
    .map(|l| format!("printf '%s\\n' '{l}'\n"))
    .collect()
}

/// The fresh session's stand-in: it reads the diff once and finds nothing.
fn same_ok() -> String {
    let lines = [
        json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "u1",
               "name": "Read", "input": {"file_path": "MAKIBA_REVIEW.diff"}}]}}),
        json!({"type": "user", "message": {"content": [{"type": "tool_result",
               "tool_use_id": "u1", "content": "the diff"}]}}),
        json!({"type": "result", "subtype": "success", "is_error": false, "result": FINDINGS}),
    ];
    let said: String = lines
        .iter()
        .map(|l| format!("printf '%s\\n' '{l}'\n"))
        .collect();
    format!("cat > /dev/null\n{said}")
}

#[test]
fn an_answer_with_a_live_door_token_is_withheld() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let (repo, state) = (root.join("repos/p"), root.join("state"));
    let worktree = root.join("workers/p/t1");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    // SAFETY: the only test of this process, before it starts a thread.
    unsafe {
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        std::env::set_var("MAKIBA_PERSON_KEY", root.join("person.key"));
    }
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("file.txt"), "first\n").unwrap();
    git(&repo, &["add", "file.txt"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let origin = root.join("origin.git").display().to_string();
    git(&root, &["init", "-q", "--bare", &origin]);
    git(&repo, &["remote", "add", "origin", &origin]);
    git(&repo, &["push", "-q", "origin", "main"]);
    git(&repo, &["fetch", "-q", "origin"]);
    run_repo::create(
        &repo,
        &run_repo::dir(&state.join("settings"), "t1"),
        &worktree,
        "makiba/t1",
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    std::fs::write(worktree.join("a.txt"), "a\n").unwrap();
    git(&worktree, &["add", "a.txt"]);
    git(&worktree, &["commit", "-q", "-m", "a"]);

    let db = state.join("state.db");
    let w = StateWriter::open(&db).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: "t1",
            project_slug: "p",
            status: Some("in_use"),
            branch: Some("makiba/t1"),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 's1', 'code', 'fake', 'the brief', ?2, 'verified')",
            rusqlite::params![run, worktree.to_string_lossy()],
        )
        .unwrap();
    let worker = issue_key(&w, Role::Worker, "w-t1", Some(run), Some("s1")).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, Some("s2")).unwrap();
    let revoked = issue_key(&w, Role::Curator, "curator", None, Some("s3")).unwrap();
    w.conn()
        .execute(
            "UPDATE agents SET revoked_at = '2026-01-01T00:00:00.000Z' WHERE spawn_id = 's3'",
            [],
        )
        .unwrap();

    let (other, same) = (state.join("bin/other/codex"), state.join("bin/same/claude"));
    let boundary = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(boundary.parent().unwrap()).unwrap();
    common::exe::write(
        &boundary,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    stand_in(&other, &says("nothing"));
    stand_in(&same, &same_ok());
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same)
    .with_review_boundary(boundary);
    let review = |body: &str| -> Value {
        stand_in(&other, body);
        // Each round is the task's first: the allowance of rounds is not this test's subject.
        w.conn()
            .execute("DELETE FROM events WHERE kind LIKE 'codex_round%'", [])
            .unwrap();
        door.handle(Some(&worker), "review", json!({"kind": "diff"}), None, true)
            .unwrap()
    };

    // A digest and a token that opens nothing any more are no door token.
    let harmless = format!("the digest {} and {revoked}", sha256_hex("a file"));
    let v = review(&says(&harmless));
    assert_eq!(v["verdict"], "passed", "{v}");
    assert!(v["text"].as_str().unwrap().contains(&harmless), "{v}");

    // The worker's own token, and another agent's with more hex digits on both its sides.
    for (token, text) in [
        (&worker, format!("it is {worker}.")),
        (&secretary, format!("it is 0a{secretary}f0")),
    ] {
        let v = review(&says(&text));
        assert_eq!(v["verdict"], "not-established", "{v}");
        assert!(!v.to_string().contains(token.as_str()), "{v}");
        let reason = v["reason"].as_str().unwrap_or_default();
        assert!(reason.contains("withheld"), "{v}");
        assert!(reason.contains("a door token"), "{v}");
    }

    // In what a reader that failed said, which the answer gives as the reason of the fallback.
    let v = review(&format!("echo 'no model for {secretary}' >&2\nexit 1"));
    assert_eq!(v["reader"], "fresh-session", "{v}");
    assert_eq!(v["verdict"], "passed", "{v}");
    assert!(!v.to_string().contains(&secretary), "{v}");
    assert!(v.to_string().contains("a door token"), "{v}");
}
