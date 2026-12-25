//! Issue 2810: a short round on words alone (Issue 2431) does not run past a finding the last round
//! left: one an extension was asked about and did not answer, or one its answer lists and does not
//! count. Its clean answer would hide the finding from the merge gate.
//!
//! The world is that of `tests/review_extension_2414.rs`, cut down: the door runs in this process
//! on the stand-in base, and the reader is a stand-in script that answers what the test put in its
//! reply file. Nothing waits on a clock.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

const PERSON_KEY: &str = "6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f6f";
const CLEAN: &str = "FINDINGS: blocker=0 major=0 minor=0";
const MAJOR: &str = "[Major] file.txt:1 - a finding - a fix";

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

fn write(dir: &Path, name: &str, text: &str) {
    let p = dir.join(name);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// The root of the organization's folders, made once per process. Its project has a word list, so
/// that a change of `words/` alone may have a short round.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        write(&repo, ".github/trust-paths", "trusted/\n");
        write(&repo, ".makiba/word-paths", "words/\n");
        write(&repo, "words/en.tsv", "key\thello\n");
        write(&repo, "file.txt", "first\n");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        let origin = origin.to_string_lossy();
        git(&root, &["init", "-q", "--bare", &origin]);
        git(&repo, &["remote", "add", "origin", &origin]);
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
        }
        root
    })
}

/// A stand-in program `body`, logged in.
fn stand_in(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let script = format!("#!/bin/sh\nif [ \"$1\" = login ]; then exit 0; fi\n{body}\n");
    common::exe::write(path, script);
}

struct Org {
    worktree: PathBuf,
    door: Door,
    worker: String,
    other: PathBuf,
}

fn org(task: &str) -> Org {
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
    let name = format!("w-{task}");
    let worker = issue_key(&w, Role::Worker, &name, Some(run), Some(&spawn)).unwrap();
    let other = state.join("bin/other/codex");
    let same = state.join("bin/same/claude");
    stand_in(&other, "cat \"$0.reply\"");
    stand_in(&same, "exit 1");
    let boundary = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(boundary.parent().unwrap()).unwrap();
    common::exe::write(
        &boundary,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same)
    .with_review_boundary(boundary);
    Org {
        worktree,
        door,
        worker,
        other,
    }
}

impl Org {
    /// A diff round on a new commit of `name`, whose reader read the diff and answers `text`.
    fn diff(&self, name: &str, text: &str) -> Response {
        write(&self.worktree, name, &format!("key\t{name}\n"));
        git(&self.worktree, &["add", name]);
        git(&self.worktree, &["commit", "-q", "-m", name]);
        let read = |file: &str| {
            json!({"type": "item.completed", "item": {"type": "command_execution",
                   "command": format!("cat {file}"), "exit_code": 0, "status": "completed"}})
        };
        let said = json!({"type": "item.completed",
                          "item": {"type": "agent_message", "text": text}});
        let out = format!(
            "{}\n{}\n{said}\n",
            read("MAKIBA_REVIEW.diff"),
            read("MAKIBA_SHORT.diff")
        );
        std::fs::write(self.other.with_extension("reply"), out).unwrap();
        let args = json!({"kind": "diff"});
        self.door
            .handle(Some(&self.worker), "review", args, None, true)
    }

    /// The round, which must run; its answer.
    fn round(&self, name: &str, text: &str) -> Value {
        let r = self.diff(name, text);
        let r = r.unwrap_or_else(|e| panic!("round refused: {e:?}"));
        assert_eq!(r["verdict"], "passed", "{r}");
        r
    }
}

/// A Major in the fourth round, then a fifth, the task's last, that answers `last`; then a change
/// of words alone, which has a short round or is refused.
fn words_after(task: &str, last: &str, short: bool) {
    let o = org(task);
    for name in ["a1.txt", "a2.txt", "a3.txt"] {
        o.round(name, CLEAN);
    }
    let major = format!("{MAJOR}\nFINDINGS: blocker=0 major=1 minor=0");
    o.round("a4.txt", &major);
    let r = o.round("a5.txt", &format!("{last}\n{CLEAN}"));
    assert_eq!(r["round"], 5, "{r}");
    match o.diff("words/en.tsv", CLEAN) {
        Ok(r) if short => assert_eq!(r["extension"]["form"], "words-only", "{r}"),
        Err(e) if !short && e.kind == ErrorKind::Conflict => {
            assert!(e.message.contains("REVIEW_ROUND_DENIED"), "{}", e.message)
        }
        other => panic!("{task}: {other:?}"),
    }
}

#[test]
fn words_after_a_round_that_left_a_carried_finding_open_get_no_short_round() {
    words_after("sr-open", "FIX F1: open - still so", false);
}

#[test]
fn words_after_a_round_that_listed_a_major_and_did_not_count_it_get_no_short_round() {
    let last = "FIX F1: answered\n[Major] file.txt:2 - another - a fix";
    words_after("sr-listed", last, false);
}

#[test]
fn words_after_a_round_that_answered_the_carried_finding_get_a_short_round() {
    words_after("sr-answered", "FIX F1: answered", true);
}
