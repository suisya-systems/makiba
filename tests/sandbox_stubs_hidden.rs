//! Issue 1428: the stubs Claude Code's sandbox mounts in a worker's worktree never show as untracked
//! files, in a project whose `.gitignore` does not name them, and a close still refuses over a real
//! file at one of their paths.
//!
//! The runs are prepared on the production path (`Prepare::pass`), without a daemon. A stub is made
//! as a session that ended badly leaves it on disk: an empty read-only regular file. The home, git's
//! configuration and its template folder are the test's own, so no ignore file of the person's hides
//! a stub.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::prepare::{Places, Prepare};
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::{ErrorKind, Role};
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

/// The paths the sandbox masks inside a worktree.
const STUBS: [&str; 23] = [
    ".bash_profile",
    ".bashrc",
    ".gitconfig",
    ".gitmodules",
    ".profile",
    ".ripgreprc",
    ".zprofile",
    ".zshrc",
    ".mcp.json",
    ".idea",
    ".vscode",
    ".claude/agents",
    ".claude/commands",
    ".claude/hooks",
    ".claude/launch.json",
    ".claude/loop.md",
    ".claude/output-styles",
    ".claude/routines",
    ".claude/scheduled_tasks.json",
    ".claude/settings.json",
    ".claude/settings.local.json",
    ".claude/skills",
    ".claude/workflows",
];

const IGNORE: &str = "node_modules/\n";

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

/// The test root with the project `p` at `repos/p`, pushed to a bare origin, and the environment
/// every test of this process reads; made once.
fn root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for f in ["share", "workers", "docs", "home", "xdg", "template/info"] {
            std::fs::create_dir_all(root.join(f)).unwrap();
        }
        std::fs::write(root.join("template/info/exclude"), "/from-template\n").unwrap();
        // SAFETY: set once, by the first test to get here, before any pass runs; another test
        // waits on this initialisation.
        unsafe {
            std::env::set_var("HOME", root.join("home"));
            std::env::set_var("XDG_CONFIG_HOME", root.join("xdg"));
            std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
            std::env::set_var("GIT_CONFIG_SYSTEM", "/dev/null");
            std::env::set_var("GIT_TEMPLATE_DIR", root.join("template"));
            std::env::set_var("MAKIBA_DOOR", "none");
            std::env::set_var(
                "MAKIBA_FAKE_AGENT",
                json!(["true", root.join("record")]).to_string(),
            );
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("MAKIBA_PERSON_KEY", root.join("person.key"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        }
        let repo = root.join("repos/p");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join(".gitignore"), IGNORE).unwrap();
        git(&repo, &["add", ".gitignore"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
        let origin = root.join("origin.git");
        git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
        git(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        root
    })
}

/// The tests of this process run one after another: the knowledge folder is shared.
fn serial() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A code run `task` of `p` prepared by a pass: its state writer, its worktree, and its spawn's id.
fn prepared(task: &str) -> (StateWriter, PathBuf, String) {
    let root = root();
    let state = root.join(format!("state-{task}"));
    std::fs::create_dir_all(&state).unwrap();
    let _knowledge = makibad::use_knowledge(&root.join("knowledge"));
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    w.ensure_project("p", None, None).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
    let worktree = root.join("workers/p").join(task);
    let spawn = format!("spawn-{task}");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3)",
            rusqlite::params![run, spawn, worktree.to_string_lossy()],
        )
        .unwrap();
    w.append_event(&NewEvent {
        kind: "run_taken",
        actor: Some("makibad"),
        payload: Some(&json!({"task_id": task, "spawn_id": spawn})),
        run_task_id: Some(task),
        ..Default::default()
    })
    .unwrap();
    Prepare::new(Places::from_env(&state), Stub::new().worker_denies())
        .pass(&w)
        .unwrap();
    let stage: String = w
        .conn()
        .query_row("SELECT stage FROM run_launch", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stage, "settings_ready", "the run is not prepared");
    (w, worktree, spawn)
}

/// Every stub as an empty read-only regular file in `wt`.
fn stubs(wt: &Path) {
    for name in STUBS {
        let p = wt.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o444)).unwrap();
    }
}

fn status(wt: &Path) -> String {
    git(wt, &["status", "--porcelain", "--untracked-files=all"])
}

#[test]
fn the_sandbox_stubs_are_not_untracked_files_of_a_run() {
    let _held = serial();
    let clone_exclude = root().join("repos/p/.git/info/exclude");
    let before = std::fs::read(&clone_exclude).unwrap();
    let (_w, wt, _) = prepared("s1");
    stubs(&wt);
    std::fs::write(wt.join("from-template"), "x").unwrap();
    assert_eq!(status(&wt), "", "git lists the sandbox's stubs");
    git(&wt, &["add", "-A"]);
    assert_eq!(
        git(&wt, &["diff", "--cached", "--name-only"]),
        "",
        "staging everything stages a stub"
    );
    assert_eq!(
        std::fs::read_to_string(wt.join(".gitignore")).unwrap(),
        IGNORE,
        "the project's .gitignore is changed"
    );
    assert_eq!(
        std::fs::read(&clone_exclude).unwrap(),
        before,
        "the clone's exclude file is changed"
    );

    // Work is still listed: an ordinary file, one deeper with a stub's name, and a real folder at a
    // stub's path.
    std::fs::write(wt.join("notes"), "x").unwrap();
    std::fs::create_dir(wt.join("sub")).unwrap();
    std::fs::write(wt.join("sub/.bashrc"), "x").unwrap();
    std::fs::remove_file(wt.join(".vscode")).unwrap();
    std::fs::create_dir(wt.join(".vscode")).unwrap();
    std::fs::write(wt.join(".vscode/tasks.json"), "{}").unwrap();
    assert_eq!(
        status(&wt).lines().collect::<Vec<_>>(),
        ["?? .vscode/tasks.json", "?? notes", "?? sub/.bashrc"]
    );
}

#[test]
fn a_real_file_at_a_hidden_stub_path_still_refuses_the_close() {
    let _held = serial();
    let (w, wt, spawn) = prepared("s2");
    stubs(&wt);
    assert_eq!(status(&wt), "", "git lists the sandbox's stubs");

    w.conn()
        .execute("UPDATE run_launch SET stage = 'verified'", [])
        .unwrap();
    let run: i64 = w
        .conn()
        .query_row("SELECT id FROM runs WHERE task_id = 's2'", [], |r| r.get(0))
        .unwrap();
    let worker = issue_key(&w, Role::Worker, "w-s2", Some(run), Some(&spawn)).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    door.handle(
        Some(&worker),
        "report",
        json!({"state": "done", "task": "s2", "text": "finished",
               "lessons": "Lessons: none matched"}),
        None,
        false,
    )
    .unwrap();
    let close = || {
        door.handle(
            Some(&person),
            "close",
            json!({"task_id": "s2", "abandon": false}),
            None,
            false,
        )
    };

    let real = wt.join(".mcp.json");
    let content = r#"{"mcpServers":{}}"#;
    std::fs::remove_file(&real).unwrap();
    std::fs::write(&real, content).unwrap();
    assert_eq!(status(&wt), "", "the path is not hidden");
    let e = close().unwrap_err();
    assert_eq!(e.kind, ErrorKind::Conflict, "{e:?}");
    assert!(e.message.contains("uncommitted changes"), "{}", e.message);
    assert_eq!(std::fs::read_to_string(&real).unwrap(), content);

    // Empty again, it is a stub: the close is accepted.
    std::fs::write(&real, "").unwrap();
    close().unwrap();
}
