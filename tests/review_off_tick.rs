//! Issue 674: a review round's folder (`<state>/tmp/review-<task>-<ns>`, the snapshot the reader
//! read) is taken out to `<state>/tmp`'s holding folder when the round ends, and the emptier removes
//! it off the door's thread (`run_repo::take_out`, Issue 644): the worker's answer does not wait for
//! the removal.
//!
//! `makibad` runs in this process on `Local` (tests/common/local.rs), as tests/close_off_tick.rs
//! runs it, for its emptier; the door runs in this process too, on the same `state.db`, with
//! stand-in readers and a pass-through boundary as in tests/review_read_proof.rs. The run is an
//! `in_use` code run with its own repository, a `verified` launch and its live terminal.
//!
//! The removal is made slow by a debug build's hold point: `removal` in `<state>/makibad.hold-at`
//! holds the first removal of a folder's contents on a thread armed for it (makibad's tick and its
//! emptier; the test's thread, where the door runs, is not armed) until the test removes
//! `<state>/makibad.held`. A removal in place on the door's thread reaches no hold point, so
//! `makibad.held` never appears. That removal was never on the tick: no heartbeat is asserted.

mod common;

use common::local::Local;
use common::makibad;
use makiba::base::{Base, LaunchSpec};
use makiba::daemon::door::{Door, issue_key};
use makiba::db::writer::{RunUpsert, StateWriter};
use makiba::spec::Role;
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(60);
/// The holding folder's name in each folder a removal takes out of.
const HOLDING: &str = ".makiba-removing";
const FINDINGS: &str = "FINDINGS: blocker=0 major=0 minor=0";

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
        std::fs::write(repo.join("file.txt"), "first\n").unwrap();
        git(&repo, &["add", "file.txt"]);
        git(&repo, &["commit", "-q", "-m", "first"]);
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

/// A stand-in boundary (Issue 262) that runs what follows `--`.
fn pass_through(state: &Path) -> PathBuf {
    let p = state.join("bin/boundary/bwrap");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    common::exe::write(
        &p,
        "#!/bin/sh\nwhile [ $# -gt 0 ]; do a=$1; shift; [ \"$a\" = -- ] && break; done\nexec \"$@\"\n",
    );
    p
}

/// A stand-in reader at `path`: it answers `login status` with `login`, and else prints
/// `<path>.out`, after reading its input when `read_input`.
fn stand_in(path: &Path, login: i32, read_input: bool) {
    let input = if read_input { "cat > /dev/null; " } else { "" };
    let script =
        format!("#!/bin/sh\nif [ \"$1\" = login ]; then exit {login}; fi\n{input}cat \"$0.out\"\n");
    common::exe::write(path, script);
}

/// The other reader's stream: it opens the diff file (exit 0), then answers.
fn codex_stream() -> String {
    let c = json!({"type": "item.completed", "item": {"type": "command_execution", "command": "cat MAKIBA_REVIEW.diff", "exit_code": 0, "status": "completed"}});
    let m = json!({"type": "item.completed", "item": {"type": "agent_message", "text": FINDINGS}});
    format!("{c}\n{m}\n")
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

    fn heartbeat(&self) -> Option<String> {
        Connection::open_with_flags(
            self.state.join("state.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .and_then(|c| {
            c.query_row(
                "SELECT heartbeat_at FROM dispatcher WHERE id = 1",
                [],
                |r| r.get(0),
            )
        })
        .ok()
    }

    fn held(&self) -> PathBuf {
        self.state.join("makibad.held")
    }
}

/// Wait up to `limit` for `done`.
fn wait_for(limit: Duration, done: impl Fn() -> bool) -> bool {
    let until = Instant::now() + limit;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The names in `dir` that start with `prefix`.
fn named(dir: &Path, prefix: &str) -> Vec<String> {
    std::fs::read_dir(dir).map_or(vec![], |d| {
        d.flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(prefix))
            .collect()
    })
}

/// The entries of the holding folder `hold` that hold each of `inner`.
fn holding_with(hold: &Path, inner: &[&str]) -> usize {
    std::fs::read_dir(hold).map_or(0, |d| {
        d.flatten()
            .filter(|e| inner.iter().all(|i| e.path().join(i).exists()))
            .count()
    })
}

/// Whether `dir` is absent or holds nothing.
fn empty(dir: &Path) -> bool {
    std::fs::read_dir(dir).map_or(true, |mut d| d.next().is_none())
}

/// A diff review answers while the removal of its round's folder is held: the folder is out of
/// `<state>/tmp`, waiting in its holding folder; released, the holding folder empties.
#[test]
fn a_review_round_answers_while_its_folder_removal_is_held() {
    let root = root();
    let task = "rv1";
    let state = root.join(format!("state-{task}"));
    let settings = state.join("settings");
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(settings.join(format!("{task}.json")), "{}").unwrap();
    let branch = format!("makiba/{task}");
    let wt = root.join("workers/p").join(task);
    makiba::daemon::run_repo::create(
        &root.join("repos/p"),
        &makiba::daemon::run_repo::dir(&settings, task),
        &wt,
        &branch,
        "main",
        &state.join("git-hooks"),
    )
    .unwrap();
    std::fs::write(wt.join("a.txt"), "a\n").unwrap();
    git(&wt, &["add", "a.txt"]);
    git(&wt, &["commit", "-q", "-m", "a"]);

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
            rusqlite::params![run, spawn, wt.to_string_lossy()],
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
    let mut org = Org {
        state: state.clone(),
        base: Local::new(),
        daemon: None,
    };
    org.base
        .launch(&LaunchSpec {
            argv: vec!["sleep".into(), "600".into()],
            cwd: root.to_path_buf(),
            name: spawn.clone(),
            tags: BTreeMap::from([
                ("makiba.role".to_string(), "worker".to_string()),
                ("makiba.task_id".to_string(), task.to_string()),
                ("makiba.spawn".to_string(), spawn.clone()),
                (
                    "makiba.org".to_string(),
                    state.to_string_lossy().into_owned(),
                ),
            ]),
            env: BTreeMap::new(),
            unset: vec![],
        })
        .unwrap();

    let bin = state.join("bin");
    std::fs::create_dir_all(bin.join("other")).unwrap();
    std::fs::create_dir_all(bin.join("same")).unwrap();
    let other = bin.join("other/codex");
    let same = bin.join("same/claude");
    stand_in(&other, 0, false);
    stand_in(&same, 1, true);
    std::fs::write(other.with_extension("out"), codex_stream()).unwrap();
    let door = Door::new(
        StateWriter::open(&state.join("state.db")).unwrap(),
        Arc::new(Local::new()),
        "fake".into(),
    )
    .with_review_programs(other.clone(), same.clone())
    .with_review_boundary(pass_through(&state));
    drop(w);

    std::fs::write(state.join("makibad.hold-at"), "removal").unwrap();
    org.start();
    assert!(
        wait_for(WAIT, || org.heartbeat().is_some()),
        "no heartbeat within {WAIT:?} of the start"
    );

    let v = door
        .handle(Some(&worker), "review", json!({"kind": "diff"}), None, true)
        .expect("the review is answered");
    assert_eq!(v["verdict"], "passed", "{v}");
    assert_eq!(v["reader"], "codex", "{v}");
    assert_eq!(v["round"], 1, "{v}");

    let tmp = state.join("tmp");
    let hold = tmp.join(HOLDING);
    assert!(
        wait_for(WAIT, || org.held().exists()),
        "the removal of the round's folder did not reach its hold off the door's thread within \
         {WAIT:?} (round folders in {}: {:?})",
        tmp.display(),
        named(&tmp, "review-")
    );
    assert_eq!(
        named(&tmp, &format!("review-{task}-")),
        Vec::<String>::new(),
        "the round's folder is out of {} while its removal is held",
        tmp.display()
    );
    assert_eq!(
        holding_with(&hold, &["tree/a.txt", "tree/MAKIBA_REVIEW.diff"]),
        1,
        "the round's folder waits in {} while its removal is held",
        hold.display()
    );

    std::fs::remove_file(org.held()).unwrap();
    assert!(
        wait_for(WAIT, || empty(&hold)),
        "the holding folder {} is not emptied within {WAIT:?} of the release",
        hold.display()
    );
}
