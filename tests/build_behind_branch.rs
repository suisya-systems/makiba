//! Issue 807, item 2: `makibad` writes a new `build_behind` (Issue 735) when the project, the
//! branch or the tip it read differs from the last one written. Keyed on the project and the tip
//! alone, a project whose default branch is switched to another branch at the same tip wrote
//! nothing, and `makiba status` named the old branch until the tip moved.
//!
//! The fixture is that of tests/build_behind.rs: `makibad` runs in this process on the stub base,
//! "built at" the origin's base commit (`MAKIBA_BUILD_COMMIT`); the project's clone sits in the
//! repositories folder with the GitHub URL as its origin, mapped to a local repository with
//! `url.<local>.insteadOf`, whose `main` and `dev` both stand at the base. The default branch is
//! switched by writing `projects.default_branch`, the column the project verb writes. `gh` is a
//! stand-in that refuses every call. No network, no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::db::writer::StateWriter;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hang watchdog: every wait is on a record makibad writes.
const WAIT: Duration = Duration::from_secs(60);
const SLUG: &str = "p807";

const STAND_IN: &str = "#!/bin/sh\necho \"unexpected call: $*\" >&2\nexit 2\n";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "init.defaultBranch=main",
        ])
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

fn wait(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + WAIT;
    while !ok() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// makibad's stop flag and thread.
type Running = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

/// The running makibad, stopped when dropped.
struct Daemon(Option<Running>);

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some((stop, d)) = self.0.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

fn read_only(db: &Path) -> Connection {
    Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
}

/// The payloads of the `build_behind` events, oldest first.
fn events(db: &Path) -> Vec<Value> {
    let c = read_only(db);
    let mut q = c
        .prepare("SELECT payload_json FROM events WHERE kind = 'build_behind' ORDER BY id")
        .unwrap();
    q.query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|p| serde_json::from_str(&p.unwrap()).unwrap())
        .collect()
}

/// Wait until `makiba status` reads `branch` as the default branch past the build.
fn read_branch(db: &Path, branch: &str) -> Value {
    let mut last = Value::Null;
    wait(&format!("the status to name {branch}"), || {
        last = makiba::status_local::read(db).unwrap();
        last["makibad"]["behind"]["branch"] == branch
    });
    last["makibad"]["behind"].clone()
}

#[test]
fn a_switch_of_the_default_branch_at_the_same_tip_is_read() {
    makibad::process_knowledge();
    let home = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(home.path()).unwrap();
    let script = root.join("gh");
    common::exe::write(&script, STAND_IN);
    for d in ["repos", "workers", "docs", "origins", "state"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let origin = root.join("origins").join(SLUG);
    std::fs::create_dir_all(origin.join("src")).unwrap();
    git(&origin, &["init", "-q", "-b", "main"]);
    std::fs::write(origin.join("src").join("lib.rs"), "// base\n").unwrap();
    git(&origin, &["add", "src/lib.rs"]);
    git(&origin, &["commit", "-q", "-m", "base"]);
    git(&origin, &["branch", "dev"]);
    git(&origin, &["checkout", "-q", "--detach"]);
    let base = git(&origin, &["rev-parse", "HEAD"]);
    let url = format!("https://github.com/o/{SLUG}");
    git(
        &root.join("repos"),
        &["clone", "-q", origin.to_str().unwrap(), SLUG],
    );
    let clone = root.join("repos").join(SLUG);
    git(&clone, &["remote", "set-url", "origin", &url]);
    git(
        &clone,
        &[
            "config",
            &format!("url.{}.insteadOf", origin.display()),
            &url,
        ],
    );
    // SAFETY: this file has one test, and no thread of its own has started yet.
    unsafe {
        std::env::set_var("MAKIBA_GH", &script);
        std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
        std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
        std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
        std::env::set_var("MAKIBA_BUILD_COMMIT", &base);
        std::env::set_var("MAKIBA_BUILD_BEHIND_INTERVAL_MS", "200");
    }

    let state = root.join("state").join("org");
    std::fs::create_dir_all(&state).unwrap();
    let db = state.join("state.db");
    {
        let w = StateWriter::open(&db).unwrap();
        w.ensure_project(SLUG, None, Some(&url)).unwrap();
    }
    let stop = Arc::new(AtomicBool::new(false));
    let _daemon = {
        let (dir, flag) = (state.clone(), stop.clone());
        Daemon(Some((
            stop,
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag)),
        )))
    };

    // At start: main, at the base.
    let behind = read_branch(&db, "main");
    assert_eq!(behind["tip"], *base, "{behind}");
    assert_eq!(behind["project"], SLUG, "{behind}");

    // The default branch switched to dev, which stands at the same tip.
    {
        let c = Connection::open(&db).unwrap();
        c.busy_timeout(Duration::from_secs(30)).unwrap();
        c.execute(
            "UPDATE projects SET default_branch = 'dev' WHERE slug = ?1",
            [SLUG],
        )
        .unwrap();
    }
    let behind = read_branch(&db, "dev");
    assert_eq!(behind["tip"], *base, "{behind}");
    let all = events(&db);
    let last = all.last().expect("a build_behind");
    assert_eq!(
        (&last["branch"], &last["tip"]),
        (&Value::from("dev"), &Value::from(base.as_str())),
        "{all:?}"
    );
    assert!(
        all.iter().any(|e| e["branch"] == "main"),
        "main was written first: {all:?}"
    );
}
