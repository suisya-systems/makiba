//! Issue 1100, diff review round 1: what makibad's worktree snapshot must hold beyond its declared
//! test (tests/worktree_snapshot.rs). A worker can make a git of the snapshot wait for ever (a
//! named pipe where git reads an attributes file): the git is killed at its time limit, and at
//! makibad's stop. A store holds every object it needs itself, so a prune of the project clone
//! takes nothing from it. A store a stop or a crash left half made (no attributes of its own) is
//! mended before it is used, so a file's bytes are still kept.

use makiba::daemon::prepare::Places;
use makiba::daemon::snapshot::{self, Limit, Snapshots};
use makiba::db::writer::{RunUpsert, StateWriter};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// A hang watchdog only: every wait below is for a mark or an answer, never for a time.
const WAIT: Duration = Duration::from_secs(60);

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A new organization: its folders, and a project clone `p` with one commit on `main`.
fn org() -> Places {
    let root = std::fs::canonicalize(tempfile::tempdir().unwrap().keep()).unwrap();
    let repo = root.join("repos/p");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("file.txt"), "first\n").unwrap();
    git(&repo, &["add", "file.txt"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    let state = root.join("state");
    std::fs::create_dir_all(&state).unwrap();
    Places {
        workers: root.join("workers"),
        docs: root.join("docs"),
        repos: root.join("repos"),
        settings: state.join("settings"),
        state_db: state.join("state.db"),
    }
}

/// An `in_use` code run of `task` in `p` with its worktree made as makibad makes it.
fn code_run(places: &Places, task: &str) -> PathBuf {
    let worktree = places.workplace("code", "p", task);
    makiba::daemon::run_repo::create(
        &places.repos.join("p"),
        &makiba::daemon::run_repo::dir(&places.settings, task),
        &worktree,
        &format!("makiba/{task}"),
        "main",
        &places.settings.with_file_name("git-hooks"),
    )
    .unwrap();
    let w = StateWriter::open(&places.state_db).unwrap();
    let run = w
        .upsert_run(&RunUpsert {
            task_id: task,
            project_slug: "p",
            status: Some("in_use"),
            ..Default::default()
        })
        .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree, stage)
             VALUES (?1, ?2, 'code', 'fake', 'the brief', ?3, 'verified')",
            rusqlite::params![run, format!("{task}-s1"), worktree.to_string_lossy()],
        )
        .unwrap();
    worktree
}

fn mkfifo(path: &Path) {
    let st = Command::new("mkfifo").arg(path).status().unwrap();
    assert!(st.success(), "mkfifo {}", path.display());
}

/// Give the snapshot of `store` back into the new folder `out`, writing nothing in the store.
fn restore(store: &Path, out: &Path) {
    std::fs::create_dir_all(out).unwrap();
    let index = out.with_extension("index");
    for args in [
        &["read-tree", snapshot::REF][..],
        &["checkout-index", "-a"][..],
    ] {
        let o = Command::new("git")
            .env("GIT_DIR", store)
            .env("GIT_WORK_TREE", out)
            .env("GIT_INDEX_FILE", &index)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .current_dir(out)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }
}

/// `f` run on a thread of its own: its answer, or a panic once the watchdog has passed.
fn within<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(WAIT)
        .unwrap_or_else(|_| panic!("{what} did not return within {WAIT:?}"))
}

#[test]
fn a_named_pipe_in_the_worktree_holds_a_snapshot_no_longer_than_its_limit() {
    let places = org();
    let wt = code_run(&places, "pipe");
    mkfifo(&wt.join(".gitattributes"));
    let answer = within("a snapshot held by a named pipe", move || {
        let never = AtomicBool::new(false);
        snapshot::take_with(
            &places,
            "p",
            "pipe",
            &wt,
            Limit {
                cancel: &never,
                time: Duration::from_millis(500),
            },
        )
    });
    let why = answer.expect_err("a snapshot held by a named pipe gives up");
    assert!(why.contains("did not finish within 500 ms"), "{why}");
}

/// Diff review round 2: a git killed at its limit leaves its lock in the store; the next snapshot,
/// once the pipe is gone, still takes the worktree as it is.
#[test]
fn a_snapshot_after_one_killed_at_its_limit_takes_the_worktree_again() {
    let places = org();
    let wt = code_run(&places, "again");
    std::fs::write(wt.join("before.txt"), "before\n").unwrap();
    assert_eq!(snapshot::take(&places, "p", "again", &wt), Ok(true));
    mkfifo(&wt.join(".gitattributes"));
    std::fs::write(wt.join("after.txt"), "after\n").unwrap();
    let (p, w) = (places.clone(), wt.clone());
    let killed = within("a snapshot held by a named pipe", move || {
        let never = AtomicBool::new(false);
        snapshot::take_with(
            &p,
            "p",
            "again",
            &w,
            Limit {
                cancel: &never,
                time: Duration::from_millis(500),
            },
        )
    });
    assert!(killed.is_err(), "{killed:?}");
    std::fs::remove_file(wt.join(".gitattributes")).unwrap();
    assert_eq!(snapshot::take(&places, "p", "again", &wt), Ok(true));
    let out = places.repos.with_file_name("restored-again");
    restore(&snapshot::store(&places.settings, "again"), &out);
    assert_eq!(
        std::fs::read_to_string(out.join("after.txt")).unwrap(),
        "after\n"
    );
}

#[test]
fn a_stop_ends_a_snapshot_held_by_a_named_pipe() {
    let places = org();
    let wt = code_run(&places, "stop");
    mkfifo(&wt.join(".gitattributes"));
    let store = snapshot::store(&places.settings, "stop");
    let snapshots = Snapshots::start(
        places.clone(),
        Duration::from_millis(50),
        Duration::from_secs(3600),
    );
    // The mark: the store is made, so the round is at its git add, which the pipe holds.
    let until = Instant::now() + WAIT;
    while !store.join("info/attributes").is_file() {
        assert!(Instant::now() < until, "no store within {WAIT:?}");
        std::thread::sleep(Duration::from_millis(25));
    }
    within("the stop of the snapshot thread", move || drop(snapshots));
}

#[test]
fn a_snapshot_keeps_its_objects_when_the_clone_prunes_them() {
    let places = org();
    let repo = places.repos.join("p");
    let wt = code_run(&places, "pruned");
    // Content the clone has only on a branch it later drops.
    git(&repo, &["checkout", "-q", "-b", "side"]);
    std::fs::write(repo.join("side.txt"), "only on side\n").unwrap();
    git(&repo, &["add", "side.txt"]);
    git(&repo, &["commit", "-q", "-m", "side"]);
    git(&repo, &["checkout", "-q", "main"]);
    std::fs::write(wt.join("side.txt"), "only on side\n").unwrap();

    assert_eq!(snapshot::take(&places, "p", "pruned", &wt), Ok(true));
    git(&repo, &["branch", "-q", "-D", "side"]);
    git(&repo, &["reflog", "expire", "--expire=now", "--all"]);
    git(&repo, &["gc", "-q", "--prune=now"]);

    let out = places.repos.with_file_name("restored-pruned");
    restore(&snapshot::store(&places.settings, "pruned"), &out);
    assert_eq!(
        std::fs::read_to_string(out.join("side.txt")).unwrap(),
        "only on side\n"
    );
}

#[test]
fn a_half_made_store_is_mended_before_it_is_used() {
    let places = org();
    let wt = code_run(&places, "half");
    // What a stop between git init and the attributes leaves: a bare store with none of its own.
    let store = snapshot::store(&places.settings, "half");
    std::fs::create_dir_all(store.parent().unwrap()).unwrap();
    git(
        store.parent().unwrap(),
        &["init", "-q", "--bare", &store.to_string_lossy()],
    );
    let attributes = store.join("info/attributes");
    let _ = std::fs::remove_file(&attributes);
    assert!(store.join("HEAD").is_file() && !attributes.exists());

    std::fs::write(wt.join(".gitattributes"), "* text eol=lf\n").unwrap();
    std::fs::write(wt.join("crlf.md"), b"one\r\ntwo\r\n").unwrap();
    assert_eq!(snapshot::take(&places, "p", "half", &wt), Ok(true));
    let out = places.repos.with_file_name("restored-half");
    restore(&store, &out);
    assert_eq!(
        std::fs::read(out.join("crlf.md")).unwrap(),
        b"one\r\ntwo\r\n"
    );
}
