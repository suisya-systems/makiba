//! Issue 674: a preparation cut short leaves its workplace and the run's git folder behind; the
//! next pass takes both out of their places on the tick and the emptier removes them off it
//! (`run_repo::take_out`, Issue 644), so the heartbeat does not stop while they go.
//!
//! `makibad` runs in this process on `Local` (tests/common/local.rs), as tests/close_off_tick.rs
//! runs it. The run is a `queued` code run of the project `p` with a `planned` launch, as in
//! tests/workplace_own_git.rs; what a preparation cut short leaves (a workplace with no `.git` and
//! the run's git folder) is made before the start, each holding a tree and a marker file.
//!
//! The removal is made slow by a debug build's hold point, not by the size of the tree:
//! `removal` in `<state>/makibad.hold-at` holds the first removal of a folder's contents, on
//! whichever thread does it, until the test removes `<state>/makibad.held`. While it is held, the
//! launch must be past `planned` with its workplace made again, both folders must wait in their
//! holding folders, and the heartbeat must go on being written; released, the holding folders
//! empty. A removal in place on the tick reaches no hold point, so `makibad.held` never appears.
//!
//! The workers, documents and repositories folders are one temporary root for this process; this
//! file holds one test, so no other test's emptier empties its holding folders.

mod common;

use common::local::Local;
use common::makibad;
use makiba::base::Base;
use makiba::db::writer::{RunUpsert, StateWriter};
use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// makibad's heartbeat interval (`daemon::HEARTBEAT`), and the slack a beat may be late by.
const HEARTBEAT: Duration = Duration::from_secs(10);
const SLACK: Duration = Duration::from_secs(5);
/// How long the test watches the heartbeat while the removal is held.
const WATCH: Duration = Duration::from_secs(25);
const WAIT: Duration = Duration::from_secs(60);
/// The holding folder's name in each folder a removal takes out of.
const HOLDING: &str = ".makiba-removing";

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
        std::fs::create_dir_all(root.join("workers")).unwrap();
        std::fs::create_dir_all(root.join("docs")).unwrap();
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
        // SAFETY: the test calls this before it starts a thread; the first call sets them, once.
        unsafe {
            std::env::set_var("MAKIBA_WORKERS_DIR", root.join("workers"));
            std::env::set_var("MAKIBA_DOCS_DIR", root.join("docs"));
            std::env::set_var("MAKIBA_REPOS_DIR", root.join("repos"));
        }
        root
    })
}

/// `count` empty files under `dir`, 100 to a folder.
fn tree(dir: &Path, count: usize) {
    for i in 0..count {
        let d = dir.join(format!("d{}", i / 100));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(format!("f{i}")), "").unwrap();
    }
}

/// Whether `dir` is absent or holds nothing.
fn empty(dir: &Path) -> bool {
    std::fs::read_dir(dir).map_or(true, |mut d| d.next().is_none())
}

/// The entries of the holding folder `hold` that hold `inner`.
fn holding_with(hold: &Path, inner: &str) -> usize {
    std::fs::read_dir(hold).map_or(0, |d| {
        d.flatten()
            .filter(|e| e.path().join(inner).exists())
            .count()
    })
}

/// A running `makibad`: its stop flag and its thread.
type Daemon = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

struct Org {
    state: PathBuf,
    base: Local,
    daemon: Option<Daemon>,
}

/// Lets a held removal go, stops the daemon and ends every terminal when the test ends.
impl Drop for Org {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.state.join("makibad.held"));
        if let Some((stop, d)) = self.daemon.take() {
            stop.store(true, Ordering::SeqCst);
            let _ = d.join();
        }
        for t in self.base.list().unwrap_or_default() {
            let _ = self.base.end(&t.id);
        }
    }
}

impl Org {
    fn start(&mut self) {
        let stop = Arc::new(AtomicBool::new(false));
        let (dir, base, flag) = (self.state.clone(), self.base.clone(), stop.clone());
        let d =
            std::thread::spawn(move || makibad::run_until(&dir, &|| Box::new(base.clone()), flag));
        self.daemon = Some((stop, d));
    }

    fn read<T: rusqlite::types::FromSql>(&self, sql: &str) -> Option<T> {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .and_then(|c| c.query_row(sql, [], |r| r.get(0)))
        .ok()
    }

    fn heartbeat(&self) -> Option<String> {
        self.read("SELECT heartbeat_at FROM dispatcher WHERE id = 1")
    }

    fn stage(&self) -> Option<String> {
        self.read("SELECT stage FROM run_launch ORDER BY id LIMIT 1")
    }

    /// The `worker_spawn_failed` events that name the stage `planned`.
    fn failed_at_planned(&self) -> i64 {
        self.read(
            "SELECT count(*) FROM events WHERE kind = 'worker_spawn_failed'
             AND json_extract(payload_json, '$.stage') = 'planned'",
        )
        .unwrap_or_default()
    }

    fn held(&self) -> PathBuf {
        self.state.join("makibad.held")
    }
}

/// Wait up to `limit` for `done`, polling the heartbeat meanwhile into `beats`.
fn watch(org: &Org, beats: &mut Beats, limit: Duration, done: impl Fn() -> bool) -> bool {
    let until = Instant::now() + limit;
    loop {
        beats.poll(org);
        if done() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The heartbeat's changes as the test's clock saw them, from `since`.
struct Beats {
    since: Instant,
    last: Option<String>,
    changes: Vec<Instant>,
}

impl Beats {
    fn new(org: &Org) -> Beats {
        Beats {
            since: Instant::now(),
            last: org.heartbeat(),
            changes: Vec::new(),
        }
    }

    fn poll(&mut self, org: &Org) {
        let now = org.heartbeat();
        if now.is_some() && now != self.last {
            self.changes.push(Instant::now());
            self.last = now;
        }
    }

    /// The longest time the heartbeat did not move, from `since` to now.
    fn longest_gap(&self) -> Duration {
        let mut at = self.since;
        let mut longest = Duration::ZERO;
        for c in self.changes.iter().chain(std::iter::once(&Instant::now())) {
            longest = longest.max(c.duration_since(at));
            at = *c;
        }
        longest
    }
}

/// What a preparation cut short left (a workplace with no `.git`, the run's git folder) is taken
/// out to the holding folders while its removal is held: the workplace is made again, fresh, the
/// heartbeat goes on, and released, the holding folders empty.
#[test]
fn a_cut_short_preparation_takes_its_folders_out_and_keeps_the_heartbeat() {
    let root = root();
    let task = "cs1";
    let state = root.join(format!("state-{task}"));
    let settings = state.join("settings");
    std::fs::create_dir_all(&settings).unwrap();
    let wt = root.join("workers/p").join(task);
    let gitdir = makiba::daemon::run_repo::dir(&settings, task);
    // What a preparation cut short leaves: no `.git` in the workplace, a git folder of the run.
    tree(&wt.join("target/big"), 1000);
    std::fs::write(wt.join("target/big/marker-wt"), "left").unwrap();
    tree(&gitdir, 1000);
    std::fs::write(gitdir.join("marker-git"), "left").unwrap();

    let w = StateWriter::open(&state.join("state.db")).unwrap();
    w.ensure_project("p", None, None).unwrap();
    w.upsert_run(&RunUpsert {
        task_id: task,
        project_slug: "p",
        status: Some("queued"),
        ..Default::default()
    })
    .unwrap();
    w.conn()
        .execute(
            "INSERT INTO run_launch (run_id, spawn_id, kind, agent, brief, worktree)
             VALUES ((SELECT id FROM runs WHERE task_id = ?1), ?2, 'code', 'fake', 'b', ?3)",
            rusqlite::params![task, format!("spawn-{task}"), wt.to_string_lossy()],
        )
        .unwrap();
    drop(w);

    std::fs::write(state.join("makibad.hold-at"), "removal").unwrap();
    let mut org = Org {
        state: state.clone(),
        base: Local::new(),
        daemon: None,
    };
    org.start();
    let until = Instant::now() + WAIT;
    while org.heartbeat().is_none() {
        assert!(
            Instant::now() < until,
            "no heartbeat within {WAIT:?} of the start"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    let mut beats = Beats::new(&org);
    assert!(
        watch(&org, &mut beats, WAIT, || org.held().exists()),
        "the removal of what the cut-short preparation left did not reach its hold within \
         {WAIT:?} (stage {:?}; the old workplace's marker exists: {})",
        org.stage(),
        wt.join("target/big/marker-wt").exists()
    );
    assert!(
        watch(&org, &mut beats, WAIT, || org
            .stage()
            .is_some_and(|s| s != "planned")),
        "the launch did not leave planned while the removal was held: {:?}",
        org.stage()
    );
    assert_eq!(
        org.failed_at_planned(),
        0,
        "the preparation of the worktree failed while the removal was held"
    );
    assert!(
        wt.join(".git").exists(),
        "the workplace is made again: {}",
        wt.display()
    );
    assert!(
        !wt.join("target").exists(),
        "what the cut-short preparation left is out of the workplace"
    );
    assert!(
        makiba::daemon::run_repo::is_run(&gitdir, &wt),
        "the workplace is a work tree of the run's own repository"
    );

    watch(&org, &mut beats, WATCH, || false);
    assert!(
        org.held().exists(),
        "the removal is still held after the watch"
    );
    let workers_hold = root.join("workers").join(HOLDING);
    let git_hold = settings.with_file_name("git").join(HOLDING);
    assert_eq!(
        holding_with(&workers_hold, "target/big/marker-wt"),
        1,
        "the old workplace waits in {} while the removal is held",
        workers_hold.display()
    );
    assert_eq!(
        holding_with(&git_hold, "marker-git"),
        1,
        "the old git folder waits in {} while the removal is held",
        git_hold.display()
    );
    assert!(
        beats.changes.len() >= 2,
        "the heartbeat moved {} times in the {:?} of the watch",
        beats.changes.len(),
        beats.since.elapsed()
    );
    let gap = beats.longest_gap();
    assert!(
        gap <= HEARTBEAT + SLACK,
        "the heartbeat did not move for {gap:?} while the removal was held"
    );

    std::fs::remove_file(org.held()).unwrap();
    let holdings = [workers_hold, git_hold];
    assert!(
        watch(&org, &mut beats, WAIT, || holdings.iter().all(|h| empty(h))),
        "the holding folders are not emptied within {WAIT:?} of the release: {:?}",
        holdings.iter().filter(|h| !empty(h)).collect::<Vec<_>>()
    );
}
