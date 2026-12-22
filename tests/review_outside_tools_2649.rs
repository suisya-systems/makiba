//! Issue 2649: makibad starts the codex reader with codex's own outside tools off.
//!
//! codex starts by itself a tool server for the apps of the account it is signed in with
//! (`codex_apps`), and takes the account's plugins, which can bring tool servers of their own. A
//! reader reads text that may be meant for it, so it is given neither: each start of the codex
//! reader turns both features off in its arguments.
//!
//! Built like tests/review_read_boundary.rs: the door in this process on the stand-in base, a
//! stand-in codex, and a stand-in boundary that records its arguments and runs what follows `--`.
//! What codex does with these arguments is measured by `scripts/probes/codex-outside-tools.py`.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::json;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

/// The features a codex reader may not have.
const OFF: [&str; 2] = ["apps", "plugins"];

/// A codex that is signed in, reads the diff and answers.
const CODEX: &str = r#"#!/bin/sh
if [ "$1" = login ]; then exit 0; fi
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: blocker=0 major=0 minor=0"}}'
"#;

/// A boundary that writes its arguments, NUL-separated, to a file of its own, then runs what
/// follows the first `--`.
const BOUNDARY: &str = r#"#!/bin/sh
printf '%s\0' "$@" > "$0.argv.$$"
while [ $# -gt 0 ]; do a=$1; shift; [ "$a" = -- ] && break; done
exec "$@"
"#;

fn git(dir: &Path, args: &[&str]) {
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
}

/// The arguments of each start of codex as a reader: what follows `--` and the program in each
/// call of the boundary, where the first is `exec`.
fn codex_starts(boundary: &Path, codex: &Path) -> Vec<Vec<String>> {
    let prefix = format!("{}.argv.", boundary.file_name().unwrap().to_string_lossy());
    let mut out = vec![];
    for e in std::fs::read_dir(boundary.parent().unwrap()).unwrap() {
        let e = e.unwrap();
        if !e.file_name().to_string_lossy().starts_with(&prefix) {
            continue;
        }
        let text = String::from_utf8(std::fs::read(e.path()).unwrap()).unwrap();
        let argv: Vec<String> = text
            .strip_suffix('\0')
            .unwrap()
            .split('\0')
            .map(String::from)
            .collect();
        let at = argv.iter().position(|a| a == "--").unwrap();
        let command = &argv[at + 1..];
        if Path::new(&command[0]) == codex && command.get(1).is_some_and(|a| a == "exec") {
            out.push(command[1..].to_vec());
        }
    }
    out
}

#[test]
fn the_codex_reader_starts_with_the_accounts_apps_and_plugins_off() {
    let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    let repo = root.join("repos/p");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("file.txt"), "first\n").unwrap();
    git(&repo, &["add", "file.txt"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let origin = root.join("origin.git").to_string_lossy().into_owned();
    git(&root, &["init", "-q", "--bare", &origin]);
    git(&repo, &["remote", "add", "origin", &origin]);
    git(&repo, &["push", "-q", "origin", "main"]);
    git(&repo, &["fetch", "-q", "origin"]);
    let key = root.join("config/makiba/person.key");
    std::fs::create_dir_all(key.parent().unwrap()).unwrap();
    std::fs::write(&key, format!("{}\n", "7a".repeat(32))).unwrap();
    std::fs::create_dir_all(root.join("home/.codex")).unwrap();
    // SAFETY: the only test of this file, before it starts a thread.
    unsafe {
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        std::env::set_var("MAKIBA_PERSON_KEY", &key);
        std::env::set_var("MAKIBA_GATE_KEY", root.join("config/makiba/gate.key"));
        std::env::set_var("HOME", root.join("home"));
        std::env::remove_var("CODEX_HOME");
        std::env::remove_var("CLAUDE_CONFIG_DIR");
    }

    let state = root.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let worktree = root.join("workers/p/t1");
    makiba::daemon::run_repo::create(
        &repo,
        &makiba::daemon::run_repo::dir(&state.join("settings"), "t1"),
        &worktree,
        "makiba/t1",
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&state.join("state.db")).unwrap();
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
             VALUES (?1, 't1-s1', 'code', 'fake', 'the brief', ?2, 'verified')",
            rusqlite::params![run, worktree.to_string_lossy()],
        )
        .unwrap();
    let worker = issue_key(&w, Role::Worker, "w-t1", Some(run), Some("t1-s1")).unwrap();
    std::fs::write(worktree.join("a.txt"), "a\n").unwrap();
    git(&worktree, &["add", "a.txt"]);
    git(&worktree, &["commit", "-q", "-m", "a"]);

    let codex = root.join("bin/other/codex");
    let claude = root.join("bin/same/claude");
    let boundary = root.join("bin/boundary/bwrap");
    for (path, text) in [
        (&codex, CODEX),
        (&claude, "#!/bin/sh\ncat > /dev/null\nexit 1\n"),
        (&boundary, BOUNDARY),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        common::exe::write(path, text);
    }
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into())
        .with_review_programs(codex.clone(), claude)
        .with_review_boundary(boundary.clone());

    let v = door
        .handle(Some(&worker), "review", json!({"kind": "diff"}), None, true)
        .unwrap();
    assert_eq!(v["reader"], "codex", "{v}");

    let starts = codex_starts(&boundary, &codex);
    assert_eq!(starts.len(), 1, "{starts:?}");
    for argv in &starts {
        // The prompt is the last argument; the settings are the values of `-c` before it.
        let (_, options) = argv.split_last().unwrap();
        let settings: Vec<&str> = options
            .windows(2)
            .filter(|w| w[0] == "-c")
            .map(|w| w[1].as_str())
            .collect();
        for feature in OFF {
            let given: Vec<&&str> = settings
                .iter()
                .filter(|s| s.starts_with(&format!("features.{feature}=")))
                .collect();
            assert_eq!(
                given,
                [&format!("features.{feature}=false").as_str()],
                "the codex reader is not started with {feature} off: {options:?}"
            );
        }
        assert!(
            !options.iter().any(|a| a.starts_with("--enable")),
            "the codex reader is started with a feature turned on: {options:?}"
        );
    }
}
