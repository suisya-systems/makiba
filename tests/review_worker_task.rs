//! Issue 760: a worker's `review` call that carries `task` is read by its other fields. The door
//! refused any worker call with `task` as the secretary setting an allowance, even for kind
//! design. Now a worker's own task in `task` (or a null one) is read by `kind` and `note` as if it
//! were absent; a `task` naming another task, or one that is not a task name, is refused with a
//! message that names it, before a round is counted or a reader runs; `allowed` or `reason` from a
//! worker is still refused as setting an allowance.
//!
//! Built like `tests/review_diff_note.rs`: the door runs in this process on the stand-in base and
//! is called as a tool, the readers are stand-in scripts named to the door with
//! `Door::with_review_programs`, and a stand-in boundary runs what follows `--`.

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

/// Issue 909: the rest of a design note, so that a short one clears the floor of 200 bytes; it
/// names no file (no slash, no dot), so the door's path check finds nothing in it.
const REST: &str = "The reasons, the tests that check it and what is left out are all in this note, so that the reader needs nothing but the committed head and the note itself to judge the design; no other file holds any part of it";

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

struct Org {
    task: String,
    state: PathBuf,
    worktree: PathBuf,
    door: Door,
    worker: String,
    other: PathBuf,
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

/// 1. A design call with the worker's own task (or a null task) and a note runs a design round.
#[test]
fn a_design_call_with_its_own_task_runs() {
    let o = org("wt1");
    o.commit("a.txt");
    let v = o
        .review(json!({"task": o.task, "kind": "design", "note": format!("# Design\nthe plan\n\n{REST}")}))
        .unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["kind"], "design", "{v}");
    assert_eq!(o.started("design"), 1);
    let o = org("wt1n");
    o.commit("a.txt");
    let v = o
        .review(json!({"task": null, "kind": "design", "note": format!("# Design\nthe plan\n\n{REST}")}))
        .unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(o.started("design"), 1);
}

/// 2. A diff call with the worker's own task runs a diff round.
#[test]
fn a_diff_call_with_its_own_task_runs() {
    let o = org("wt2");
    o.commit("a.txt");
    let v = o.review(json!({"task": o.task, "kind": "diff"})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["round"], 1, "{v}");
    assert_eq!(o.started("diff"), 1);
}

/// 3. A `task` naming another task, or one that is not a task name, is refused with a message
///    that names the cause, before a round is counted or a reader runs.
#[test]
fn a_call_naming_another_task_is_refused_with_the_cause() {
    let o = org("wt3");
    o.commit("a.txt");
    match o.review(json!({"task": "wt-other", "kind": "design", "note": "# Design"})) {
        Err(e) => {
            assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
            assert!(e.message.contains("wt-other"), "{}", e.message);
            assert!(e.message.contains("own task"), "{}", e.message);
            assert!(!e.message.contains("allowance"), "{}", e.message);
        }
        Ok(v) => panic!("a review of another task was taken: {v}"),
    }
    for task in [
        json!(7),
        json!(true),
        json!({"id": o.task}),
        json!([o.task]),
    ] {
        match o.review(json!({"task": task, "kind": "diff"})) {
            Err(e) => {
                assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
                assert!(e.message.contains("task"), "{}", e.message);
                assert!(!e.message.contains("allowance"), "{}", e.message);
            }
            Ok(v) => panic!("task {task} was taken: {v}"),
        }
    }
    assert_eq!(o.started("design"), 0);
    assert_eq!(o.started("diff"), 0);
    assert!(reviews(&o.other).is_empty(), "a reader ran");
}

/// 4. `allowed` or `reason` from a worker is still refused as setting an allowance, with or
///    without its own task.
#[test]
fn a_worker_still_cannot_set_an_allowance() {
    let o = org("wt4");
    o.commit("a.txt");
    for args in [
        json!({"task": o.task, "kind": "diff", "allowed": 9}),
        json!({"kind": "diff", "reason": "more"}),
    ] {
        match o.review(args) {
            Err(e) => {
                assert_eq!(e.kind, ErrorKind::Denied, "{e:?}");
                assert!(e.message.contains("allowance"), "{}", e.message);
            }
            Ok(v) => panic!("a worker set an allowance: {v}"),
        }
    }
    assert_eq!(o.started("diff"), 0);
    assert!(reviews(&o.other).is_empty(), "a reader ran");
}
