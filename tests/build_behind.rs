//! Issue 735: the person learns when the running `makibad` is older than the changes landed on
//! the project's default branch (Issue 1991: the person, not the secretary).
//!
//! On 2026-11-29 two defects were chased that came from a `makibad` built before the fixes it was
//! believed to run. Here a `makibad` "built at" the fixture's base commit (the debug-build test
//! seam `MAKIBA_BUILD_COMMIT`) says its commit in `makiba status`; a later commit on `main` that
//! changes `src/` gives the status line, and its `build_behind` event says the notice was held back
//! for the person (Issue 1991: no notice to the secretary); a commit that changes only `docs/`
//! holds back nothing, and the next commit that changes `src/` gives the line with the new count.
//!
//! `makibad` runs in this process on the stub base, as in tests/landing_test_commits.rs. The
//! project's clone sits in the repositories folder with the GitHub URL as its origin, mapped to a
//! local repository with `url.<local>.insteadOf`; that repository's HEAD stays detached, so moving
//! `main` there is a landing. `gh` is a stand-in that refuses every call. No network, no socket.

mod common;

use common::makibad;
use makiba::base::stub::Stub;
use makiba::db::writer::StateWriter;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);
const MAKIBA: &str = env!("CARGO_BIN_EXE_makiba");
const SLUG: &str = "p735";

const STAND_IN: &str = "#!/bin/sh\necho \"unexpected call: $*\" >&2\nexit 2\n";

static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
static BUILD: OnceLock<String> = OnceLock::new();
static INIT: Once = Once::new();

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

/// The folder the test shares, the fixture's origin and clone, and the environment, set once
/// before any thread starts. The base commit of the origin is the commit `makibad` is built at.
fn init() -> PathBuf {
    INIT.call_once(|| {
        makibad::process_knowledge();
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        let root = std::fs::canonicalize(home.path()).unwrap();
        let script = root.join("gh");
        common::exe::write(&script, STAND_IN);
        for d in ["repos", "workers", "docs", "origins", "state"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let origin = root.join("origins").join(SLUG);
        std::fs::create_dir_all(origin.join("src")).unwrap();
        git(&origin, &["init", "-q", "-b", "main"]);
        std::fs::write(origin.join("README.md"), "base\n").unwrap();
        std::fs::write(origin.join("src").join("lib.rs"), "// base\n").unwrap();
        git(&origin, &["add", "README.md", "src/lib.rs"]);
        git(&origin, &["commit", "-q", "-m", "base"]);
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
        BUILD.set(base.clone()).unwrap();
        // SAFETY: before this call returns no test of this file has started a thread of its own.
        unsafe {
            std::env::set_var("MAKIBA_GH", &script);
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_LAUNCH_AGENT", "fake");
            std::env::set_var("MAKIBA_BUILD_COMMIT", &base);
            std::env::set_var("MAKIBA_BUILD_BEHIND_INTERVAL_MS", "200");
        }
    });
    std::fs::canonicalize(HOME.get().unwrap().path()).unwrap()
}

/// `main` of the origin moves by one commit writing `files`: a landing. Its id.
fn land(home: &Path, msg: &str, files: &[(&str, &str)]) -> String {
    let origin = home.join("origins").join(SLUG);
    git(&origin, &["checkout", "-q", "main"]);
    for (path, text) in files {
        let dest = origin.join(path);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, text).unwrap();
        git(&origin, &["add", path]);
    }
    git(&origin, &["commit", "-q", "-m", msg]);
    let id = git(&origin, &["rev-parse", "HEAD"]);
    git(&origin, &["checkout", "-q", "--detach"]);
    id
}

/// makibad's stop flag and thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

struct Org {
    state: PathBuf,
    daemon: Option<Daemon>,
}

impl Drop for Org {
    fn drop(&mut self) {
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
    }
}

impl Org {
    fn new(home: &Path) -> Org {
        let state = home.join("state").join("org");
        std::fs::create_dir_all(&state).unwrap();
        let w = StateWriter::open(&state.join("state.db")).unwrap();
        w.ensure_project(SLUG, None, Some(&format!("https://github.com/o/{SLUG}")))
            .unwrap();
        Org {
            state,
            daemon: None,
        }
    }

    fn conn(&self) -> Connection {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.conn().query_row(sql, [], |r| r.get(0)).unwrap_or(0)
    }

    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, flag) = (self.state.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(Stub::new()), flag));
        self.daemon = Some((stop, d));
        wait("makibad's first Resync", || {
            self.count("SELECT count(*) FROM events WHERE kind = 'base_resynced'") > 0
        });
    }

    /// `makiba status --json`'s object, read as the person reads it.
    fn status(&self) -> Value {
        makiba::status_local::read(&self.state.join("state.db")).unwrap()
    }

    /// `makiba status`'s text, run with the test's own binary.
    fn status_text(&self) -> String {
        let out = Command::new(MAKIBA)
            .arg("status")
            .env("MAKIBA_STATE_DIR", &self.state)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// The bodies of makibad's notices to the secretary that say the build is behind.
    fn behind_notices(&self) -> Vec<String> {
        let c = self.conn();
        let mut q = c
            .prepare(
                "SELECT body FROM messages WHERE kind = 'notice' AND sender = 'makibad'
                 AND recipient = 'secretary' AND body LIKE '%rebuild and restart%' ORDER BY id",
            )
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// The payload of the newest `build_behind` event.
    fn last_behind_event(&self) -> Value {
        let p: String = self
            .conn()
            .query_row(
                "SELECT payload_json FROM events WHERE kind = 'build_behind'
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&p).unwrap()
    }

    /// Wait until the status reads `tip` as the default branch's head past the build.
    fn read_at(&self, tip: &str) -> Value {
        let mut last = Value::Null;
        wait(&format!("the status to read main at {tip}"), || {
            last = self.status();
            last["makibad"]["behind"]["tip"] == *tip
        });
        last["makibad"]["behind"].clone()
    }
}

/// The Issue's case: a build at one commit, a later landing on `main` that changes `src/` gives
/// the status line and holds the notice back for the person; a landing that changes only `docs/`
/// holds back nothing; the next landing that changes `src/` gives the line with the new count.
/// No notice reaches the secretary (Issue 1991).
#[test]
fn a_build_behind_a_change_to_src_is_told_once_per_landing() {
    let home = init();
    let build = BUILD.get().unwrap().clone();
    let short = &build[..12];
    let mut org = Org::new(&home);
    org.start();

    // At start: the status names the build's commit, with no landing after it yet.
    let behind = org.read_at(&build);
    assert_eq!(org.status()["makibad"]["build_commit"], *build);
    assert_eq!(behind["landings"], 0, "{behind}");
    assert_eq!(behind["src_changes"], 0, "{behind}");
    assert!(org.behind_notices().is_empty());
    let text = org.status_text();
    assert!(
        text.contains(&format!("build: {short}")),
        "the build in the status text:\n{text}"
    );
    assert!(!text.contains("rebuild and restart"), "{text}");

    // A landing that changes src/: the status line, and the notice held back for the person.
    let one = land(&home, "fix: a fix", &[("src/lib.rs", "// fixed\n")]);
    let behind = org.read_at(&one);
    assert_eq!(behind["landings"], 1, "{behind}");
    assert_eq!(behind["src_changes"], 1, "{behind}");
    let line = format!(
        "makibad runs {short}; main has 1 later changes to src/; rebuild and restart to use them"
    );
    let event = org.last_behind_event();
    assert_eq!(event["tip"], *one, "{event}");
    assert_eq!(event["noticed"], false, "{event}");
    assert_eq!(event["suppressed"], "person_only", "{event}");
    assert!(
        org.behind_notices().is_empty(),
        "{:?}",
        org.behind_notices()
    );
    let text = org.status_text();
    assert!(text.contains(&line), "the status line:\n{text}");

    // A landing that changes only docs/: read, nothing held back, and no notice.
    let two = land(&home, "docs: words", &[("docs/a.md", "words\n")]);
    let behind = org.read_at(&two);
    assert_eq!(behind["landings"], 2, "{behind}");
    assert_eq!(behind["src_changes"], 1, "{behind}");
    let event = org.last_behind_event();
    assert_eq!(event["tip"], *two, "{event}");
    assert_eq!(event["noticed"], false, "{event}");
    assert!(event.get("suppressed").is_none(), "{event}");
    // Several more scans of the same tip.
    std::thread::sleep(Duration::from_millis(1000));
    assert!(
        org.behind_notices().is_empty(),
        "{:?}",
        org.behind_notices()
    );

    // The next landing that changes src/: the line with the new count, held back again.
    let three = land(&home, "fix: another", &[("src/b.rs", "// b\n")]);
    let behind = org.read_at(&three);
    assert_eq!(behind["src_changes"], 2, "{behind}");
    let line = format!(
        "makibad runs {short}; main has 2 later changes to src/; rebuild and restart to use them"
    );
    let event = org.last_behind_event();
    assert_eq!(event["tip"], *three, "{event}");
    assert_eq!(event["noticed"], false, "{event}");
    assert_eq!(event["suppressed"], "person_only", "{event}");
    std::thread::sleep(Duration::from_millis(1000));
    assert!(
        org.behind_notices().is_empty(),
        "{:?}",
        org.behind_notices()
    );
    let text = org.status_text();
    assert!(text.contains(&line), "the status line:\n{text}");
}
