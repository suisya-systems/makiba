//! Issue 2846 (line S-27): the person is asked about a symbolic link as a link. The push refuses a
//! link no trusted commit held; the record of the refusal says which of its files are links, and
//! the secretary's `admit` puts them to the person in those words, on the card too. An ordinary
//! file is recorded as before and shown as a file.
//!
//! The harness is a cut of that of tests/push_admitted_files_2185.rs: makibad, the door and the
//! push run in this process, and nothing certified what the test commits.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::tracked_files;
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::pending::PendingContext;
use makiba::screen::Words;
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@e"])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// `read` until it gives something; a cap only against a hang.
fn wait<T>(what: &str, read: impl Fn() -> Option<T>) -> T {
    let until = Instant::now() + WAIT;
    while Instant::now() < until {
        if let Some(v) = read() {
            return v;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("no {what} within {WAIT:?}");
}

/// The path of each file of a refusal's record, and whether it is marked as a link.
fn marks(files: &[Value]) -> Vec<(&str, bool)> {
    files
        .iter()
        .map(|f| (f["path"].as_str().unwrap(), f["link"] == true))
        .collect()
}

#[test]
fn a_refused_link_is_put_to_the_person_as_a_link() {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let repo = root.join("repos/p");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "alpha\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let origin = root.join("origin.git");
    let origin = origin.to_str().unwrap();
    git(&root, &["init", "-q", "--bare", origin]);
    git(&repo, &["remote", "add", "origin", origin]);
    git(&repo, &["push", "-q", "origin", "main"]);
    git(&repo, &["fetch", "-q", "origin"]);
    // SAFETY: the one test of this file sets them before it starts a thread.
    unsafe {
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
    }

    // A code run in review whose branch holds a link, a file with the same bytes, and a file.
    let state = root.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let db = state.join("state.db");
    let tree = root.join("workers/p/t");
    let gitdir = makiba::daemon::run_repo::dir(&state.join("settings"), "t");
    let hooks = state.join("git-hooks");
    makiba::daemon::run_repo::create(&repo, &gitdir, &tree, "makiba/t", "main", &hooks).unwrap();
    std::fs::create_dir_all(tracked_files::dir(&hooks, "t")).unwrap();
    let w = StateWriter::open(&db).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: "t",
            project_slug: "p",
            status: Some("review"),
            branch: Some("makiba/t"),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 't-s1', 'code', 'fake', 'the brief', ?2, 'verified')",
            rusqlite::params![run, tree.to_string_lossy()],
        )
        .unwrap();
    issue_key(&w, Role::Worker, "w-t", Some(run), Some("t-s1")).unwrap();
    let secretary = issue_key(&w, Role::Secretary, "secretary", None, None).unwrap();
    let door = Door::new(
        StateWriter::open(&db).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    );
    std::os::unix::fs::symlink("/etc/hosts", tree.join("l")).unwrap();
    std::fs::write(tree.join("same.txt"), "/etc/hosts").unwrap();
    std::fs::write(tree.join("made.bin"), "made\n").unwrap();
    git(&tree, &["add", "-A"]);
    git(&tree, &["commit", "-q", "--no-verify", "-m", "x"]);

    let conn = || Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let text = |sql: &str| -> Option<String> {
        conn()
            .query_row(sql, [], |r| r.get(0))
            .optional()
            .unwrap()
            .flatten()
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (dir, flag) = (state.clone(), stop.clone());
    let daemon =
        std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
    wait("first resync", || {
        text("SELECT kind FROM events WHERE kind = 'base_resynced' LIMIT 1")
    });
    let asked = door.handle(Some(&secretary), "push", json!({"task": "t"}), None, true);
    assert!(asked.is_ok(), "{asked:?}");
    let refused: Value = serde_json::from_str(&wait("refusal", || {
        text("SELECT payload_json FROM events WHERE kind = 'push_content_refused'")
    }))
    .unwrap();
    let args = json!({"task": "t", "reason": "the project keeps them"});
    let admitted = door
        .handle(Some(&secretary), "admit", args, None, true)
        .unwrap();
    stop.store(true, Ordering::SeqCst);
    daemon.join().unwrap().unwrap();

    // The record marks the link, and it alone: the file with its bytes has the same blob id.
    let files = refused["files"].as_array().unwrap();
    assert_eq!(
        marks(files),
        [("l", true), ("made.bin", false), ("same.txt", false)]
    );
    assert_eq!(files[0]["blob"], files[2]["blob"]);

    let id = admitted["pending_id"].as_i64().unwrap();
    let (question, context): (String, String) = conn()
        .query_row(
            "SELECT question, context_json FROM pending WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(
        question.contains("3 files (1 of them symbolic links)"),
        "{question}"
    );
    let context: Value = serde_json::from_str(&context).unwrap();
    let background = context["background"].as_str().unwrap();
    assert!(
        background.contains("is a link and not a file")
            && background.contains("\nsymbolic link \"l\": 10 bytes")
            && background.contains("\nfile \"same.txt\": 10 bytes"),
        "{background}"
    );
    // The card shows the same lines, under words that say what the mark means.
    let own = PendingContext::of(context)
        .own(id, "question", &question)
        .unwrap();
    let shown = own["shown"].as_array().unwrap();
    assert!(
        shown[0]
            .as_str()
            .unwrap()
            .starts_with("symbolic link \"l\": ")
    );
    assert!(
        shown[1]
            .as_str()
            .unwrap()
            .starts_with("file \"made.bin\": 5 bytes, ")
    );
    for lang in ["en", "ja"] {
        let q = Words::new(lang).get("own.admit.question").to_string();
        assert!(q.contains("symbolic link"), "{lang}: {q}");
    }
}
