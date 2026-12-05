//! Issue 1133: the design reader's prompt, the worker rules and the issue skill state the signals
//! of a split themselves and name no document for them. One list of strings is asked of all three,
//! so the three copies cannot drift apart unseen.
//!
//! The prompt is read as a stand-in reader receives it from the door, which runs in this process on
//! the stand-in base; the worker rules as the agent reads them (`write_rules` into a temporary share
//! folder); the skill from the repository.

mod common;

use makiba::agents::{Role as AgentRole, rules_path, write_rules};
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

/// The five signals and the two sentences that bound them.
const SIGNALS: [&str; 7] = [
    "(1) two behaviours a user would notice that could each land and be useful alone",
    "(2) groups of assertions in the declared test that could fail for separate causes in other modules",
    "(3) two existing owners of separate duties extended, not one owner and its callers",
    "(4) a part that waits for another open task or carries a risk another task closes, while the rest does not",
    "(5) a part that must change a test helper, `.github/`, the merge gate or the acceptance checker while the rest does not",
    "These are judgments found in the code, not counts",
    "A part that no declared test of its own can show, or that is useful only with the rest, stays with it",
];

/// A design note long enough for the door's floor that names no file.
const NOTE: &str = "# Design\nOne change. The reasons, the tests that check it and what is left out are all in this note, so that the reader needs nothing but the committed head and the note itself to judge the design; no other file holds any part of it";

/// The "other" stand-in: it keeps its last argument (the prompt), reads the note, and answers.
const READER: &str = r#"#!/bin/sh
if [ "$1" = login ]; then exit 0; fi
for a in "$@"; do last=$a; done
printf '%s' "$last" > "$0.prompt"
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_DESIGN.md","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: blocker=0 major=0 minor=0"}}'
"#;

fn assert_states(what: &str, text: &str, absent: &[&str]) {
    for signal in SIGNALS {
        assert!(
            text.contains(signal),
            "{what} does not state the signal {signal:?}"
        );
    }
    for name in absent {
        assert!(
            !text.contains(name),
            "{what} names a document for the cut: {name:?}"
        );
    }
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The part of `text` from the heading `start` up to the next second-level heading.
fn section<'a>(what: &str, text: &'a str, start: &str) -> &'a str {
    let at = text
        .find(start)
        .unwrap_or_else(|| panic!("{what} has no {start:?}"));
    let rest = &text[at + start.len()..];
    &rest[..rest.find(" ## ").unwrap_or(rest.len())]
}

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
        std::fs::write(&key, format!("{}\n", "5e".repeat(32))).unwrap();
        // SAFETY: every test that reads the environment calls this first; the first sets it, once.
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

#[test]
fn the_design_prompt_states_the_signals_and_names_no_document() {
    let root = root();
    let state = root.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let worktree = root.join("workers/p/cs1");
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &makiba::daemon::run_repo::dir(&state.join("settings"), "cs1"),
        &worktree,
        "makiba/cs1",
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    std::fs::write(worktree.join("a.txt"), "a\n").unwrap();
    git(&worktree, &["add", "a.txt"]);
    git(&worktree, &["commit", "-q", "-m", "a"]);
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: "cs1",
            project_slug: "p",
            status: Some("in_use"),
            branch: Some("makiba/cs1"),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, 'cs1-s1', 'code', 'fake', 'the brief', ?2, 'verified')",
            rusqlite::params![run, worktree.to_string_lossy()],
        )
        .unwrap();
    let worker = issue_key(&w, Role::Worker, "w-cs1", Some(run), Some("cs1-s1")).unwrap();
    let reader = state.join("bin/other/codex");
    let boundary = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(reader.parent().unwrap()).unwrap();
    std::fs::create_dir_all(boundary.parent().unwrap()).unwrap();
    common::exe::write(&reader, READER);
    // A stand-in boundary that runs what follows `--`.
    common::exe::write(
        &boundary,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(reader.clone(), state.join("bin/same/claude"))
    .with_review_boundary(boundary);

    let v = door
        .handle(
            Some(&worker),
            "review",
            json!({"kind": "design", "note": NOTE}),
            None,
            true,
        )
        .unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "codex", "{v}");
    let prompt = std::fs::read_to_string(reader.with_extension("prompt")).unwrap();
    assert!(prompt.contains("MAKIBA_DESIGN.md"), "{prompt}");
    assert_states(
        "the design prompt",
        &prompt,
        &["task-cut", "section 5", "docs/design"],
    );
}

#[test]
fn the_worker_rules_state_the_signals_and_name_no_document() {
    let root = root();
    write_rules(AgentRole::Worker).expect("write the worker rules");
    let path = rules_path(AgentRole::Worker);
    assert!(path.starts_with(root), "{}", path.display());
    let text = collapse(&std::fs::read_to_string(&path).unwrap());
    assert_states(
        "the section \"The review\" of the worker rules",
        section("the worker rules", &text, "## The review"),
        &["task-cut", "section 5"],
    );
}

#[test]
fn the_issue_skill_states_the_signals_and_names_no_document() {
    let rel = "skills/issue/SKILL.md";
    let text = collapse(
        &std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)).unwrap(),
    );
    assert_states(
        "the section \"Slices of a cut\" of skills/issue/SKILL.md",
        section(rel, &text, "## Slices of a cut"),
        &["task-cut"],
    );
    assert!(!text.contains("task-cut"), "{rel} names the document");
}
