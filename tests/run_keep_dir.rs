//! Issue 1121: an artifact a worker keeps for a later step of its task (a design, a fix patch kept
//! for the step after the test commit) survives `makiba down` and `makiba up`, and the worker is
//! told where to keep it. The place is `.makiba-keep/` at the root of the run's work tree: made at
//! preparation, ignored by the run's repository, removed with the work tree at the run's close.
//!
//! The down and up are driven on the production paths, without a daemon thread first: the test
//! holds the `Prepare` the loop would hold (as tests/tmp_sweep_on_loop.rs). A code run `t1` is
//! prepared by passes and its launch verified; the worker's artifacts are written, once into the
//! kept folder and once into the launch's `TMPDIR`. `makiba up` adds a relaunch of the run
//! (`add_relaunch`, actor `person`), the next pass prepares it on the same work tree, the relaunch
//! is verified, and the pass after that runs the sweep that clears the earlier launch's temporary
//! folder. The kept artifacts are still there with the same bytes, the `TMPDIR` copies are not.
//! Then `makibad` runs in this process on the stand-in base and the door's close of `t1` removes
//! the kept folder with the work tree.

mod common;

use common::makibad;
use makiba::base::Base;
use makiba::base::stub::Stub;
use makiba::daemon::door::{Door, issue_key};
use makiba::daemon::launch::add_relaunch;
use makiba::daemon::prepare::{Places, Prepare, tmp_dir};
use makiba::daemon::run_repo;
use makiba::db::writer::{NewEvent, RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The kept folder's name, as the worker's rules give it.
const KEEP: &str = ".makiba-keep";
const WAIT: Duration = Duration::from_secs(30);
const DESIGN: &str = "# Design\n\nThe inventory, the new homes and the revised cut.\n";
const PATCH: &str = "diff --git a/src/x.rs b/src/x.rs\n--- a/src/x.rs\n+++ b/src/x.rs\n";

/// The test root, with the environment every test of this process reads, set once.
fn root() -> &'static PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
        for f in ["state", "share", "workers", "docs", "repos"] {
            std::fs::create_dir_all(root.join(f)).unwrap();
        }
        // SAFETY: set once, by the first test to get here, before any daemon or pass runs; the
        // other test waits on this initialisation.
        unsafe {
            std::env::set_var("MAKIBA_DOOR", "none");
            std::env::set_var(
                "MAKIBA_FAKE_AGENT",
                json!(["true", root.join("record")]).to_string(),
            );
            std::env::set_var("MAKIBA_VERIFY_TIMEOUT_MS", "600000");
            std::env::set_var("MAKIBA_SHARE_DIR", root.join("share"));
            std::env::set_var("MAKIBA_PERSON_KEY", root.join("person.key"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        }
        root
    })
}

/// The one lock both tests hold, so the rules file and the organization never meet halfway.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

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
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn wait<T>(mut f: impl FnMut() -> Option<T>) -> Option<T> {
    let until = Instant::now() + WAIT;
    while Instant::now() < until {
        if let Some(v) = f() {
            return Some(v);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    None
}

fn collapsed(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The stage of launch `id`.
fn stage(w: &StateWriter, id: i64) -> String {
    w.conn()
        .query_row("SELECT stage FROM run_launch WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .unwrap()
}

/// Launch `id` verified, as the verification writes it.
fn verified(w: &StateWriter, id: i64) {
    w.conn()
        .execute(
            "UPDATE run_launch SET stage = 'verified' WHERE id = ?1",
            [id],
        )
        .unwrap();
}

/// `Ok` when the file at `path` is there with the bytes `content`; why not, otherwise. The same
/// check is put to the kept copy and to the `TMPDIR` copy: it fails for an artifact written to
/// `TMPDIR` instead.
fn kept(path: &Path, content: &str) -> Result<(), String> {
    match std::fs::read_to_string(path) {
        Ok(s) if s == content => Ok(()),
        Ok(s) => Err(format!("{} holds {s:?}, not {content:?}", path.display())),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

#[test]
fn the_worker_rules_keep_an_artifact_for_a_later_step_in_the_kept_folder() {
    root();
    let _held = serial();
    makiba::agents::write_rules(makiba::agents::Role::Worker).unwrap();
    let path = makiba::agents::rules_path(makiba::agents::Role::Worker);
    let text = collapsed(&std::fs::read_to_string(&path).unwrap());
    let line = text
        .split(" - ")
        .find(|l| l.contains(&format!("`{KEEP}/`")))
        .unwrap_or_else(|| panic!("the worker's rules at {} name no `{KEEP}/`", path.display()));
    for words in [
        "a later step of your task",
        "design",
        "patch",
        "never in `$TMPDIR`",
        "at the root of your worktree",
        "git ignores it",
        "survives `makiba down` and `makiba up`",
        "removed when your run is closed",
    ] {
        assert!(
            line.contains(words),
            "the rule on `{KEEP}/` does not say {words:?}: {line}"
        );
    }
}

#[test]
fn an_artifact_kept_by_a_run_survives_down_and_up_and_goes_with_its_close() {
    let root = root().clone();
    let _held = serial();
    let state = root.join("state");
    let repo = root.join("repos/p");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let origin = root.join("origin.git");
    git(&root, &["init", "-q", "--bare", &origin.to_string_lossy()]);
    git(
        &repo,
        &["remote", "add", "origin", &origin.to_string_lossy()],
    );
    git(&repo, &["push", "-q", "origin", "main"]);
    git(&repo, &["fetch", "-q", "origin"]);
    let held_knowledge = makibad::use_knowledge(&root.join("knowledge"));

    let w = StateWriter::open(&state.join("state.db")).unwrap();
    w.ensure_project("p", None, None).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: "t1",
        project_slug: "p",
        status: Some("in_use"),
        ..Default::default()
    })
    .unwrap();
    let worktree = root.join("workers/p/t1");
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree)
             VALUES ((SELECT id FROM runs WHERE task_id = 't1'), 'spawn-t1', 'code', 'fake',
                     'the brief', ?1)",
            [worktree.to_string_lossy()],
        )
        .unwrap();
    let first: i64 = w.conn().last_insert_rowid();
    w.append_event(&NewEvent {
        kind: "run_taken",
        actor: Some("makibad"),
        payload: Some(&json!({"task_id": "t1", "spawn_id": "spawn-t1"})),
        run_task_id: Some("t1"),
        ..Default::default()
    })
    .unwrap();

    let places = Places::from_env(&state);
    let settings = places.settings.clone();
    let prepare = Prepare::new(places, Stub::new().worker_denies());
    prepare.pass(&w).unwrap();
    assert_eq!(
        stage(&w, first),
        "settings_ready",
        "the first launch is not prepared"
    );
    verified(&w, first);

    // The worker keeps its design and its fix patch for a later step, and the same in TMPDIR.
    let keep = worktree.join(KEEP);
    assert!(
        keep.is_dir(),
        "preparation made no kept folder at {}",
        keep.display()
    );
    let tmp = tmp_dir(&settings, first);
    assert!(tmp.is_dir(), "no TMPDIR at {}", tmp.display());
    for dir in [&keep, &tmp] {
        std::fs::write(dir.join("design.md"), DESIGN).unwrap();
        std::fs::write(dir.join("fix.patch"), PATCH).unwrap();
    }

    // Not tracked: git lists nothing under it, so a close does not count it as unsaved.
    let gitdir = run_repo::dir(&settings, "t1");
    let status = run_repo::status(&gitdir, &worktree, true).unwrap();
    assert!(
        !status.contains(KEEP),
        "git lists the kept folder in the run's work tree: {status:?}"
    );
    assert!(
        git(&worktree, &["ls-files"])
            .lines()
            .all(|l| !l.contains(KEEP)),
        "the kept folder is tracked"
    );

    // `makiba down`, `makiba up`: a relaunch of the run, prepared on the same work tree and
    // verified; the pass after it sweeps the earlier launch's temporary folder.
    let spawn = add_relaunch(&w, first, None, "person").unwrap();
    let second: i64 = w
        .conn()
        .query_row(
            "SELECT id FROM run_launch WHERE spawn_id = ?1",
            [&spawn],
            |r| r.get(0),
        )
        .unwrap();
    prepare.pass(&w).unwrap();
    assert_eq!(
        stage(&w, second),
        "settings_ready",
        "the relaunch is not prepared"
    );
    verified(&w, second);
    prepare.pass(&w).unwrap();
    assert!(
        !tmp.exists(),
        "the sweep after the relaunch left the earlier launch's TMPDIR {}",
        tmp.display()
    );

    for (name, content) in [("design.md", DESIGN), ("fix.patch", PATCH)] {
        assert_eq!(
            kept(&keep.join(name), content),
            Ok(()),
            "the kept {name} did not survive down and up"
        );
        assert!(
            kept(&tmp.join(name), content).is_err(),
            "the check would pass for {name} written to TMPDIR: it does not tell the two apart"
        );
    }
    let status = run_repo::status(&gitdir, &worktree, true).unwrap();
    assert!(
        !status.contains(KEEP),
        "after the relaunch git lists the kept folder: {status:?}"
    );

    // The run's close removes the kept folder with the work tree.
    drop(w);
    let stop = Arc::new(AtomicBool::new(false));
    let daemon = {
        let (dir, stop) = (state.clone(), Arc::clone(&stop));
        std::thread::spawn(move || {
            makibad::run_until(&dir, &|| Box::new(Stub::new()) as Box<dyn Base>, stop)
        })
    };
    let w = StateWriter::open(&state.join("state.db")).unwrap();
    let person = issue_key(&w, Role::Person, "person", None, None).unwrap();
    let door = Door::new(w, Arc::new(Stub::new()), "fake".into());
    let r = door.handle(
        Some(&person),
        "close",
        json!({"task_id": "t1", "abandon": true}),
        None,
        false,
    );
    assert!(r.is_ok(), "{r:?}");
    let db = Connection::open_with_flags(state.join("state.db"), OpenFlags::SQLITE_OPEN_READ_ONLY)
        .unwrap();
    db.busy_timeout(Duration::from_secs(5)).unwrap();
    let status = wait(|| {
        db.query_row(
            "SELECT status FROM commands WHERE verb = 'close'
             AND json_extract(args_json, '$.task_id') = 't1'
             AND status IN ('done', 'failed') ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get::<_, String>(0),
        )
        .ok()
    });
    stop.store(true, Ordering::SeqCst);
    let _ = daemon.join();
    drop(held_knowledge);
    assert_eq!(
        status.as_deref(),
        Some("done"),
        "the close of t1 did not finish"
    );
    assert!(
        !keep.exists(),
        "the close left the kept folder {}",
        keep.display()
    );
}
