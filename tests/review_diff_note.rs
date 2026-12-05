//! Issue 551: a diff round's `note` reaches the reader. The door's verb `review` with kind diff
//! and a note puts the note to the reader as the question of the worker or the secretary who
//! asked for the round, and asks the answer to address it; a diff round without a note and a
//! design round read as before. A note too long to go into the reader's prompt is refused before
//! a round is spent.
//!
//! Built like `tests/review_gate.rs`: the door runs in this process on the stand-in base and is
//! called as a tool, the readers are stand-in scripts named to the door with
//! `Door::with_review_programs`, and a stand-in boundary runs what follows `--`. The "other"
//! stand-in (codex) takes its prompt as its last argument; the "same" stand-in (`claude -p`) takes
//! it on stdin, which it keeps beside itself.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

/// The question of the round of 2026-11-26 that the reader never saw.
const QUESTION: &str = "Can the outermost node_modules folder now given to the reader hold anything of makiba's or the person's?";
/// The marker the prompt puts the question under.
const MARK: &str = "--- the question ---";
/// Issue 909: the rest of a design note, so that a short one clears the floor of 200 bytes; it
/// names no file (no slash, no dot), so the door's path check finds nothing in it.
const REST: &str = "The reasons, the tests that check it and what is left out are all in this note, so that the reader needs nothing but the committed head and the note itself to judge the design; no other file holds any part of it";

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
        git(
            root.as_path(),
            &["init", "-q", "--bare", &origin.to_string_lossy()],
        );
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let key = root.join("config/makiba/person.key");
        std::fs::create_dir_all(key.parent().unwrap()).unwrap();
        std::fs::write(&key, format!("{}\n", "5e".repeat(32))).unwrap();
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

/// What the "other" stand-in does when asked to review: it reads the diff and the design note
/// and answers with the findings line.
const OTHER_OK: &str = r#"printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_DESIGN.md","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: blocker=0 major=0 minor=0"}}'"#;

/// What the "same" stand-in does: it keeps its stdin (the prompt), reads once, and answers.
const SAME_OK: &str = r#"cat > "$0.stdin"
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"u1","name":"Read","input":{"file_path":"MAKIBA_REVIEW.diff"}}]}}'
printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"u1","content":"the diff"}]}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"FINDINGS: blocker=0 major=0 minor=0"}'"#;

/// A stand-in boundary that runs what follows `--`.
fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

/// A stand-in program at `path`: each call appends its arguments, NUL-terminated, then a record
/// separator, to `<path>.args`; it answers `login status` with `login`, and else runs `body`.
fn stand_in(path: &Path, login: i32, body: &str) {
    let script = format!(
        "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\0' \"$a\"; done >> \"$0.args\"\nprintf '\\036' >> \"$0.args\"\nif [ \"$1\" = login ]; then exit {login}; fi\n{body}\n"
    );
    common::exe::write(path, script);
}

/// The review calls (not `login status`) a stand-in received: each its list of arguments.
fn reviews(path: &Path) -> Vec<Vec<String>> {
    let bytes = std::fs::read(path.with_extension("args")).unwrap_or_default();
    bytes
        .split(|b| *b == 0x1e)
        .filter(|c| !c.is_empty())
        .map(|c| {
            c.split(|b| *b == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect::<Vec<_>>()
        })
        .filter(|c| c.first().map(String::as_str) != Some("login"))
        .collect()
}

/// The prompt of the other reader's last review call: its last argument.
fn last_prompt(path: &Path) -> String {
    let calls = reviews(path);
    let last = calls.last().expect("the other reader was not called");
    last.last().cloned().unwrap_or_default()
}

struct Org {
    task: String,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    worker: String,
    other: PathBuf,
    same: PathBuf,
}

/// An `in_use` code run of `task` with its own repository on `makiba/<task>`, the worker's key,
/// and the stand-ins: the other reader logged in, the same model answering.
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
    stand_in(&other, 0, OTHER_OK);
    stand_in(&same, 0, SAME_OK);
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same.clone())
    .with_review_boundary(pass_through(&state));
    Org {
        task: task.into(),
        state,
        worktree,
        door,
        worker,
        other,
        same,
    }
}

impl Org {
    fn review(&self, args: Value) -> Response {
        self.door
            .handle(Some(&self.worker), "review", args, None, true)
    }

    fn commit(&self, name: &str) {
        std::fs::write(self.worktree.join(name), format!("{name}\n")).unwrap();
        git(&self.worktree, &["add", name]);
        git(&self.worktree, &["commit", "-q", "-m", name]);
    }

    fn started(&self, mode: &str) -> usize {
        let c = Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        c.query_row(
            "SELECT count(*) FROM events WHERE kind = 'codex_round_started'
             AND json_extract(payload_json, '$.task') = ?1
             AND json_extract(payload_json, '$.mode') = ?2",
            [&self.task, mode],
            |r| r.get::<_, i64>(0),
        )
        .unwrap() as usize
    }
}

/// 1. A diff round's note is in the prompt the other reader receives, as the caller's question
///    the answer is asked to address.
#[test]
fn a_diff_rounds_note_is_in_the_other_readers_prompt() {
    let o = org("dn1");
    o.commit("a.txt");
    let v = o.review(json!({"kind": "diff", "note": QUESTION})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "codex", "{v}");
    assert_eq!(o.started("diff"), 1);
    let p = last_prompt(&o.other);
    assert!(p.contains(QUESTION), "the note is not in the prompt: {p}");
    assert!(p.contains(MARK), "{p}");
    assert!(
        p.contains("QUESTION:"),
        "the answer is not asked to address it: {p}"
    );
    assert!(p.contains("MAKIBA_REVIEW.diff"), "{p}");
    assert!(p.contains("FINDINGS: blocker="), "{p}");
}

/// 2. When the fresh session reads instead, the note is in the prompt on its stdin.
#[test]
fn a_diff_rounds_note_is_in_the_fresh_sessions_prompt() {
    let o = org("dn2");
    o.commit("a.txt");
    stand_in(&o.other, 1, OTHER_OK);
    let v = o.review(json!({"kind": "diff", "note": QUESTION})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "fresh-session", "{v}");
    let stdin = std::fs::read_to_string(o.same.with_extension("stdin")).unwrap();
    assert!(
        stdin.contains(QUESTION),
        "the note is not in the prompt: {stdin}"
    );
    assert!(stdin.contains(MARK), "{stdin}");
    assert!(stdin.contains("QUESTION:"), "{stdin}");
}

/// 3. A diff round without a note, or with a blank one, puts no question; a design round's note
///    stays the design file and is not put as a question.
#[test]
fn without_a_note_and_for_a_design_no_question_is_put() {
    let o = org("dn3");
    o.commit("a.txt");
    for args in [
        json!({"kind": "diff"}),
        json!({"kind": "diff", "note": "  \n"}),
    ] {
        let v = o.review(args).unwrap();
        assert_eq!(v["verdict"], "passed", "{v}");
        let p = last_prompt(&o.other);
        assert!(!p.contains(MARK), "{p}");
        assert!(p.contains("MAKIBA_REVIEW.diff"), "{p}");
    }
    let v = o
        .review(json!({"kind": "design", "note": format!("# Design\n{QUESTION}\n\n{REST}")}))
        .unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    let p = last_prompt(&o.other);
    assert!(!p.contains(MARK), "{p}");
    assert!(!p.contains(QUESTION), "{p}");
    assert!(p.contains("MAKIBA_DESIGN.md"), "{p}");
}

/// 4. A diff note longer than the prompt can carry (32 KiB) is refused as usage before a round is
///    spent or a reader runs; one of exactly 32 KiB is put.
#[test]
fn a_diff_note_over_32_kib_is_refused_before_a_round() {
    let o = org("dn4");
    o.commit("a.txt");
    let long = "q".repeat(32 * 1024 + 1);
    match o.review(json!({"kind": "diff", "note": long})) {
        Err(e) => {
            assert_eq!(e.kind, ErrorKind::Usage, "{e:?}");
            assert!(e.message.contains("note"), "{}", e.message);
        }
        Ok(v) => panic!("a 32 KiB + 1 note was taken: {v}"),
    }
    assert_eq!(o.started("diff"), 0);
    assert!(reviews(&o.other).is_empty(), "a reader ran");
    let fits = "q".repeat(32 * 1024);
    let v = o.review(json!({"kind": "diff", "note": fits})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert!(last_prompt(&o.other).contains(&fits));
    assert_eq!(o.started("diff"), 1);
}
