//! Issue 1103: a diff round shows the reader every submodule revision change of the change under
//! review, whatever a `.gitmodules` `ignore` setting says. A refactor-only claim lands on a
//! passed round, so a moved dependency the reader could not see would land unread.
//!
//! The world is that of `tests/review_diff_note.rs` (helpers copied): the door's verb `review` on
//! a run repository with stand-in readers named to the door with `Door::with_review_programs`,
//! and a stand-in boundary that runs what follows `--`. The other reader's stand-in copies the
//! diff file it was given beside itself.

mod common;

use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, Response, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

const A: &str = "1111111111111111111111111111111111111111";
const B: &str = "2222222222222222222222222222222222222222";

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

/// The root of the organization's folders, made once per process. The project's base holds a
/// submodule `lib` at `A` that `.gitmodules` marks `ignore = all`.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        let repo = root.join("repos/p");
        std::fs::create_dir_all(repo.join("lib")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("calc.py"), "def add(a, b):\n    return a + b\n").unwrap();
        std::fs::write(
            repo.join(".gitmodules"),
            "[submodule \"lib\"]\n\tpath = lib\n\turl = ../lib\n\tignore = all\n",
        )
        .unwrap();
        git(&repo, &["add", "calc.py", ".gitmodules"]);
        git(
            &repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{A},lib"),
            ],
        );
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

/// What the "other" stand-in does when asked to review: it keeps the diff file it was given
/// beside itself, and answers with a clean findings line.
const OTHER_OK: &str = r#"cp MAKIBA_REVIEW.diff "$0.seen"
printf '%s\n' '{"type":"item.completed","item":{"type":"command_execution","command":"cat MAKIBA_REVIEW.diff","exit_code":0,"status":"completed"}}'
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"FINDINGS: blocker=0 major=0 minor=0"}}'"#;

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

/// A stand-in program at `path`: it answers `login status` with `login`, and else runs `body`.
fn stand_in(path: &Path, login: i32, body: &str) {
    let script = format!("#!/bin/sh\nif [ \"$1\" = login ]; then exit {login}; fi\n{body}\n");
    common::exe::write(path, script);
}

struct Org {
    worktree: PathBuf,
    door: Door,
    worker: String,
    other: PathBuf,
}

/// An `in_use` code run of `task` with its own repository on `makiba/<task>`, the worker's key,
/// and the other reader's stand-in, logged in.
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
    stand_in(&same, 0, "exit 1");
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Stub::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same)
    .with_review_boundary(pass_through(&state));
    Org {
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
}

/// A commit declared refactor-only that restructures a file and moves the ignored submodule: the
/// reader's diff names the submodule's move from `A` to `B`.
#[test]
fn a_moved_submodule_marked_ignore_all_is_in_the_readers_diff() {
    let o = org("sm1");
    std::fs::write(
        o.worktree.join("calc.py"),
        "def add(a, b):\n    total = a + b\n    return total\n",
    )
    .unwrap();
    git(&o.worktree, &["add", "calc.py"]);
    git(
        &o.worktree,
        &["update-index", "--cacheinfo", &format!("160000,{B},lib")],
    );
    git(
        &o.worktree,
        &[
            "commit",
            "-q",
            "-m",
            "refactor add\n\nRefactor-Only: name the sum before returning it",
        ],
    );
    let v = o.review(json!({"kind": "diff"})).unwrap();
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["refactor_claimed"], json!(true), "{v}");
    let seen = std::fs::read_to_string(o.other.with_extension("seen"))
        .expect("the reader got no diff file");
    assert!(seen.contains("calc.py"), "{seen}");
    assert!(
        seen.contains(&format!("Subproject commit {A}"))
            && seen.contains(&format!("Subproject commit {B}")),
        "the submodule's move is not in the reader's diff:\n{seen}"
    );
}
